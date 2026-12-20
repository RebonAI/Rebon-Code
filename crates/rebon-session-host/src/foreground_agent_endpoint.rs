//! The loopback listener a plain foreground TUI offers for cross-session agent
//! messages.
//!
//! A terminal that hosts its session in-process holds the session lock and
//! publishes no `<sid>.owner.json`, so `resolve_owner` reports it as
//! `OwnedOpaque` and the desktop app keeps reaching it through the file
//! mailbox. That is right for control commands, but a mailbox entry cannot tell
//! an agent message's sender where the message landed: the sender would have to
//! wait for the TUI's next event-loop pass and read the ack back out of a status
//! file. This endpoint is the small synchronous door beside the mailbox, for the
//! one request whose caller needs an answer.
//!
//! It speaks the same wire as the session-host IPC — one compact JSON envelope
//! per connection, token authenticated, one JSON response — so an
//! `OwnerHandle`-shaped client can talk to it unchanged. It deliberately does
//! **not** publish into `owner.json`: the desktop app routes every session with
//! a reachable owner over that endpoint and would send it Reply, permission
//! answers, cancel and the rest, none of which a foreground event loop serves
//! here. The address lives in `.live.json` instead, where only a client looking
//! for agent-message delivery reads it.
//!
//! What it accepts is deliberately narrow: `Ping`, a minimal `Status`, and
//! `AgentMessage` (legacy envelope or the ACP `_session/agent_message`
//! spelling). Everything else is refused with a sentence saying so, because a
//! client that mistakes this for a general control plane must not be left to
//! discover that one request at a time.
//!
//! The listener lives exactly as long as the session lock: the TUI starts it
//! when it becomes the lock holder, drops it when the lock is lost or the
//! process exits, and the drop removes the token file.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use mio::{net::TcpListener, Events, Interest, Poll, Token, Waker};
use rebon_proto::types::{
    AgentCapabilities, InitializeResult, JsonRpcError, JsonRpcRequest, JsonRpcResponse,
};
use serde_json::Value;

use crate::agent_message::{AgentMessageDelivery, AgentMessageEnvelope, AgentMessageResult};
use crate::legacy_foreground::{
    write_foreground_agent_token, ForegroundAgentEndpointInfo, ForegroundCommand,
};
use crate::protocol::{BackgroundIpcEnvelope, BackgroundIpcRequest, BackgroundIpcResponse};
use crate::session_ext::{self, AgentMessageParams, RebonMeta};

/// Refusal sentence every unsupported request carries.
const NOT_SUPPORTED: &str =
    "not supported by a foreground session's agent endpoint; it accepts only Ping, Status and AgentMessage";

/// A request larger than this is not an agent message. The bound keeps a
/// malformed local client from making the listener allocate without limit.
const MAX_REQUEST_BYTES: u64 = 1 << 20;

/// How long one connection may take to send its line and read its answer.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// How many accepted message ids are remembered for idempotency.
const SEEN_HISTORY: usize = 512;

/// What the listener needs from the terminal it belongs to.
///
/// Delivery happens on the caller's thread, synchronously, so the answer can
/// name where the message went. The TUI's inbox ([`ForegroundAgentInbox`]) is
/// the implementation production uses; tests use a recorder.
pub trait ForegroundAgentSink: Send + Sync + 'static {
    /// Whether a model turn is in flight right now.
    fn busy(&self) -> bool;

    /// Accept one message and say where it landed. The same `message_id` must
    /// be accepted once.
    fn deliver_agent_message(&self, envelope: AgentMessageEnvelope) -> AgentMessageResult;
}

#[derive(Default)]
struct InboxState {
    busy: bool,
    blocked: bool,
    pending: VecDeque<AcceptedMessage>,
    seen_order: VecDeque<String>,
    seen: HashSet<String>,
}

/// A message accepted by the listener, with what its acceptance decided about
/// it.
pub struct AcceptedMessage {
    pub envelope: AgentMessageEnvelope,
    /// Whether this message may start a turn of its own.
    ///
    /// `Admitted` when it reached a terminal with nothing running and nothing
    /// owed and the bounds let it start a turn — at once, or once a resume
    /// dialog closes. `Refused` when a bound refused it — too deep a chain, or
    /// a peer that keeps starting turns here. `Unjudged` when it joined a
    /// running turn or rode behind a turn already owed: it was not going to
    /// start anything, so nothing was spent on it, and the event loop judges
    /// it if it is still waiting once there is no turn for it to ride in.
    /// Every accepted message is carried into a turn; the verdict only says
    /// whether it may be the reason that turn exists.
    pub verdict: rebon_tool::peer::WakeVerdict,
}

/// The terminal half of the endpoint: messages accepted, waiting for the event
/// loop to move them into a turn.
///
/// The listener thread never touches the engine. It records the message and
/// answers with the delivery the state at acceptance implies; the event loop
/// drains [`Self::take_pending`] on its next pass.
pub struct ForegroundAgentInbox {
    state: Mutex<InboxState>,
    /// The session's reply ledger, when this inbox belongs to a session.
    ///
    /// Waking an idle terminal from a cross-session message is what the hop and
    /// wake bounds are for; an inbox built without one (a test, a surface with
    /// no session) has no bounds to apply and admits every message.
    reply_ledger: Mutex<Option<Arc<rebon_tool::peer::AgentReplyLedger>>>,
}

impl Default for ForegroundAgentInbox {
    fn default() -> Self {
        Self::new()
    }
}

impl ForegroundAgentInbox {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InboxState::default()),
            reply_ledger: Mutex::new(None),
        }
    }

    /// The inbox for one session, bounded by that session's ledger.
    pub fn for_session(session_id: &str) -> Self {
        Self {
            state: Mutex::new(InboxState::default()),
            reply_ledger: Mutex::new(Some(rebon_tool::peer::session_reply_ledger(session_id))),
        }
    }

    /// Point the bounds at another session's ledger — a session switch keeps one
    /// inbox for the process but must not attribute the new session's depth to
    /// the old one's.
    pub fn set_session(&self, session_id: &str) {
        *self
            .reply_ledger
            .lock()
            .expect("foreground agent inbox poisoned") =
            Some(rebon_tool::peer::session_reply_ledger(session_id));
    }

    /// Whether a turn is running, as the event loop last saw it.
    pub fn set_busy(&self, busy: bool) {
        self.state
            .lock()
            .expect("foreground agent inbox poisoned")
            .busy = busy;
    }

    /// Whether the terminal cannot start a turn yet — a resume dialog is open,
    /// or the session has not finished settling.
    pub fn set_blocked(&self, blocked: bool) {
        self.state
            .lock()
            .expect("foreground agent inbox poisoned")
            .blocked = blocked;
    }

    /// Everything accepted since the last call, in arrival order.
    pub fn take_pending(&self) -> Vec<AgentMessageEnvelope> {
        self.take_pending_messages()
            .into_iter()
            .map(|accepted| accepted.envelope)
            .collect()
    }

    /// Everything accepted since the last call, with what its acceptance
    /// decided about whether it may start a turn.
    pub fn take_pending_messages(&self) -> Vec<AcceptedMessage> {
        let mut state = self.state.lock().expect("foreground agent inbox poisoned");
        state.pending.drain(..).collect()
    }

    /// Whether this message may start a turn in this session.
    ///
    /// The bounds live in the ledger rather than here because the hosted half
    /// applies the same two to the same session id — see
    /// [`rebon_tool::peer::AgentReplyLedger::judge_wake`]. An inbox with no
    /// session has no bounds to apply.
    fn judge_wake(
        ledger: Option<&Arc<rebon_tool::peer::AgentReplyLedger>>,
        envelope: &AgentMessageEnvelope,
    ) -> rebon_tool::peer::WakeVerdict {
        match ledger {
            Some(ledger) => {
                ledger.judge_wake(&envelope.from_session_id, envelope.hops, crate::now_ms())
            }
            None => rebon_tool::peer::WakeVerdict::Admitted,
        }
    }

    /// Accept one message. A repeated `message_id` changes nothing and answers
    /// with the delivery the current state implies, matching the hosted owner's
    /// idempotency answer.
    ///
    /// A message the bounds refuse is still accepted — it waits for the next
    /// turn somebody else starts. What it must not be is the reason for a turn,
    /// which is what the verdict on the queued item carries to the event loop.
    pub fn accept(&self, envelope: AgentMessageEnvelope) -> AgentMessageResult {
        let ledger = self
            .reply_ledger
            .lock()
            .expect("foreground agent inbox poisoned")
            .clone();
        let mut state = self.state.lock().expect("foreground agent inbox poisoned");
        // A retry changes nothing and must not spend a wake: judged first, and
        // before any bound is consulted.
        if state.seen.contains(&envelope.message_id) {
            return AgentMessageResult {
                outcome: if state.busy {
                    AgentMessageDelivery::Injected
                } else {
                    AgentMessageDelivery::Queued
                },
                duplicate: true,
            };
        }
        // Only a message that could actually be the reason for a turn pays for
        // the admission check: one that joins a running turn, or that waits
        // behind a turn already owed, is not going to start anything. What is
        // owed is a waiting message that was admitted — one that was refused
        // starts nothing, so it must not make a later message wait with it.
        let turn_owed = state
            .pending
            .iter()
            .any(|waiting| waiting.verdict == rebon_tool::peer::WakeVerdict::Admitted);
        let (outcome, verdict) = if state.busy {
            // A person is watching this turn, so the bounds do not apply to
            // joining it. If the turn ends before reading the message, the
            // event loop judges it before it may start one of its own.
            (
                AgentMessageDelivery::Injected,
                rebon_tool::peer::WakeVerdict::Unjudged,
            )
        } else if turn_owed {
            // Behind a message the idle trigger has not picked up yet: this one
            // rides into the turn that message starts.
            (
                AgentMessageDelivery::Queued,
                rebon_tool::peer::WakeVerdict::Unjudged,
            )
        } else {
            let verdict = Self::judge_wake(ledger.as_ref(), &envelope);
            let outcome = if verdict == rebon_tool::peer::WakeVerdict::Admitted && !state.blocked {
                AgentMessageDelivery::StartedNewTurn
            } else {
                // Refused — too deep a chain, or a peer that keeps starting
                // turns here — so the message waits for a turn somebody else
                // starts. Or admitted while the terminal cannot start a turn
                // yet (a resume dialog is open): it waits, and starts its turn
                // once the terminal can.
                AgentMessageDelivery::Queued
            };
            (outcome, verdict)
        };
        state.seen.insert(envelope.message_id.clone());
        state.seen_order.push_back(envelope.message_id.clone());
        if state.seen_order.len() > SEEN_HISTORY {
            if let Some(expired) = state.seen_order.pop_front() {
                state.seen.remove(&expired);
            }
        }
        state
            .pending
            .push_back(AcceptedMessage { envelope, verdict });
        drop(state);
        AgentMessageResult {
            outcome,
            duplicate: false,
        }
    }
}

impl ForegroundAgentSink for ForegroundAgentInbox {
    fn busy(&self) -> bool {
        self.state
            .lock()
            .expect("foreground agent inbox poisoned")
            .busy
    }

    fn deliver_agent_message(&self, envelope: AgentMessageEnvelope) -> AgentMessageResult {
        self.accept(envelope)
    }
}

/// A listening agent endpoint, owned for as long as the session lock is.
pub struct ForegroundAgentEndpoint {
    info: ForegroundAgentEndpointInfo,
    shutdown: Arc<AtomicBool>,
    wake: Waker,
    thread: Option<JoinHandle<()>>,
    token_path: PathBuf,
}

impl ForegroundAgentEndpoint {
    /// Bind a loopback listener, write the token file, and start accepting.
    pub fn start(
        projects_root: &Path,
        cwd: &str,
        session_id: &str,
        sink: Arc<dyn ForegroundAgentSink>,
    ) -> std::io::Result<Self> {
        let mut listener = TcpListener::bind(([127, 0, 0, 1], 0).into())?;
        let poll = Poll::new()?;
        poll.registry()
            .register(&mut listener, Token(0), Interest::READABLE)?;
        let wake = Waker::new(poll.registry(), Token(1))?;
        let port = listener.local_addr()?.port();
        let token = crate::generate_ipc_token()
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        let token_path = write_foreground_agent_token(projects_root, cwd, session_id, &token)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread = {
            let shutdown = Arc::clone(&shutdown);
            let token = token.clone();
            let session_id = session_id.to_string();
            std::thread::Builder::new()
                .name("rebon-foreground-agent-endpoint".to_string())
                .spawn(move || accept_loop(poll, listener, token, session_id, sink, shutdown))
        };
        match thread {
            Ok(thread) => Ok(Self {
                info: ForegroundAgentEndpointInfo {
                    port,
                    token_path: token_path.to_string_lossy().into_owned(),
                },
                shutdown,
                wake,
                thread: Some(thread),
                token_path,
            }),
            Err(error) => {
                let _ = std::fs::remove_file(&token_path);
                Err(error)
            }
        }
    }

    /// What `.live.json` publishes.
    pub fn info(&self) -> ForegroundAgentEndpointInfo {
        self.info.clone()
    }
}

impl Drop for ForegroundAgentEndpoint {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        // 受限环境有时允许监听却拒绝连接本机。用进程内事件唤醒，
        // 保证退出终端时不因无法建立第二个 TCP 连接而永久卡在 join。
        let _ = self.wake.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // After the listener is gone, nothing can authenticate with this token.
        let _ = std::fs::remove_file(&self.token_path);
    }
}

fn accept_loop(
    mut poll: Poll,
    listener: TcpListener,
    token: String,
    session_id: String,
    sink: Arc<dyn ForegroundAgentSink>,
    shutdown: Arc<AtomicBool>,
) {
    let mut events = Events::with_capacity(2);
    while !shutdown.load(Ordering::SeqCst) {
        // 一次就绪可能包含多次连接，须一直取到 WouldBlock 再等下一次事件。
        let stream: TcpStream = match listener.accept() {
            Ok((stream, _)) => stream.into(),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Err(error) = poll.poll(&mut events, Some(Duration::from_secs(1))) {
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        tracing::warn!(%error, "foreground agent listener stopped");
                        break;
                    }
                }
                continue;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue
            }
            Err(error) => {
                tracing::warn!(%error, "foreground agent accept failed");
                break;
            }
        };
        let token = token.clone();
        let session_id = session_id.clone();
        let sink = Arc::clone(&sink);
        let shutdown = Arc::clone(&shutdown);
        // One thread per connection so a client that connects and says
        // nothing cannot hold the accept loop, which would make every other
        // send wait out its timeout.
        let _ = std::thread::Builder::new()
            .name("rebon-foreground-agent-request".to_string())
            .spawn(move || {
                let _ = handle_connection(stream, &token, &session_id, sink.as_ref(), &shutdown);
            });
    }
}

fn handle_connection(
    mut stream: TcpStream,
    token: &str,
    session_id: &str,
    sink: &dyn ForegroundAgentSink,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(CONNECTION_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECTION_TIMEOUT))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let read = reader
        .by_ref()
        .take(MAX_REQUEST_BYTES)
        .read_line(&mut line)?;
    if read == 0 || line.trim().is_empty() {
        return Ok(());
    }

    let value: Value = match serde_json::from_str(line.trim_end()) {
        Ok(value) => value,
        Err(error) => {
            return write_legacy(
                &mut stream,
                &BackgroundIpcResponse::failed(format!("could not decode the request: {error}")),
            )
        }
    };

    if value.get("jsonrpc").is_some() {
        return handle_acp_connection(&mut stream, &mut reader, value, token, sink, shutdown);
    }
    handle_legacy_request(&mut stream, value, token, session_id, sink)
}

fn handle_legacy_request(
    stream: &mut TcpStream,
    value: Value,
    token: &str,
    session_id: &str,
    sink: &dyn ForegroundAgentSink,
) -> std::io::Result<()> {
    let envelope: BackgroundIpcEnvelope = match serde_json::from_value(value) {
        Ok(envelope) => envelope,
        Err(error) => {
            return write_legacy(
                stream,
                &BackgroundIpcResponse::failed(format!("could not decode the request: {error}")),
            )
        }
    };
    if !rebon_types::constant_time_eq(&envelope.token, token) {
        return write_legacy(
            stream,
            &BackgroundIpcResponse::failed("the session owner did not accept this token"),
        );
    }
    if envelope
        .session_id
        .as_deref()
        .is_some_and(|addressed| addressed != session_id)
    {
        return write_legacy(
            stream,
            &BackgroundIpcResponse::failed(format!(
                "this agent endpoint belongs to session `{session_id}`, not `{}`",
                envelope.session_id.unwrap_or_default()
            )),
        );
    }
    if let Some(job_id) = envelope.job_id.as_deref() {
        return write_legacy(
            stream,
            &BackgroundIpcResponse::failed(format!(
                "a foreground session has no job record, so `{job_id}` cannot address it"
            )),
        );
    }
    let response = match envelope.request {
        BackgroundIpcRequest::Ping => BackgroundIpcResponse::ok(),
        BackgroundIpcRequest::Status => BackgroundIpcResponse::with_data(&serde_json::json!({
            "busy": sink.busy(),
        })),
        BackgroundIpcRequest::AgentMessage {
            message_id,
            from_session_id,
            from_agent,
            from_cwd,
            from_handle,
            from_name,
            summary,
            text,
            hops,
        } => BackgroundIpcResponse::with_data(&sink.deliver_agent_message(AgentMessageEnvelope {
            message_id,
            from_session_id,
            from_agent,
            from_cwd,
            from_handle,
            from_name,
            summary,
            text,
            hops,
        })),
        _ => BackgroundIpcResponse::failed(NOT_SUPPORTED),
    };
    write_legacy(stream, &response)
}

const ACP_PROTOCOL_VERSION: i32 = 1;

fn acp_initialize_result() -> Value {
    let mut meta = std::collections::HashMap::new();
    meta.insert(
        "rebon".to_string(),
        serde_json::json!({
            "methods": [
                session_ext::method::PING,
                session_ext::method::STATUS,
                session_ext::method::AGENT_MESSAGE,
            ]
        }),
    );
    serde_json::to_value(InitializeResult {
        protocol_version: ACP_PROTOCOL_VERSION,
        agent_capabilities: AgentCapabilities::default(),
        auth_methods: Vec::new(),
        agent_info: None,
        meta: Some(meta),
    })
    .expect("InitializeResult serializes")
}

fn handle_acp_connection(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    first_value: Value,
    token: &str,
    sink: &dyn ForegroundAgentSink,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    let first: JsonRpcRequest = match serde_json::from_value(first_value) {
        Ok(request) => request,
        Err(error) => {
            return write_json_rpc(
                stream,
                &JsonRpcResponse {
                    jsonrpc: rebon_proto::types::JsonRpcVersion,
                    id: None,
                    result: None,
                    error: Some(JsonRpcError::parse_error(error.to_string())),
                },
            )
        }
    };

    if first.method != "initialize" {
        return dispatch_acp_request(stream, first, token, false, sink);
    }

    let params = first.params.clone().unwrap_or(Value::Null);
    let meta = RebonMeta::from_meta(params.get("_meta"));
    let presented = meta.token.as_deref().unwrap_or_default();
    if !rebon_types::constant_time_eq(presented, token) {
        return write_json_rpc(
            stream,
            &JsonRpcResponse {
                jsonrpc: rebon_proto::types::JsonRpcVersion,
                id: Some(first.id),
                result: None,
                error: Some(JsonRpcError {
                    code: rebon_proto::types::error_code::UNAUTHENTICATED,
                    message: "the session owner did not accept this token".to_string(),
                    data: None,
                }),
            },
        );
    }
    write_json_rpc(
        stream,
        &JsonRpcResponse {
            jsonrpc: rebon_proto::types::JsonRpcVersion,
            id: Some(first.id),
            result: Some(acp_initialize_result()),
            error: None,
        },
    )?;

    // Persistent ACP connection: poll read timeout so Drop wakes promptly.
    let _ = reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(250)));
    let mut line = String::new();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        line.clear();
        match reader.by_ref().take(MAX_REQUEST_BYTES).read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                if line.trim().is_empty() {
                    continue;
                }
                let request: JsonRpcRequest = match serde_json::from_str(line.trim_end()) {
                    Ok(request) => request,
                    Err(error) => {
                        write_json_rpc(
                            stream,
                            &JsonRpcResponse {
                                jsonrpc: rebon_proto::types::JsonRpcVersion,
                                id: None,
                                result: None,
                                error: Some(JsonRpcError::parse_error(error.to_string())),
                            },
                        )?;
                        continue;
                    }
                };
                if request.method == "initialize" {
                    write_json_rpc(
                        stream,
                        &JsonRpcResponse {
                            jsonrpc: rebon_proto::types::JsonRpcVersion,
                            id: Some(request.id),
                            result: None,
                            error: Some(JsonRpcError::invalid_request(
                                "initialize was already accepted on this connection",
                            )),
                        },
                    )?;
                    continue;
                }
                dispatch_acp_request(stream, request, token, true, sink)?;
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err),
        }
    }
}

fn dispatch_acp_request(
    stream: &mut TcpStream,
    request: JsonRpcRequest,
    token: &str,
    authenticated: bool,
    sink: &dyn ForegroundAgentSink,
) -> std::io::Result<()> {
    let params = request.params.clone().unwrap_or(Value::Null);
    if !authenticated {
        let meta = RebonMeta::from_meta(params.get("_meta"));
        let presented = meta.token.as_deref().unwrap_or_default();
        if !rebon_types::constant_time_eq(presented, token) {
            return write_json_rpc(
                stream,
                &JsonRpcResponse {
                    jsonrpc: rebon_proto::types::JsonRpcVersion,
                    id: Some(request.id),
                    result: None,
                    error: Some(JsonRpcError {
                        code: rebon_proto::types::error_code::UNAUTHENTICATED,
                        message: "the session owner did not accept this token".to_string(),
                        data: None,
                    }),
                },
            );
        }
    }

    let outcome = match request.method.as_str() {
        session_ext::method::PING => Ok(serde_json::json!({})),
        session_ext::method::STATUS => Ok(serde_json::json!({ "busy": sink.busy() })),
        session_ext::method::AGENT_MESSAGE => serde_json::from_value::<AgentMessageParams>(params)
            .map_err(|error| JsonRpcError::invalid_params(error.to_string()))
            .map(|params| {
                serde_json::to_value(sink.deliver_agent_message(AgentMessageEnvelope {
                    message_id: params.message_id,
                    from_session_id: params.from_session_id,
                    from_agent: params.from_agent,
                    from_cwd: params.from_cwd,
                    from_handle: params.from_handle,
                    from_name: params.from_name,
                    summary: params.summary,
                    text: params.text,
                    hops: params.hops,
                }))
                .unwrap_or(Value::Null)
            }),
        other => Err(JsonRpcError {
            code: rebon_proto::types::error_code::METHOD_NOT_FOUND,
            message: format!("`{other}` is {NOT_SUPPORTED}"),
            data: None,
        }),
    };
    let response = match outcome {
        Ok(result) => JsonRpcResponse {
            jsonrpc: rebon_proto::types::JsonRpcVersion,
            id: Some(request.id),
            result: Some(result),
            error: None,
        },
        Err(error) => JsonRpcResponse {
            jsonrpc: rebon_proto::types::JsonRpcVersion,
            id: Some(request.id),
            result: None,
            error: Some(error),
        },
    };
    write_json_rpc(stream, &response)
}

fn write_legacy(stream: &mut TcpStream, response: &BackgroundIpcResponse) -> std::io::Result<()> {
    let body = serde_json::to_vec(response)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    write_line(stream, &body)
}

fn write_json_rpc(stream: &mut TcpStream, response: &JsonRpcResponse) -> std::io::Result<()> {
    let body = serde_json::to_vec(response)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    write_line(stream, &body)
}

fn write_line(stream: &mut TcpStream, body: &[u8]) -> std::io::Result<()> {
    stream.write_all(body)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

impl ForegroundCommand {
    /// The envelope this command carries, when it is an agent message.
    pub fn into_agent_message(self) -> Option<AgentMessageEnvelope> {
        match self {
            ForegroundCommand::AgentMessage {
                message_id,
                from_session_id,
                from_agent,
                from_cwd,
                from_handle,
                from_name,
                summary,
                text,
                hops,
            } => Some(AgentMessageEnvelope {
                message_id,
                from_session_id,
                from_agent,
                from_cwd,
                from_handle,
                from_name,
                summary,
                text,
                hops,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use super::*;
    use crate::legacy_foreground::{foreground_agent_token_path, read_foreground_status};
    use crate::protocol_probe::{probe, OwnerProtocol};
    use crate::BACKGROUND_IPC_PROTOCOL_VERSION;
    use rebon_tool::peer::WakeVerdict;
    use tempfile::TempDir;

    #[derive(Default)]
    struct RecordingSink {
        busy: AtomicBool,
        inbox: ForegroundAgentInbox,
        delivered: Mutex<Vec<AgentMessageEnvelope>>,
        deliveries: AtomicUsize,
    }

    impl ForegroundAgentSink for RecordingSink {
        fn busy(&self) -> bool {
            self.busy.load(Ordering::SeqCst)
        }

        fn deliver_agent_message(&self, envelope: AgentMessageEnvelope) -> AgentMessageResult {
            let result = self.inbox.accept(envelope.clone());
            if !result.duplicate {
                self.deliveries.fetch_add(1, Ordering::SeqCst);
                self.delivered
                    .lock()
                    .expect("recording sink poisoned")
                    .push(envelope);
            }
            result
        }
    }

    fn start(dir: &TempDir) -> (ForegroundAgentEndpoint, Arc<RecordingSink>, String) {
        let sink = Arc::new(RecordingSink::default());
        let endpoint =
            ForegroundAgentEndpoint::start(dir.path(), "/work/proj", "sess-agent", sink.clone())
                .expect("the endpoint binds");
        let token = std::fs::read_to_string(&endpoint.info().token_path)
            .expect("the token file is written");
        (endpoint, sink, token)
    }

    fn envelope(
        token: &str,
        session_id: &str,
        request: BackgroundIpcRequest,
    ) -> BackgroundIpcEnvelope {
        BackgroundIpcEnvelope {
            protocol_version: BACKGROUND_IPC_PROTOCOL_VERSION,
            job_id: None,
            session_id: Some(session_id.to_string()),
            command_id: None,
            token: token.to_string(),
            request,
        }
    }

    fn exchange(port: u16, body: Value) -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let mut bytes = serde_json::to_vec(&body).expect("serialize");
        bytes.push(b'\n');
        stream.write_all(&bytes).expect("write");
        let mut reply = String::new();
        BufReader::new(stream)
            .read_line(&mut reply)
            .expect("read the answer");
        serde_json::from_str(reply.trim_end()).expect("the answer is JSON")
    }

    fn agent_request(message_id: &str) -> BackgroundIpcRequest {
        BackgroundIpcRequest::AgentMessage {
            message_id: message_id.to_string(),
            from_session_id: "sess-sender".to_string(),
            from_agent: "main".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: Some("greeting".to_string()),
            text: "hello".to_string(),
            hops: 0,
        }
    }

    #[test]
    fn accepts_ping_status_and_agent_message_and_refuses_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, token) = start(&dir);
        let port = endpoint.info().port;

        let ping = exchange(
            port,
            serde_json::to_value(envelope(&token, "sess-agent", BackgroundIpcRequest::Ping))
                .unwrap(),
        );
        assert_eq!(ping["ok"], true);

        let status = exchange(
            port,
            serde_json::to_value(envelope(&token, "sess-agent", BackgroundIpcRequest::Status))
                .unwrap(),
        );
        assert_eq!(status["ok"], true);
        assert_eq!(status["data"]["busy"], false);

        let message = exchange(
            port,
            serde_json::to_value(envelope(&token, "sess-agent", agent_request("msg-1"))).unwrap(),
        );
        assert_eq!(message["ok"], true);
        assert_eq!(message["data"]["outcome"], "startedNewTurn");
        assert!(
            message["data"].get("duplicate").is_none(),
            "a fresh delivery has no duplicate flag: {message}"
        );
        assert_eq!(sink.deliveries.load(Ordering::SeqCst), 1);
        assert_eq!(sink.delivered.lock().unwrap()[0].message_id, "msg-1");

        let refused = exchange(
            port,
            serde_json::to_value(envelope(
                &token,
                "sess-agent",
                BackgroundIpcRequest::Reply {
                    message: "typed".to_string(),
                    images: Vec::new(),
                },
            ))
            .unwrap(),
        );
        assert_eq!(refused["ok"], false);
        assert!(
            refused["error"]
                .as_str()
                .unwrap_or_default()
                .contains("not supported by a foreground session's agent endpoint"),
            "{refused}"
        );
    }

    #[test]
    fn status_reports_a_running_turn_as_busy() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, token) = start(&dir);
        sink.busy.store(true, Ordering::SeqCst);

        let status = exchange(
            endpoint.info().port,
            serde_json::to_value(envelope(&token, "sess-agent", BackgroundIpcRequest::Status))
                .unwrap(),
        );
        assert_eq!(status["data"]["busy"], true);
    }

    #[test]
    fn a_wrong_token_is_refused_before_the_request_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, _token) = start(&dir);

        let refused = exchange(
            endpoint.info().port,
            serde_json::to_value(envelope(
                "not-the-token",
                "sess-agent",
                agent_request("msg-1"),
            ))
            .unwrap(),
        );
        assert_eq!(refused["ok"], false);
        assert!(refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("did not accept this token"));
        assert_eq!(sink.deliveries.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_request_for_another_session_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, token) = start(&dir);

        let refused = exchange(
            endpoint.info().port,
            serde_json::to_value(envelope(&token, "sess-other", agent_request("msg-1"))).unwrap(),
        );
        assert_eq!(refused["ok"], false);
        assert!(refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("sess-agent"));
        assert_eq!(sink.deliveries.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_repeated_message_id_is_answered_once_and_delivered_once() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, token) = start(&dir);

        for _ in 0..2 {
            let reply = exchange(
                endpoint.info().port,
                serde_json::to_value(envelope(&token, "sess-agent", agent_request("msg-once")))
                    .unwrap(),
            );
            assert_eq!(reply["ok"], true);
        }
        assert_eq!(sink.deliveries.load(Ordering::SeqCst), 1);
        let duplicate = exchange(
            endpoint.info().port,
            serde_json::to_value(envelope(&token, "sess-agent", agent_request("msg-once")))
                .unwrap(),
        );
        assert_eq!(duplicate["data"]["duplicate"], true);
    }

    #[test]
    fn the_acp_initialize_handshake_opens_a_persistent_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, sink, token) = start(&dir);
        let port = endpoint.info().port;

        // Version N: foreground agent endpoints speak persistent ACP on initialize.
        assert_eq!(
            probe(port, &token, Duration::from_secs(1)),
            OwnerProtocol::Acp
        );

        let reply = exchange(
            port,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": session_ext::method::AGENT_MESSAGE,
                "params": {
                    "messageId": "msg-acp",
                    "fromSessionId": "sess-sender",
                    "fromAgent": "main",
                    "text": "hello over acp",
                    "_meta": { "rebon": { "token": token } },
                },
            }),
        );
        assert_eq!(reply["result"]["outcome"], "startedNewTurn");
        assert_eq!(sink.deliveries.load(Ordering::SeqCst), 1);

        let refused = exchange(
            port,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "session/prompt",
                "params": { "_meta": { "rebon": { "token": token } } },
            }),
        );
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("not supported by a foreground session's agent endpoint"),
            "{refused}"
        );

        let unauthenticated = exchange(
            port,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": session_ext::method::AGENT_MESSAGE,
                "params": { "messageId": "msg-bad", "fromSessionId": "x", "fromAgent": "y", "text": "z" },
            }),
        );
        assert_eq!(
            unauthenticated["error"]["code"],
            rebon_proto::types::error_code::UNAUTHENTICATED
        );
    }

    #[test]
    fn dropping_the_endpoint_removes_the_token_and_closes_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, _sink, _token) = start(&dir);
        let port = endpoint.info().port;
        let token_path = std::path::PathBuf::from(endpoint.info().token_path.clone());
        assert!(token_path.exists());
        assert_eq!(
            token_path,
            foreground_agent_token_path(dir.path(), "/work/proj", "sess-agent")
        );

        drop(endpoint);

        assert!(!token_path.exists());
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
        // A status file published before the endpoint started would be cleared
        // by the mailbox's own drop; this endpoint only owns its token.
        assert!(read_foreground_status(dir.path(), "/work/proj", "sess-agent").is_none());
    }

    #[test]
    fn the_inbox_queues_until_the_event_loop_drains_it() {
        let inbox = ForegroundAgentInbox::new();
        let accepted = inbox.accept(AgentMessageEnvelope {
            message_id: "m1".to_string(),
            from_session_id: "s".to_string(),
            from_agent: "a".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: None,
            text: "hello".to_string(),
            hops: 0,
        });
        assert_eq!(accepted.outcome, AgentMessageDelivery::StartedNewTurn);
        assert!(!accepted.duplicate);
        assert_eq!(inbox.take_pending().len(), 1);
        assert!(inbox.take_pending().is_empty());

        let repeated = inbox.accept(AgentMessageEnvelope {
            message_id: "m1".to_string(),
            from_session_id: "s".to_string(),
            from_agent: "a".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: None,
            text: "hello".to_string(),
            hops: 0,
        });
        assert!(repeated.duplicate);
        assert!(
            inbox.take_pending().is_empty(),
            "a retry must not queue a second copy, even after the first was drained"
        );

        inbox.set_busy(true);
        let accepted = inbox.accept(AgentMessageEnvelope {
            message_id: "m2".to_string(),
            from_session_id: "s".to_string(),
            from_agent: "a".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: None,
            text: "hello".to_string(),
            hops: 0,
        });
        assert_eq!(accepted.outcome, AgentMessageDelivery::Injected);

        inbox.set_busy(false);
        inbox.set_blocked(true);
        let accepted = inbox.accept(AgentMessageEnvelope {
            message_id: "m3".to_string(),
            from_session_id: "s".to_string(),
            from_agent: "a".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: None,
            text: "hello".to_string(),
            hops: 0,
        });
        assert_eq!(accepted.outcome, AgentMessageDelivery::Queued);
    }

    /// The ledger a test inbox is bounded by, with a session id of its own so
    /// one test's wake counts are not another's.
    fn bounded_inbox(name: &str) -> ForegroundAgentInbox {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let session_id = format!(
            "sess-inbox-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        ForegroundAgentInbox::for_session(&session_id)
    }

    fn message(message_id: &str, hops: u8) -> AgentMessageEnvelope {
        AgentMessageEnvelope {
            message_id: message_id.to_string(),
            from_session_id: "sess-peer".to_string(),
            from_agent: "main".to_string(),
            from_cwd: None,
            from_handle: None,
            from_name: None,
            summary: None,
            text: "hello".to_string(),
            hops,
        }
    }

    /// A chain too deep to wake a session is still delivered — into the next
    /// turn somebody else starts, which is the only way it ever arrives.
    #[test]
    fn a_message_past_the_hop_bound_is_delivered_but_may_not_wake() {
        let inbox = bounded_inbox("hops");
        let accepted = inbox.accept(message(
            "m-deep",
            rebon_tool::peer::MAX_AGENT_MESSAGE_HOPS + 1,
        ));
        assert_eq!(accepted.outcome, AgentMessageDelivery::Queued);

        let pending = inbox.take_pending_messages();
        assert_eq!(pending.len(), 1, "an accepted message is never dropped");
        assert_eq!(
            pending[0].verdict,
            WakeVerdict::Refused,
            "it asked for more than the bound allows, so it may not start the turn"
        );
        assert_eq!(pending[0].envelope.message_id, "m-deep");
    }

    /// One peer that keeps starting turns here runs out of wakes; the next
    /// message still arrives, it just cannot start a turn of its own.
    #[test]
    fn one_peer_may_only_wake_so_many_turns_before_its_messages_wait() {
        let inbox = bounded_inbox("rate");
        for index in 0..rebon_tool::peer::AGENT_MESSAGE_WAKES_PER_HOUR {
            let accepted = inbox.accept(message(&format!("m-{index}"), 0));
            assert_eq!(
                accepted.outcome,
                AgentMessageDelivery::StartedNewTurn,
                "wake {index}"
            );
            inbox.take_pending_messages();
        }

        let throttled = inbox.accept(message("m-over", 0));
        assert_eq!(throttled.outcome, AgentMessageDelivery::Queued);
        let pending = inbox.take_pending_messages();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].verdict, WakeVerdict::Refused);
    }

    /// A retry is answered, not redelivered, and it costs nothing: a duplicate
    /// must not spend a wake the sender would then miss on a fresh message.
    ///
    /// The retry comes while the budget still has room, which is the only
    /// state in which spending on it shows: every fresh message after it must
    /// still start a turn, up to exactly the budget.
    #[test]
    fn a_duplicate_spends_no_wake() {
        let inbox = bounded_inbox("duplicate");
        assert_eq!(
            inbox.accept(message("m-0", 0)).outcome,
            AgentMessageDelivery::StartedNewTurn
        );
        assert_eq!(inbox.take_pending_messages().len(), 1);

        let retry = inbox.accept(message("m-0", 0));
        assert!(retry.duplicate);
        assert!(
            inbox.take_pending_messages().is_empty(),
            "a retry delivers nothing"
        );

        for index in 1..rebon_tool::peer::AGENT_MESSAGE_WAKES_PER_HOUR {
            assert_eq!(
                inbox.accept(message(&format!("m-{index}"), 0)).outcome,
                AgentMessageDelivery::StartedNewTurn,
                "wake {index} is within the budget the retry did not touch"
            );
            inbox.take_pending_messages();
        }
        assert_eq!(
            inbox.accept(message("m-over", 0)).outcome,
            AgentMessageDelivery::Queued,
            "and the budget is exactly what the fresh messages spent"
        );
    }

    /// A message that was only waiting is what the next turn carries, so the
    /// event loop can tell a reason to start a turn from a passenger.
    #[test]
    fn a_refused_wake_waits_for_the_next_turn_instead_of_being_lost() {
        let inbox = bounded_inbox("carry");
        assert_eq!(
            inbox.accept(message("m-waits", 9)).outcome,
            AgentMessageDelivery::Queued
        );
        let waiting = inbox.take_pending_messages();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].verdict, WakeVerdict::Refused);

        // A later message the bounds allow is a reason to start a turn; the
        // waiting one rides along with it rather than being dropped.
        assert_eq!(
            inbox.accept(message("m-allowed", 0)).outcome,
            AgentMessageDelivery::StartedNewTurn
        );
        let started = inbox.take_pending_messages();
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].verdict, WakeVerdict::Admitted);
        assert_eq!(started[0].envelope.message_id, "m-allowed");
    }

    /// A terminal that cannot start a turn yet (a resume dialog is open) still
    /// judges the message: one within the bounds is told it waits, but it
    /// keeps its right to start the turn once the terminal can.
    #[test]
    fn a_message_accepted_while_blocked_may_still_wake_once_unblocked() {
        let inbox = bounded_inbox("blocked");
        inbox.set_blocked(true);
        assert_eq!(
            inbox.accept(message("m-blocked", 0)).outcome,
            AgentMessageDelivery::Queued,
            "the turn does not start while the terminal is blocked"
        );
        assert_eq!(
            inbox.accept(message("m-blocked-deep", 9)).outcome,
            AgentMessageDelivery::Queued
        );

        let pending = inbox.take_pending_messages();
        assert_eq!(
            pending
                .iter()
                .map(|accepted| accepted.verdict)
                .collect::<Vec<_>>(),
            [WakeVerdict::Admitted, WakeVerdict::Unjudged],
            "the first may start the turn once the dialog closes; the second \
             rides into that turn without spending a wake"
        );
    }

    /// Only an admitted message makes a later one wait behind it. A refused one
    /// starts nothing, so a fresh message from within the bounds is judged on
    /// its own instead of being stranded beside it.
    #[test]
    fn a_refused_message_waiting_does_not_make_the_next_one_wait() {
        let inbox = bounded_inbox("behind-refused");
        assert_eq!(
            inbox.accept(message("m-refused", 9)).outcome,
            AgentMessageDelivery::Queued
        );
        assert_eq!(
            inbox.accept(message("m-fresh", 0)).outcome,
            AgentMessageDelivery::StartedNewTurn
        );
        assert_eq!(
            inbox.accept(message("m-rider", 0)).outcome,
            AgentMessageDelivery::Queued,
            "behind an admitted message, a third one rides along"
        );

        let pending = inbox.take_pending_messages();
        assert_eq!(
            pending
                .iter()
                .map(|accepted| accepted.verdict)
                .collect::<Vec<_>>(),
            [
                WakeVerdict::Refused,
                WakeVerdict::Admitted,
                WakeVerdict::Unjudged
            ]
        );
    }

    /// Joining a running turn is not judged — the bounds are about waking —
    /// so it spends nothing, and the event loop judges the message only if the
    /// turn ends without reading it.
    #[test]
    fn a_message_for_a_running_turn_is_left_unjudged() {
        let inbox = bounded_inbox("busy");
        inbox.set_busy(true);
        assert_eq!(
            inbox.accept(message("m-busy", 9)).outcome,
            AgentMessageDelivery::Injected
        );
        let pending = inbox.take_pending_messages();
        assert_eq!(pending[0].verdict, WakeVerdict::Unjudged);
    }
}
