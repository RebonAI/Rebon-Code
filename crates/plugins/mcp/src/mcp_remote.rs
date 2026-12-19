//! Unified HTTP (Streamable HTTP) and legacy SSE MCP clients.
//!
//! Both transports speak JSON-RPC 2.0 over `reqwest` and share server registry,
//! tool definition caching, disconnect/reconnect parking, header construction,
//! proxy configuration, JSON-RPC response parsing, and SSE framing. Transport
//! differences live inside [`RemoteMode`] (`HttpMode` vs `SseMode`).

use std::collections::HashMap;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::Response;
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex};
use tokio::task::JoinHandle;

use crate::mcp::parse_mcp_tool_definitions;
use rebon_tool::{
    McpClient, McpClientError, McpShutdownReport, McpToolCall, McpToolDefinition, McpToolResult,
};

const MCP_SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");

#[derive(Debug, Clone)]
pub struct RemoteServerConfig {
    pub name: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub request_timeout: Option<Duration>,
}

pub type HttpServerConfig = RemoteServerConfig;
pub type SseServerConfig = RemoteServerConfig;

impl RemoteServerConfig {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            headers: Vec::new(),
            request_timeout: None,
        }
    }

    fn effective_timeout(&self) -> Duration {
        self.request_timeout
            .unwrap_or_else(|| Duration::from_secs(30))
    }
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct JsonRpcResponse {
    result: Option<Value>,
    error: Option<JsonRpcError>,
}

#[derive(Debug, Clone)]
struct JsonRpcError {
    code: i64,
    message: String,
}

#[doc(hidden)]
#[derive(Debug)]
pub struct RemoteServer<M: RemoteMode> {
    config: RemoteServerConfig,
    headers: HeaderMap,
    next_id: AtomicI64,
    tools_cache: Mutex<Option<Vec<McpToolDefinition>>>,
    state: M::State,
}

#[async_trait]
pub trait RemoteMode: Send + Sync + 'static {
    type State: std::fmt::Debug + Default + Send + Sync + 'static;

    const ACCEPT_HEADER: &'static str;

    async fn connect(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        cancel: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), McpClientError>
    where
        Self: Sized;

    async fn send_request(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        id: i64,
        method: &str,
        frame: &Value,
    ) -> Result<JsonRpcResponse, McpClientError>
    where
        Self: Sized;

    async fn send_notification(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        frame: &Value,
    ) -> Result<(), McpClientError>
    where
        Self: Sized;

    async fn cancel_server(_server: Arc<RemoteServer<Self>>) -> Option<JoinHandle<()>>
    where
        Self: Sized,
    {
        None
    }

    fn abort_on_drop(_server: &RemoteServer<Self>)
    where
        Self: Sized,
    {
    }
}

#[derive(Debug)]
pub struct RemoteMcpClient<M: RemoteMode> {
    http: Result<reqwest::Client, String>,
    servers: Arc<Mutex<HashMap<String, Arc<RemoteServer<M>>>>>,
    /// Configs parked by `disconnect_server`, so `/mcp reconnect` can bring a
    /// disconnected server back. `remove_server` stays a true removal.
    disconnected: Arc<Mutex<HashMap<String, RemoteServerConfig>>>,
    _mode: PhantomData<M>,
}

impl<M: RemoteMode> Clone for RemoteMcpClient<M> {
    fn clone(&self) -> Self {
        Self {
            http: self.http.clone(),
            servers: Arc::clone(&self.servers),
            disconnected: Arc::clone(&self.disconnected),
            _mode: PhantomData,
        }
    }
}

impl<M: RemoteMode> Drop for RemoteMcpClient<M> {
    fn drop(&mut self) {
        if let Ok(servers) = self.servers.try_lock() {
            for server in servers.values() {
                M::abort_on_drop(server);
            }
        }
    }
}

impl<M: RemoteMode> Default for RemoteMcpClient<M> {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn configured_http_client() -> Result<reqwest::Client, String> {
    let proxy = rebon_config::saved_mcp_proxy().map_err(|error| error.to_string())?;
    http_client_with_proxy(proxy.as_deref())
}

fn http_client_with_proxy(proxy: Option<&str>) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder();
    if let Some(proxy) = proxy {
        let proxy =
            reqwest::Proxy::all(proxy).map_err(|_| "invalid MCP proxy URL".to_string())?;
        builder = builder.no_proxy().proxy(proxy);
    }
    builder.build().map_err(|error| error.to_string())
}

impl<M: RemoteMode> RemoteMcpClient<M> {
    pub fn new() -> Self {
        Self {
            http: configured_http_client(),
            servers: Arc::new(Mutex::new(HashMap::new())),
            disconnected: Arc::new(Mutex::new(HashMap::new())),
            _mode: PhantomData,
        }
    }

    pub async fn add_server(&self, config: RemoteServerConfig) -> Result<(), McpClientError> {
        self.add_server_cancellable(config, std::future::pending())
            .await
    }

    pub(super) async fn add_server_cancellable(
        &self,
        config: RemoteServerConfig,
        cancel: impl Future<Output = ()> + Send,
    ) -> Result<(), McpClientError> {
        let existing = self.servers.lock().await.remove(&config.name);
        if let Some(existing) = existing {
            shutdown_server(existing).await;
        }

        let headers = build_headers(&config.headers, M::ACCEPT_HEADER)?;
        let server = Arc::new(RemoteServer::<M> {
            config: config.clone(),
            headers,
            next_id: AtomicI64::new(1),
            tools_cache: Mutex::new(None),
            state: M::State::default(),
        });
        let http = self
            .http
            .as_ref()
            .map_err(|error| McpClientError::Transport(error.clone()))?;

        let (cancel_tx, cancel_rx) = oneshot::channel();
        tokio::pin!(cancel);
        let result = {
            let connect_fut = M::connect(http, &server, cancel_rx);
            tokio::pin!(connect_fut);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancel => {
                        let _ = cancel_tx.send(());
                        // Wait for `connect` to unwind and clean up any reader task.
                        let _ = connect_fut.await;
                        break Err(McpClientError::Transport("[STALE_PROVIDER] MCP construction cancelled".into()));
                    }
                    res = &mut connect_fut => break res,
                }
            }
        };
        result?;

        self.disconnected.lock().await.remove(&config.name);
        self.servers.lock().await.insert(config.name, server);
        Ok(())
    }

    pub async fn remove_server(&self, name: &str) -> bool {
        self.disconnected.lock().await.remove(name);
        let server = self.servers.lock().await.remove(name);
        match server {
            Some(server) => {
                shutdown_server(server).await;
                true
            }
            None => false,
        }
    }

    pub async fn shutdown(&self) {
        self.disconnected.lock().await.clear();
        let map = std::mem::take(&mut *self.servers.lock().await);
        for (_, server) in map {
            shutdown_server(server).await;
        }
    }

    pub async fn close_within(&self, budget: Duration) -> McpShutdownReport {
        self.disconnected.lock().await.clear();
        let map = std::mem::take(&mut *self.servers.lock().await);
        let mut joins = Vec::with_capacity(map.len());
        for (name, server) in map {
            joins.push((name, M::cancel_server(server).await));
        }
        rebon_tool::join_closed_servers(
            joins
                .into_iter()
                .map(|(name, reader)| {
                    (name, async move {
                        if let Some(handle) = reader {
                            let _ = handle.await;
                        }
                    })
                })
                .collect(),
            budget,
        )
        .await
    }

    pub async fn server_count(&self) -> usize {
        self.servers.lock().await.len()
    }

    async fn get_server(&self, name: &str) -> Option<Arc<RemoteServer<M>>> {
        self.servers.lock().await.get(name).cloned()
    }
}

#[async_trait]
impl<M: RemoteMode> McpClient for RemoteMcpClient<M> {
    async fn call_tool(&self, call: McpToolCall) -> Result<McpToolResult, McpClientError> {
        let server = self
            .get_server(&call.server)
            .await
            .ok_or_else(|| McpClientError::UnknownServer(call.server.clone()))?;
        let response = send_jsonrpc_request(
            self.http
                .as_ref()
                .expect("a registered MCP server has an HTTP client"),
            &server,
            "tools/call",
            json!({"name": call.name, "arguments": call.arguments}),
        )
        .await?;
        if let Some(err) = response.error {
            return Err(McpClientError::CallFailed(format!(
                "{} ({})",
                err.message, err.code
            )));
        }
        let result = response
            .result
            .ok_or_else(|| McpClientError::Transport("empty result".into()))?;
        let is_error = result
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let content = result.get("content").cloned().unwrap_or(result);
        Ok(McpToolResult {
            server: call.server,
            name: call.name,
            content,
            is_error,
        })
    }

    async fn list_tools(&self, server: &str) -> Option<Vec<String>> {
        self.list_tool_definitions(server)
            .await
            .map(|tools| tools.into_iter().map(|tool| tool.name).collect())
    }

    async fn list_tool_definitions(&self, server: &str) -> Option<Vec<McpToolDefinition>> {
        let state = self.get_server(server).await?;
        if let Some(cached) = state.tools_cache.lock().await.clone() {
            return Some(cached);
        }
        let response = send_jsonrpc_request(
            self.http
                .as_ref()
                .expect("a registered MCP server has an HTTP client"),
            &state,
            "tools/list",
            json!({}),
        )
        .await
        .ok()?;
        let result = response.result?;
        let tools = parse_mcp_tool_definitions(&result);
        *state.tools_cache.lock().await = Some(tools.clone());
        Some(tools)
    }

    fn cached_tool_definitions(&self, server: &str) -> Option<Vec<McpToolDefinition>> {
        let state = self.servers.try_lock().ok()?.get(server).cloned()?;
        let cached = state.tools_cache.try_lock().ok()?.clone();
        cached
    }

    fn server_names(&self) -> Vec<String> {
        let mut names = self
            .servers
            .try_lock()
            .map(|guard| guard.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        names.sort();
        names
    }

    async fn shutdown_transport(&self) {
        self.shutdown().await;
    }

    async fn close_with_timeout(&self, budget: Duration) -> McpShutdownReport {
        self.close_within(budget).await
    }

    async fn disconnect_server(&self, name: &str) -> bool {
        let server = self.servers.lock().await.remove(name);
        match server {
            Some(server) => {
                self.disconnected
                    .lock()
                    .await
                    .insert(name.to_string(), server.config.clone());
                shutdown_server(server).await;
                true
            }
            None => false,
        }
    }

    async fn reconnect_server(&self, name: &str) -> Result<bool, McpClientError> {
        let live = self
            .servers
            .lock()
            .await
            .get(name)
            .map(|server| server.config.clone());
        let config = match live {
            Some(config) => config,
            None => match self.disconnected.lock().await.remove(name) {
                Some(config) => config,
                None => return Ok(false),
            },
        };
        self.remove_server(name).await;
        if let Err(error) = self.add_server(config.clone()).await {
            self.disconnected
                .lock()
                .await
                .insert(name.to_string(), config);
            return Err(error);
        }
        Ok(true)
    }
}

async fn shutdown_server<M: RemoteMode>(server: Arc<RemoteServer<M>>) {
    if let Some(handle) = M::cancel_server(server).await {
        let _ = handle.await;
    }
}

async fn initialize_server<M: RemoteMode>(
    http: &reqwest::Client,
    server: &Arc<RemoteServer<M>>,
) -> Result<(), McpClientError> {
    let init_params = json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {"tools": {}},
        "clientInfo": {
            "name": "rebon",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    let response = send_jsonrpc_request(http, server, "initialize", init_params).await?;
    if let Some(err) = response.error {
        return Err(McpClientError::Transport(format!(
            "initialize failed: {} ({})",
            err.message, err.code
        )));
    }
    send_jsonrpc_notification(http, server, "notifications/initialized", json!({})).await
}

async fn send_jsonrpc_request<M: RemoteMode>(
    http: &reqwest::Client,
    server: &Arc<RemoteServer<M>>,
    method: &str,
    params: Value,
) -> Result<JsonRpcResponse, McpClientError> {
    let id = server.next_id.fetch_add(1, Ordering::Relaxed);
    let frame = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    M::send_request(http, server, id, method, &frame).await
}

async fn send_jsonrpc_notification<M: RemoteMode>(
    http: &reqwest::Client,
    server: &Arc<RemoteServer<M>>,
    method: &str,
    params: Value,
) -> Result<(), McpClientError> {
    let frame = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    });
    M::send_notification(http, server, &frame).await
}

fn build_headers(
    configured: &[(String, String)],
    accept: &'static str,
) -> Result<HeaderMap, McpClientError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static(accept));
    for (key, value) in configured {
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|err| {
            McpClientError::Transport(format!("invalid HTTP header `{key}`: {err}"))
        })?;
        let value = HeaderValue::from_str(value).map_err(|err| {
            McpClientError::Transport(format!("invalid value for HTTP header `{key}`: {err}"))
        })?;
        headers.insert(name, value);
    }
    Ok(headers)
}

fn parse_jsonrpc_response(
    value: Value,
    strict_exclusivity: bool,
) -> Result<JsonRpcResponse, McpClientError> {
    let object = value.as_object().ok_or_else(|| {
        McpClientError::Transport(format!("JSON-RPC response must be an object: {value}"))
    })?;
    match object.get("jsonrpc").and_then(|v| v.as_str()) {
        Some("2.0") => {}
        Some(other) => {
            return Err(McpClientError::Transport(format!(
                "unsupported JSON-RPC version `{other}`"
            )))
        }
        None => return Err(McpClientError::Transport("missing JSON-RPC version".into())),
    }
    if strict_exclusivity && (object.contains_key("result") == object.contains_key("error")) {
        return Err(McpClientError::Transport(
            "JSON-RPC response must contain exactly one of result or error".into(),
        ));
    }
    let error = object
        .get("error")
        .map(|err| {
            let err_object = err.as_object().ok_or_else(|| {
                McpClientError::Transport(format!("JSON-RPC error must be an object: {err}"))
            })?;
            let code = err_object
                .get("code")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| {
                    McpClientError::Transport(format!("JSON-RPC error missing numeric code: {err}"))
                })?;
            let message = err_object
                .get("message")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    McpClientError::Transport(format!(
                        "JSON-RPC error missing string message: {err}"
                    ))
                })?
                .to_string();
            Ok(JsonRpcError { code, message })
        })
        .transpose()?;
    Ok(JsonRpcResponse {
        result: object.get("result").cloned(),
        error,
    })
}

// ============================= Streamable HTTP =============================

#[derive(Debug, Default)]
pub struct HttpMode;

#[derive(Debug, Default)]
pub struct HttpServerState {
    session_id: Mutex<Option<HeaderValue>>,
}

pub type HttpMcpClient = RemoteMcpClient<HttpMode>;

#[async_trait]
impl RemoteMode for HttpMode {
    type State = HttpServerState;
    const ACCEPT_HEADER: &'static str = "application/json, text/event-stream";

    async fn connect(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<(), McpClientError> {
        tokio::select! {
            biased;
            _ = &mut cancel => Err(McpClientError::Transport("[STALE_PROVIDER] MCP construction cancelled".into())),
            res = initialize_server(http, server) => res,
        }
    }

    async fn send_request(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        _id: i64,
        _method: &str,
        frame: &Value,
    ) -> Result<JsonRpcResponse, McpClientError> {
        let response = send_http_post(http, server, frame).await?;
        let value = read_jsonrpc_body(response, false).await?;
        parse_jsonrpc_response(value, true)
    }

    async fn send_notification(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        frame: &Value,
    ) -> Result<(), McpClientError> {
        let response = send_http_post(http, server, frame).await?;
        let _ = read_jsonrpc_body(response, true).await?;
        Ok(())
    }
}

async fn send_http_post(
    http: &reqwest::Client,
    server: &Arc<RemoteServer<HttpMode>>,
    frame: &Value,
) -> Result<Response, McpClientError> {
    let mut headers = server.headers.clone();
    if let Some(session_id) = server.state.session_id.lock().await.clone() {
        headers.insert(MCP_SESSION_ID, session_id);
    }
    let response = http
        .post(&server.config.url)
        .headers(headers)
        .timeout(server.config.effective_timeout())
        .json(frame)
        .send()
        .await
        .map_err(|err| McpClientError::Transport(format!("http post failed: {err}")))?;
    if let Some(session_id) = response.headers().get(MCP_SESSION_ID).cloned() {
        *server.state.session_id.lock().await = Some(session_id);
    }
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(McpClientError::Transport(format!(
            "HTTP MCP server returned {status}: {body}"
        )));
    }
    Ok(response)
}

async fn read_jsonrpc_body(response: Response, allow_empty: bool) -> Result<Value, McpClientError> {
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_ascii_lowercase());
    let body = response.text().await.map_err(|err| {
        McpClientError::Transport(format!("invalid JSON-RPC response body: {err}"))
    })?;
    if body.trim().is_empty() {
        return if allow_empty {
            Ok(Value::Null)
        } else {
            Err(McpClientError::Transport("empty JSON-RPC response".into()))
        };
    }
    if content_type
        .as_deref()
        .is_some_and(|value| value.starts_with("text/event-stream"))
    {
        parse_sse_jsonrpc_response(&body)
    } else {
        serde_json::from_str::<Value>(&body).map_err(|err| {
            McpClientError::Transport(format!("invalid JSON-RPC response: {err}; body: {body}"))
        })
    }
}

fn parse_sse_jsonrpc_response(body: &str) -> Result<Value, McpClientError> {
    let mut parser = SseParser::default();
    let mut events = parser.push_str(body);
    if !parser.buffer.trim().is_empty() {
        events.extend(parser.push_str("\n\n"));
    }
    for event in events {
        if event.data.is_empty() {
            continue;
        }
        let value = serde_json::from_str::<Value>(&event.data).map_err(|err| {
            McpClientError::Transport(format!(
                "invalid JSON-RPC SSE data: {err}; data: {}",
                event.data
            ))
        })?;
        if value.get("jsonrpc").is_some()
            || value.get("result").is_some()
            || value.get("error").is_some()
        {
            return Ok(value);
        }
    }
    Err(McpClientError::Transport(
        "text/event-stream response did not contain JSON-RPC data".into(),
    ))
}

// =============================== Legacy SSE ================================

#[derive(Debug, Default)]
pub struct SseMode;

#[derive(Debug, Default)]
pub struct SseServerState {
    post_url: Mutex<Option<String>>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<JsonRpcResponse, McpClientError>>>>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
}

pub type SseMcpClient = RemoteMcpClient<SseMode>;

struct PendingReader(Option<tokio::task::AbortHandle>);

impl Drop for PendingReader {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

#[async_trait]
impl RemoteMode for SseMode {
    type State = SseServerState;
    const ACCEPT_HEADER: &'static str = "application/json";

    async fn connect(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        mut cancel: oneshot::Receiver<()>,
    ) -> Result<(), McpClientError> {
        let connect = http
            .get(&server.config.url)
            .headers(sse_get_headers(&server.headers))
            .timeout(server.config.effective_timeout())
            .send();
        let response = tokio::select! {
            biased;
            _ = &mut cancel => return Err(McpClientError::Transport("[STALE_PROVIDER] MCP construction cancelled".into())),
            response = connect => response,
        }
        .map_err(|err| McpClientError::Transport(format!("SSE connect failed: {err}")))?;
        let status = response.status();
        if !status.is_success() {
            let body = tokio::select! {
                biased;
                _ = &mut cancel => return Err(McpClientError::Transport("[STALE_PROVIDER] MCP construction cancelled".into())),
                body = response.text() => body.unwrap_or_default(),
            };
            return Err(McpClientError::Transport(format!(
                "SSE MCP server returned {status}: {body}"
            )));
        }

        let (endpoint_tx, endpoint_rx) = oneshot::channel();
        let reader_server = Arc::clone(server);
        let reader_handle = tokio::spawn(async move {
            run_sse_reader(reader_server, response, Some(endpoint_tx)).await;
        });
        let mut pending_reader = PendingReader(Some(reader_handle.abort_handle()));
        *server.state.reader_handle.lock().await = Some(reader_handle);

        let handshake = async {
            let post_url =
                match tokio::time::timeout(server.config.effective_timeout(), endpoint_rx).await {
                    Ok(Ok(post_url)) => post_url,
                    Ok(Err(_)) => {
                        return Err(McpClientError::Transport(
                            "SSE stream closed before endpoint event".into(),
                        ))
                    }
                    Err(_) => {
                        return Err(McpClientError::Transport(
                            "timed out waiting for SSE endpoint event".into(),
                        ))
                    }
                };
            *server.state.post_url.lock().await = Some(post_url);
            initialize_server(http, server).await
        };
        let initialized = tokio::select! {
            biased;
            _ = &mut cancel => Err(McpClientError::Transport("[STALE_PROVIDER] MCP construction cancelled".into())),
            result = handshake => result,
        };
        if let Err(err) = initialized {
            shutdown_server(Arc::clone(server)).await;
            return Err(err);
        }
        pending_reader.0.take();
        Ok(())
    }

    async fn send_request(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        id: i64,
        method: &str,
        frame: &Value,
    ) -> Result<JsonRpcResponse, McpClientError> {
        let (tx, rx) = oneshot::channel();
        server.state.pending.lock().await.insert(id, tx);
        if let Err(err) = post_sse_jsonrpc(http, server, frame).await {
            server.state.pending.lock().await.remove(&id);
            return Err(err);
        }
        match tokio::time::timeout(server.config.effective_timeout(), rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(McpClientError::Transport(
                "SSE response channel closed".into(),
            )),
            Err(_) => {
                server.state.pending.lock().await.remove(&id);
                Err(McpClientError::Transport(format!(
                    "timed out waiting for JSON-RPC response to `{method}`"
                )))
            }
        }
    }

    async fn send_notification(
        http: &reqwest::Client,
        server: &Arc<RemoteServer<Self>>,
        frame: &Value,
    ) -> Result<(), McpClientError> {
        post_sse_jsonrpc(http, server, frame).await
    }

    async fn cancel_server(server: Arc<RemoteServer<Self>>) -> Option<JoinHandle<()>> {
        let handle = server.state.reader_handle.lock().await.take();
        if let Some(handle) = handle.as_ref() {
            handle.abort();
        }
        fail_all_pending(&server, "SSE MCP server shut down").await;
        handle
    }

    fn abort_on_drop(server: &RemoteServer<Self>) {
        if let Ok(mut handle) = server.state.reader_handle.try_lock() {
            if let Some(handle) = handle.take() {
                handle.abort();
            }
        }
    }
}

fn sse_get_headers(base: &HeaderMap) -> HeaderMap {
    let mut headers = base.clone();
    headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
    headers.remove(CONTENT_TYPE);
    headers
}

async fn post_sse_jsonrpc(
    http: &reqwest::Client,
    server: &Arc<RemoteServer<SseMode>>,
    frame: &Value,
) -> Result<(), McpClientError> {
    let post_url = server
        .state
        .post_url
        .lock()
        .await
        .clone()
        .ok_or_else(|| McpClientError::Transport("SSE post endpoint is not established".into()))?;
    let response = http
        .post(post_url)
        .headers(server.headers.clone())
        .timeout(server.config.effective_timeout())
        .json(frame)
        .send()
        .await
        .map_err(|err| McpClientError::Transport(format!("SSE JSON-RPC post failed: {err}")))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(McpClientError::Transport(format!(
            "SSE MCP post returned {status}: {body}"
        )));
    }
    Ok(())
}

async fn run_sse_reader(
    server: Arc<RemoteServer<SseMode>>,
    mut response: reqwest::Response,
    mut endpoint_tx: Option<oneshot::Sender<String>>,
) {
    let base_url = server.config.url.clone();
    let mut parser = SseParser::default();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let text = String::from_utf8_lossy(&chunk);
                for event in parser.push_str(&text) {
                    handle_sse_event(&server, &base_url, event, &mut endpoint_tx).await;
                }
            }
            Ok(None) => {
                fail_all_pending(&server, "SSE stream closed").await;
                return;
            }
            Err(err) => {
                fail_all_pending(&server, &format!("SSE stream read failed: {err}")).await;
                return;
            }
        }
    }
}

async fn handle_sse_event(
    server: &Arc<RemoteServer<SseMode>>,
    base_url: &str,
    event: SseEvent,
    endpoint_tx: &mut Option<oneshot::Sender<String>>,
) {
    if event.event.as_deref() == Some("endpoint") {
        if let Some(tx) = endpoint_tx.take() {
            let _ = tx.send(resolve_endpoint(base_url, event.data.trim()));
        }
        return;
    }
    if event.data.trim().is_empty() {
        return;
    }
    let value = match serde_json::from_str::<Value>(&event.data) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!(server = %server.config.name, error = %err, data = %event.data, "invalid MCP SSE JSON-RPC event");
            return;
        }
    };
    if value.get("method").is_some() && value.get("id").is_none() {
        tracing::debug!(server = %server.config.name, event = %value, "MCP SSE notification ignored");
        return;
    }
    let Some(id) = value.get("id").and_then(|id| id.as_i64()) else {
        return;
    };
    let parsed = parse_jsonrpc_response(value, false);
    if let Some(tx) = server.state.pending.lock().await.remove(&id) {
        let _ = tx.send(parsed);
    }
}

fn resolve_endpoint(base_url: &str, endpoint: &str) -> String {
    if let Ok(url) = reqwest::Url::parse(endpoint) {
        return url.to_string();
    }
    reqwest::Url::parse(base_url)
        .and_then(|base| base.join(endpoint))
        .map(|url| url.to_string())
        .unwrap_or_else(|_| endpoint.to_string())
}

async fn fail_all_pending(server: &Arc<RemoteServer<SseMode>>, message: &str) {
    let pending = std::mem::take(&mut *server.state.pending.lock().await);
    for (_, tx) in pending {
        let _ = tx.send(Err(McpClientError::Transport(message.to_string())));
    }
}

// =============================== SSE Parser ================================

#[derive(Debug, Default)]
struct SseParser {
    buffer: String,
}

#[derive(Debug, PartialEq, Eq)]
struct SseEvent {
    event: Option<String>,
    data: String,
}

impl SseParser {
    fn push_str(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        while let Some((idx, sep_len)) = find_event_separator(&self.buffer) {
            let raw = self.buffer[..idx].to_string();
            self.buffer.drain(..idx + sep_len);
            if let Some(event) = parse_sse_event(&raw) {
                events.push(event);
            }
        }
        events
    }
}

fn find_event_separator(buffer: &str) -> Option<(usize, usize)> {
    [("\r\n\r\n", 4), ("\n\n", 2), ("\r\r", 2)]
        .iter()
        .filter_map(|(needle, len)| buffer.find(needle).map(|idx| (idx, *len)))
        .min_by_key(|(idx, _)| *idx)
}

fn parse_sse_event(raw: &str) -> Option<SseEvent> {
    let mut event = None;
    let mut data_lines = Vec::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = Some(value.to_string()),
            "data" => data_lines.push(value.to_string()),
            _ => {}
        }
    }
    if event.is_none() && data_lines.is_empty() {
        None
    } else {
        Some(SseEvent {
            event,
            data: data_lines.join("\n"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebon_tool::McpClient;
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener as StdTcpListener, TcpStream as StdTcpStream};
    use std::thread;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, oneshot};

    #[derive(Debug)]
    struct TestRequest {
        target: String,
        headers: HashMap<String, String>,
        body: Value,
    }

    fn read_http_request(stream: &mut StdTcpStream) -> TestRequest {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 1024];
        let header_end;
        loop {
            let read = std::io::Read::read(stream, &mut buffer).unwrap();
            assert_ne!(read, 0, "connection closed before headers");
            bytes.extend_from_slice(&buffer[..read]);
            if let Some(pos) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let header_text = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
        let mut headers = HashMap::new();
        for line in header_text.lines().skip(1) {
            if let Some((key, value)) = line.split_once(':') {
                headers.insert(key.to_ascii_lowercase(), value.trim().to_string());
            }
        }
        let content_length = headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        while bytes.len() < header_end + content_length {
            let read = std::io::Read::read(stream, &mut buffer).unwrap();
            assert_ne!(read, 0, "connection closed before body");
            bytes.extend_from_slice(&buffer[..read]);
        }
        let body = serde_json::from_slice(&bytes[header_end..header_end + content_length]).unwrap();
        let target = header_text.lines().next().unwrap().to_string();
        TestRequest {
            target,
            headers,
            body,
        }
    }

    fn write_response(stream: &mut StdTcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
        let mut response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (key, value) in headers {
            response.push_str(key);
            response.push_str(": ");
            response.push_str(value);
            response.push_str("\r\n");
        }
        response.push_str("\r\n");
        response.push_str(body);
        stream.write_all(response.as_bytes()).unwrap();
    }

    fn start_test_server<F>(requests: usize, handler: F) -> String
    where
        F: Fn(TestRequest) -> (String, Vec<(String, String)>, String) + Send + Sync + 'static,
    {
        let listener = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for _ in 0..requests {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_http_request(&mut stream);
                let (status, headers, body) = handler(request);
                let header_refs = headers
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect::<Vec<_>>();
                write_response(&mut stream, &status, &header_refs, &body);
            }
        });
        url
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn http_mcp_uses_the_configured_proxy_even_for_local_addresses() {
        let home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-http-proxy");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let proxy = start_test_server(2, move |request| {
            recorded.lock().expect("proxy request log poisoned").push(request.target);
            if request.body["method"] == "initialize" {
                (
                    "200 OK".into(),
                    vec![("Content-Type".into(), "application/json".into())],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{}}).to_string(),
                )
            } else {
                ("202 Accepted".into(), Vec::new(), String::new())
            }
        });
        rebon_config::save_mcp_proxy_in_dir(home.path(), Some(&proxy)).unwrap();
        let client = HttpMcpClient::new();
        client
            .add_server(HttpServerConfig::new("proxy", "http://127.0.0.1:9/mcp"))
            .await
            .unwrap();
        let targets = seen.lock().expect("proxy request log poisoned");
        assert_eq!(targets.len(), 2);
        assert!(targets
            .iter()
            .all(|target| target.contains("http://127.0.0.1:9/mcp")));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn http_mcp_rejects_a_bad_proxy_before_connecting() {
        let client = HttpMcpClient {
            http: Err("invalid MCP proxy URL".into()),
            servers: Arc::new(Mutex::new(HashMap::new())),
            disconnected: Arc::new(Mutex::new(HashMap::new())),
            _mode: PhantomData,
        };
        let error = client
            .add_server(HttpServerConfig::new("proxy", "http://127.0.0.1:9/mcp"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("invalid MCP proxy URL"));
        assert_eq!(client.server_count().await, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unavailable_proxy_does_not_fall_back_to_the_server() {
        let home =
            rebon_tool::tasks::test_support::TestConfigHome::new("mcp-http-proxy-unavailable");
        let destination = StdTcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let proxy = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
        let worker = thread::spawn(move || {
            let (stream, _) = proxy.accept().unwrap();
            drop(stream);
        });
        rebon_config::save_mcp_proxy_in_dir(home.path(), Some(&proxy_url)).unwrap();
        let client = HttpMcpClient::new();
        let mut config = HttpServerConfig::new(
            "proxy",
            format!("http://{}/mcp", destination.local_addr().unwrap()),
        );
        config.request_timeout = Some(Duration::from_secs(2));
        assert!(client.add_server(config).await.is_err());
        worker.join().unwrap();
        assert_eq!(
            destination.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(client.server_count().await, 0);
    }

    #[test]
    fn parses_jsonrpc_tool_response_content_and_error_flag() {
        let response = parse_jsonrpc_response(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": {"content": [{"type": "text", "text": "ok"}], "isError": true}
            }),
            true,
        )
        .unwrap();
        assert!(response.error.is_none());
        let result = response.result.unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "ok");
    }

    #[test]
    fn parses_jsonrpc_error_response() {
        let response = parse_jsonrpc_response(
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "error": {"code": -32000, "message": "boom"}
            }),
            true,
        )
        .unwrap();
        let err = response.error.unwrap();
        assert_eq!(err.code, -32000);
        assert_eq!(err.message, "boom");
    }

    #[test]
    fn parses_sse_jsonrpc_response_with_multiline_data_and_ignores_comments() {
        let value = parse_sse_jsonrpc_response(
            ": keepalive\n\
             event: message\n\
             data: {\"jsonrpc\":\"2.0\",\n\
             data: \"id\":4,\"result\":{\"tools\":[]}}\n\n",
        )
        .unwrap();
        assert_eq!(value["jsonrpc"], "2.0");
        assert_eq!(value["id"], 4);
        assert_eq!(value["result"]["tools"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn rejects_malformed_jsonrpc_response() {
        let err = parse_jsonrpc_response(json!({"jsonrpc": "2.0", "result": {}, "error": {}}), true)
            .unwrap_err();
        assert!(err.to_string().contains("exactly one of result or error"));
    }

    #[tokio::test]
    async fn persists_session_id_for_initialized_list_and_call() {
        let _home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-http-session-id");
        let seen_methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_methods_for_server = seen_methods.clone();
        let url = start_test_server(4, move |request| {
            let method = request.body["method"].as_str().unwrap().to_string();
            if method != "initialize" {
                assert_eq!(
                    request.headers.get("mcp-session-id").map(String::as_str),
                    Some("abc")
                );
            }
            seen_methods_for_server.lock().unwrap().push(method.clone());
            match method.as_str() {
                "initialize" => (
                    "200 OK".to_string(),
                    vec![
                        ("Content-Type".to_string(), "application/json".to_string()),
                        ("Mcp-Session-Id".to_string(), "abc".to_string()),
                    ],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"mock","version":"1"}}}).to_string(),
                ),
                "notifications/initialized" => {
                    ("202 Accepted".to_string(), Vec::new(), String::new())
                }
                "tools/list" => (
                    "200 OK".to_string(),
                    vec![("Content-Type".to_string(), "application/json".to_string())],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{"tools":[{"name":"search"}]}}).to_string(),
                ),
                "tools/call" => (
                    "200 OK".to_string(),
                    vec![("Content-Type".to_string(), "application/json".to_string())],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{"content":[{"type":"text","text":"ok"}]}}).to_string(),
                ),
                other => panic!("unexpected method {other}"),
            }
        });
        let client = HttpMcpClient::new();
        client
            .add_server(HttpServerConfig::new("patent-search", url))
            .await
            .unwrap();
        assert_eq!(
            client.list_tools("patent-search").await.unwrap(),
            vec!["search"]
        );
        let result = client
            .call_tool(McpToolCall {
                server: "patent-search".to_string(),
                name: "search".to_string(),
                arguments: json!({"q":"abc"}),
            })
            .await
            .unwrap();
        assert_eq!(result.content[0]["text"], "ok");
        assert_eq!(
            *seen_methods.lock().unwrap(),
            vec![
                "initialize".to_string(),
                "notifications/initialized".to_string(),
                "tools/list".to_string(),
                "tools/call".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn initialized_notification_accepts_empty_204_response() {
        let _home =
            rebon_tool::tasks::test_support::TestConfigHome::new("mcp-http-empty-response");
        let url = start_test_server(2, move |request| {
            match request.body["method"].as_str().unwrap() {
                "initialize" => (
                    "200 OK".to_string(),
                    vec![("Content-Type".to_string(), "application/json".to_string())],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{}}).to_string(),
                ),
                "notifications/initialized" => {
                    ("204 No Content".to_string(), Vec::new(), String::new())
                }
                other => panic!("unexpected method {other}"),
            }
        });
        let client = HttpMcpClient::new();
        client
            .add_server(HttpServerConfig::new("empty-notification", url))
            .await
            .unwrap();
        assert_eq!(client.server_count().await, 1);
    }

    #[tokio::test]
    async fn parses_sse_tools_list_response() {
        let _home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-http-sse-response");
        let url = start_test_server(3, move |request| {
            match request.body["method"].as_str().unwrap() {
                "initialize" => (
                    "200 OK".to_string(),
                    vec![("Content-Type".to_string(), "application/json".to_string())],
                    json!({"jsonrpc":"2.0","id":request.body["id"],"result":{}}).to_string(),
                ),
                "notifications/initialized" => {
                    ("202 Accepted".to_string(), Vec::new(), String::new())
                }
                "tools/list" => (
                    "200 OK".to_string(),
                    vec![("Content-Type".to_string(), "text/event-stream".to_string())],
                    format!(
                        ": ping\n\nevent: message\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","id":request.body["id"],"result":{"tools":[{"name":"sse-tool"}]}})
                    ),
                ),
                other => panic!("unexpected method {other}"),
            }
        });
        let client = HttpMcpClient::new();
        client
            .add_server(HttpServerConfig::new("sse", url))
            .await
            .unwrap();
        assert_eq!(client.list_tools("sse").await.unwrap(), vec!["sse-tool"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sse_mcp_uses_the_configured_proxy_for_the_initial_request() {
        let home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-sse-proxy");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).await.unwrap();
                bytes.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8(bytes).unwrap()
        });
        rebon_config::save_mcp_proxy_in_dir(home.path(), Some(&proxy)).unwrap();
        let client = SseMcpClient::new();
        let error = client
            .add_server(SseServerConfig::new("proxy", "http://127.0.0.1:9/sse"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("502"));
        assert!(server.await.unwrap().starts_with("GET http://127.0.0.1:9/sse "));
        client.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sse_mcp_rejects_a_bad_proxy_before_connecting() {
        let client = SseMcpClient {
            http: Err("invalid MCP proxy URL".into()),
            servers: Arc::new(Mutex::new(HashMap::new())),
            disconnected: Arc::new(Mutex::new(HashMap::new())),
            _mode: PhantomData,
        };
        let error = client
            .add_server(SseServerConfig::new("proxy", "http://127.0.0.1:9/sse"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("invalid MCP proxy URL"));
        assert_eq!(client.server_count().await, 0);
        client.shutdown().await;
    }

    #[test]
    fn mcp_sse_parser_handles_endpoint_and_multiline_data() {
        let mut parser = SseParser::default();
        let events = parser.push_str(
            ": ping\n\nevent: endpoint\ndata: /message\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\n\
             data: \"id\":1,\"result\":{}}\n\n",
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("endpoint"));
        assert_eq!(events[0].data, "/message");
        assert_eq!(
            events[1].data,
            "{\"jsonrpc\":\"2.0\",\n\"id\":1,\"result\":{}}"
        );
    }

    #[test]
    fn mcp_sse_resolves_relative_endpoint_against_sse_url() {
        assert_eq!(
            resolve_endpoint("http://127.0.0.1:1234/sse", "/message"),
            "http://127.0.0.1:1234/message"
        );
        assert_eq!(
            resolve_endpoint("http://127.0.0.1:1234/api/sse", "message"),
            "http://127.0.0.1:1234/api/message"
        );
    }

    #[tokio::test]
    async fn mcp_sse_client_initializes_lists_and_calls_tools() {
        let _home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-sse-client");
        let (url, seen_rx) = start_legacy_sse_server().await;
        let client = SseMcpClient::new();
        client
            .add_server(SseServerConfig::new("legacy", url))
            .await
            .unwrap();
        assert_eq!(client.list_tools("legacy").await.unwrap(), vec!["search"]);
        let result = client
            .call_tool(McpToolCall {
                server: "legacy".to_string(),
                name: "search".to_string(),
                arguments: json!({"q":"abc"}),
            })
            .await
            .unwrap();
        assert_eq!(result.content[0]["text"], "ok");
        client.shutdown().await;
        let mut seen = Vec::new();
        let mut seen_rx = seen_rx;
        while let Ok(method) = seen_rx.try_recv() {
            seen.push(method);
        }
        assert_eq!(
            seen,
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn erased_shutdown_closes_sse_reader_and_forgets_reconnect_config() {
        let _home = rebon_tool::tasks::test_support::TestConfigHome::new("mcp-sse-shutdown");
        let (url, _seen) = start_legacy_sse_server().await;
        let client = SseMcpClient::new();
        client
            .add_server(SseServerConfig::new("legacy", url))
            .await
            .unwrap();
        assert!(client.list_tool_definitions("legacy").await.is_some());
        let server = client.get_server("legacy").await.unwrap();
        let reader = server
            .state
            .reader_handle
            .lock()
            .await
            .as_ref()
            .unwrap()
            .abort_handle();
        let erased: &dyn McpClient = &client;
        erased.shutdown_transport().await;
        assert!(reader.is_finished());
        assert_eq!(client.server_count().await, 0);
        assert!(erased.cached_tool_definitions("legacy").is_none());
        client
            .disconnected
            .lock()
            .await
            .insert("legacy".into(), server.config.clone());
        erased.shutdown_transport().await;
        assert!(!erased.reconnect_server("legacy").await.unwrap());
    }

    #[tokio::test]
    async fn mcp_sse_add_server_cleans_up_reader_when_endpoint_timeout() {
        let _home =
            rebon_tool::tasks::test_support::TestConfigHome::new("mcp-sse-endpoint-timeout");
        let (url, disconnected_rx) = start_sse_server_without_endpoint().await;
        let client = SseMcpClient::new();
        let mut config = SseServerConfig::new("no-endpoint", url);
        config.request_timeout = Some(Duration::from_millis(50));
        let err = client.add_server(config).await.unwrap_err();
        assert!(matches!(
            err,
            McpClientError::Transport(message)
                if message.contains("timed out waiting for SSE endpoint event")
                    || message.contains("SSE stream closed before endpoint event")
        ));
        assert!(!client.server_names().contains(&"no-endpoint".to_string()));
        assert_eq!(client.server_count().await, 0);
        tokio::time::timeout(Duration::from_secs(2), disconnected_rx)
            .await
            .expect("server did not observe SSE disconnect")
            .expect("disconnect notification dropped");
    }

    async fn start_sse_server_without_endpoint() -> (String, oneshot::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (disconnected_tx, disconnected_rx) = oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_http_headers(&mut stream).await;
            let headers =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n";
            stream.write_all(headers.as_bytes()).await.unwrap();
            let mut buffer = [0_u8; 1];
            let read = stream.read(&mut buffer).await.unwrap();
            assert_eq!(read, 0);
            let _ = disconnected_tx.send(());
        });
        (format!("http://{addr}/sse"), disconnected_rx)
    }

    async fn start_legacy_sse_server() -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (seen_tx, seen_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (sse_stream, _) = listener.accept().await.unwrap();
            let (post_tx, post_rx) = mpsc::unbounded_channel::<Value>();
            let sse_task = tokio::spawn(write_sse_stream(sse_stream, addr, post_rx));
            for _ in 0..4 {
                let (post_stream, _) = listener.accept().await.unwrap();
                let tx = post_tx.clone();
                let seen_tx = seen_tx.clone();
                tokio::spawn(async move {
                    let request = read_request(post_stream).await;
                    let method = request["method"].as_str().unwrap().to_string();
                    seen_tx.send(method).unwrap();
                    tx.send(request).unwrap();
                });
            }
            sse_task.await.unwrap();
        });
        (format!("http://{addr}/sse"), seen_rx)
    }

    async fn write_sse_stream(
        mut stream: TcpStream,
        addr: SocketAddr,
        mut post_rx: mpsc::UnboundedReceiver<Value>,
    ) {
        read_http_headers(&mut stream).await;
        let headers =
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n";
        stream.write_all(headers.as_bytes()).await.unwrap();
        stream
            .write_all(format!("event: endpoint\ndata: http://{addr}/message\n\n").as_bytes())
            .await
            .unwrap();
        while let Some(request) = post_rx.recv().await {
            let method = request["method"].as_str().unwrap();
            let response = match method {
                "initialize" => Some(
                    json!({"jsonrpc":"2.0","id":request["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{}}}),
                ),
                "notifications/initialized" => None,
                "tools/list" => Some(
                    json!({"jsonrpc":"2.0","id":request["id"],"result":{"tools":[{"name":"search"}]}}),
                ),
                "tools/call" => Some(
                    json!({"jsonrpc":"2.0","id":request["id"],"result":{"content":[{"type":"text","text":"ok"}]}}),
                ),
                other => panic!("unexpected method {other}"),
            };
            if let Some(response) = response {
                stream
                    .write_all(format!("event: message\ndata: {response}\n\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    }

    async fn read_http_headers(stream: &mut TcpStream) {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 1024];
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0);
            bytes.extend_from_slice(&buffer[..read]);
            if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                return;
            }
        }
    }

    async fn read_request(mut stream: TcpStream) -> Value {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 1024];
        let header_end;
        loop {
            let read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0);
            bytes.extend_from_slice(&buffer[..read]);
            if let Some(pos) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let header_text = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
        let content_length = header_text
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap();
        while bytes.len() < header_end + content_length {
            let read = stream.read(&mut buffer).await.unwrap();
            assert_ne!(read, 0);
            bytes.extend_from_slice(&buffer[..read]);
        }
        stream
            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        serde_json::from_slice(&bytes[header_end..header_end + content_length]).unwrap()
    }
}
