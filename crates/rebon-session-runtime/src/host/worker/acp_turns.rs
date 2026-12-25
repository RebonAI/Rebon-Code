//! What a hosted session's turn needs when an ACP agent runs it rather than
//! Rebon's own engine: syncing dynamic config options (`model`,
//! `thought_level`, `mode`), routing `session/request_permission` (to an
//! interactive client when one is attached, or by the session's mode when
//! running unattended), and — for a member of an agent group — handing its
//! turn on as its answer.
//!
//! When no interactive client holds a lease (or in `plan` / `dontAsk` modes),
//! the answer comes from the session's mode and the kind of tool call the
//! agent names (`rebon_acp_client::permission_tool_kind`):
//!
//! | mode                                  | auto-allowed                 |
//! |---------------------------------------|------------------------------|
//! | `plan`, `default`, `dontAsk`, `bubble`| read, search, think, fetch   |
//! | `acceptEdits`, `auto`                 | and edit, delete, move       |
//! | `bypassPermissions`                   | everything                   |
//!
//! In `default`, `acceptEdits`, `auto`, and `bubble` modes, when an
//! interactive client (desktop app, hosted terminal, or web UI) is watching
//! the session, any call outside the auto-allowed set is forwarded to the
//! worker's interactive permission channel so the person approves or rejects
//! it in Rebon's UI. In `plan` and `dontAsk` modes — or when nobody is
//! attached — those calls are refused immediately so unattended jobs never
//! block indefinitely.
//!
//! An ACP agent has no group tools — `rebon mcp serve` is not among the
//! servers it is given — so a member whose turns one runs cannot call
//! `group_send`. Its turn's last message is its answer instead
//! ([`rebon_group::assign::answer_with_turn`]).

use std::sync::{Arc, Mutex};

use rebon_agent_core::backend::{AgentBackendKind, AgentSessionSpec};
use rebon_agent_core::publisher::{
    make_permission_result_response, ChannelPermissionRequestPublisher, OutboundPermissionRequest,
};
use rebon_core::permission::{OutboundPermissionQuery, PermissionAnswer, PermissionQueryOption};
use rebon_permissions::PermissionMode;
use rebon_proto::types::{
    PermissionOption, PermissionOptionKind, PermissionOutcome, RequestPermissionResult,
};
use rebon_session_host::{now_ms, BackgroundJobState, BackgroundStore, JobPlacement};
use rebon_types::ConfigOption;

/// The ACP agent the session's turns go to now, when they go to one the
/// config declares; `None` for Rebon's own engine and for a kernel loop.
pub(crate) fn acp_agent_of(session: &crate::EngineSession) -> Option<String> {
    let current = session.engine_half.runtime.session_agents.current_id();
    crate::rebon_config::load_acp_agents()
        .ok()?
        .into_iter()
        .any(|agent| agent.id.eq_ignore_ascii_case(&current))
        .then_some(current)
}

/// Map Rebon's permission mode to standard ACP `mode` configOption values
/// (as advertised by Google Antigravity `agy acp`: `default`, `accept-edits`,
/// `auto`, `plan`).
pub(crate) fn permission_mode_to_acp_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Plan => "plan",
        PermissionMode::AcceptEdits => "accept-edits",
        PermissionMode::Auto | PermissionMode::BypassPermissions => "auto",
        PermissionMode::Default | PermissionMode::DontAsk | PermissionMode::Bubble => "default",
    }
}

/// Locate a dynamic ACP `ConfigOption` by its `category` (preferred) or `id`.
pub(crate) fn find_config_option<'a>(
    options: &'a [ConfigOption],
    category: &str,
    fallback_id: &str,
) -> Option<&'a ConfigOption> {
    options
        .iter()
        .find(|opt| {
            opt.category
                .as_deref()
                .is_some_and(|cat| cat.eq_ignore_ascii_case(category))
        })
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt.id.eq_ignore_ascii_case(fallback_id))
        })
}

/// Match a user/runtime value against a `ConfigOption`'s advertised values
/// (exact value first, then display name, case-insensitively).
pub(crate) fn match_config_option_value(option: &ConfigOption, wanted: &str) -> Option<String> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return None;
    }
    option
        .options
        .iter()
        .find(|item| item.value.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            option
                .options
                .iter()
                .find(|item| item.name.eq_ignore_ascii_case(wanted))
        })
        .map(|item| item.value.clone())
}

/// Map a Rebon effort level (`low`, `medium`, `high`, `xhigh`, `max`) to a
/// value offered by an ACP agent's `thought_level` configOption.
pub(crate) fn effort_to_acp_thought_level(effort: &str, option: &ConfigOption) -> Option<String> {
    if let Some(exact) = match_config_option_value(option, effort) {
        return Some(exact);
    }
    // Rebon's `max` maps to `xhigh` when the ACP agent tops out at `xhigh`.
    if effort.trim().eq_ignore_ascii_case("max") {
        return match_config_option_value(option, "xhigh")
            .or_else(|| match_config_option_value(option, "high"));
    }
    None
}

/// Returns `base` plus the session's agent-group directory (when the session
/// belongs to a group) so Rebon and ACP members can read `GROUP.md`,
/// `MEMORY.md`, and `handoffs/*.md` without polluting the project workspace.
pub(crate) fn effective_add_dirs_for_session(base: &[String], session_id: &str) -> Vec<String> {
    effective_add_dirs_for_session_in(&crate::rebon_config::config_home_dir(), base, session_id)
}

fn effective_add_dirs_for_session_in(
    config_home: &std::path::Path,
    base: &[String],
    session_id: &str,
) -> Vec<String> {
    let mut dirs = base.to_vec();
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return dirs;
    }
    let store = rebon_group::GroupStore::new(rebon_group::default_root(config_home));
    let member = rebon_group::model::MemberKey {
        agent: rebon_group::AgentKind::REBON.to_string(),
        session_id: session_id.to_string(),
    };
    if let Ok(Some(group)) = store.group_of(&member) {
        let _ = store.ensure_group_doc(&group.id);
        if let Ok(path) = store.group_dir(&group.id) {
            let group_dir = path.to_string_lossy().into_owned();
            if dirs
                .iter()
                .all(|existing| !rebon_group::store::same_dir(existing, &group_dir))
            {
                dirs.push(group_dir);
            }
        }
    }
    dirs
}

/// Ensure the active ACP session is started, sync recorded `model`,
/// `effort_level` (`thought_level`), and `permission_mode` (`mode`) via
/// `session/set_config_option`, and publish the resulting `configOptions`
/// and context window to the worker's IPC server and job state.
pub(crate) async fn prepare_acp_session_for_turn(
    store: &BackgroundStore,
    state: &mut BackgroundJobState,
    ipc: &crate::host::ipc::server::BackgroundIpcServer,
    session: &crate::EngineSession,
) {
    let backend = session.engine_half.runtime.session_agents.current_backend();
    if backend.kind() != AgentBackendKind::Acp {
        return;
    }

    let spec = AgentSessionSpec {
        session_id: session.session_id.clone(),
        cwd: session.cwd.clone(),
        mcp_servers: Vec::new(),
        additional_working_directories: effective_add_dirs_for_session(
            &state.identity.runtime.add_dirs,
            &session.session_id,
        ),
        resume_session_id: None,
    };
    if let Err(err) = backend.start_session(spec).await {
        tracing::warn!(
            job_id = %state.identity.job_id,
            agent = backend.name(),
            error = %err,
            "acp turn: could not pre-start session for config option sync"
        );
        return;
    }

    let mut config_options = backend.session_config_options(&session.session_id);
    if !config_options.is_empty() {
        // 1. Sync model when the recorded model matches one of the ACP agent's
        //    advertised models. Otherwise adopt the agent's current model so
        //    the UI displays the real ACP model instead of Rebon's local one.
        if let Some(model_opt) = find_config_option(&config_options, "model", "model").cloned() {
            let wanted = state
                .identity
                .runtime
                .model
                .as_deref()
                .and_then(|value| match_config_option_value(&model_opt, value));
            if let Some(target_model) = wanted {
                if target_model != model_opt.current_value {
                    match backend
                        .set_config_option(&session.session_id, &model_opt.id, &target_model)
                        .await
                    {
                        Ok(updated) => config_options = updated,
                        Err(err) => tracing::warn!(
                            job_id = %state.identity.job_id,
                            model = %target_model,
                            error = %err,
                            "acp turn: failed to switch ACP model"
                        ),
                    }
                }
            }
        }

        // 2. Sync thinking level (`thought_level`) from `runtime.effort_level`.
        if let Some(effort) = state.identity.runtime.effort_level.clone() {
            if let Some(thought_opt) =
                find_config_option(&config_options, "thought_level", "thought_level").cloned()
            {
                if let Some(target_thought) = effort_to_acp_thought_level(&effort, &thought_opt) {
                    if target_thought != thought_opt.current_value {
                        match backend
                            .set_config_option(
                                &session.session_id,
                                &thought_opt.id,
                                &target_thought,
                            )
                            .await
                        {
                            Ok(updated) => config_options = updated,
                            Err(err) => tracing::warn!(
                                job_id = %state.identity.job_id,
                                thought_level = %target_thought,
                                error = %err,
                                "acp turn: failed to switch ACP thought_level"
                            ),
                        }
                    }
                }
            }
        }

        // 3. Sync permission mode (`mode`) from the live permission mode cell.
        let mode = *session
            .engine_half
            .permission_mode_cell
            .lock()
            .expect("permission mode cell poisoned");
        let wanted_mode = permission_mode_to_acp_mode(mode);
        if let Some(mode_opt) = find_config_option(&config_options, "mode", "mode").cloned() {
            if let Some(target_mode) = match_config_option_value(&mode_opt, wanted_mode) {
                if target_mode != mode_opt.current_value {
                    match backend
                        .set_config_option(&session.session_id, &mode_opt.id, &target_mode)
                        .await
                    {
                        Ok(updated) => config_options = updated,
                        Err(err) => tracing::warn!(
                            job_id = %state.identity.job_id,
                            mode = %target_mode,
                            error = %err,
                            "acp turn: failed to switch ACP mode"
                        ),
                    }
                }
            }
        }

        // Mirror the effective ACP model/thought_level back into the job record
        // so status snapshots and desktop chips reflect what actually runs.
        let effective_model = find_config_option(&config_options, "model", "model")
            .map(|opt| opt.current_value.clone())
            .filter(|v| !v.is_empty());
        let effective_thought =
            find_config_option(&config_options, "thought_level", "thought_level")
                .map(|opt| opt.current_value.clone())
                .filter(|v| !v.is_empty());
        if effective_model.is_some() || effective_thought.is_some() {
            let job_id = state.identity.job_id.clone();
            let _ = store.update_state(&job_id, |current| {
                if let Some(model) = effective_model.as_ref() {
                    current.identity.runtime.model = Some(model.clone());
                }
                if let Some(thought) = effective_thought.as_ref() {
                    if current.identity.runtime.effort_level.is_some() {
                        current.identity.runtime.effort_level = Some(thought.clone());
                    }
                }
                Ok(())
            });
            if let Some(model) = effective_model {
                state.identity.runtime.model = Some(model);
            }
        }
    }

    let context_window = backend.session_context_window(&session.session_id);
    ipc.publish_acp_state(
        store,
        &state.identity.job_id,
        config_options,
        context_window,
    );
}

/// Whether a request for a tool call of `kind` is let through in `mode`.
fn allows(mode: PermissionMode, kind: Option<&str>) -> bool {
    let reads = matches!(kind, Some("read" | "search" | "think" | "fetch"));
    let edits = matches!(kind, Some("edit" | "delete" | "move"));
    match mode {
        PermissionMode::BypassPermissions => true,
        PermissionMode::AcceptEdits | PermissionMode::Auto => reads || edits,
        PermissionMode::Plan
        | PermissionMode::Default
        | PermissionMode::DontAsk
        | PermissionMode::Bubble => reads,
    }
}

/// The answer to one request: the option that allows it once, or the one
/// that refuses it once; cancelled when the agent offered neither.
fn answer(mode: PermissionMode, request: &OutboundPermissionRequest) -> RequestPermissionResult {
    let kind = rebon_acp_client::permission_tool_kind(&request.params);
    let wanted = if allows(mode, kind) {
        PermissionOptionKind::AllowOnce
    } else {
        PermissionOptionKind::RejectOnce
    };
    let option = request
        .params
        .options
        .iter()
        .find(|option| option.kind == wanted);
    tracing::info!(
        kind = kind.unwrap_or("?"),
        title = request.params.title.as_deref().unwrap_or(""),
        mode = mode.as_wire(),
        decision = ?wanted,
        "acp turn: permission answered by the session's mode"
    );
    match option {
        Some(option) => RequestPermissionResult {
            outcome: PermissionOutcome::Selected,
            option_id: Some(option.option_id.clone()),
            updated_input: None,
        },
        None => RequestPermissionResult {
            outcome: PermissionOutcome::Cancelled,
            option_id: None,
            updated_input: None,
        },
    }
}

/// Whether a mode permits prompting an interactive user when a call is not
/// automatically allowed. `Plan` (read-only) and `DontAsk` (deny unmatched)
/// always decide without asking.
fn mode_may_prompt_user(mode: PermissionMode) -> bool {
    matches!(
        mode,
        PermissionMode::Default
            | PermissionMode::AcceptEdits
            | PermissionMode::Auto
            | PermissionMode::Bubble
    )
}

/// Resolve a UI `PermissionAnswer`'s `option_id` back to one of the exact
/// `optionId`s the ACP agent offered on `session/request_permission`.
fn resolve_acp_permission_option_id(
    selected: &str,
    offered: &[PermissionOption],
) -> Option<String> {
    if let Some(exact) = offered.iter().find(|opt| opt.option_id == selected) {
        return Some(exact.option_id.clone());
    }
    let find_kind = |kind: PermissionOptionKind| {
        offered
            .iter()
            .find(|opt| opt.kind == kind)
            .map(|opt| opt.option_id.clone())
    };
    match selected {
        "allow_always" => find_kind(PermissionOptionKind::AllowAlways)
            .or_else(|| find_kind(PermissionOptionKind::AllowOnce)),
        "allow_once" | "allow" => find_kind(PermissionOptionKind::AllowOnce),
        "reject_always" => find_kind(PermissionOptionKind::RejectAlways)
            .or_else(|| find_kind(PermissionOptionKind::RejectOnce)),
        "reject_once" | "reject" | "deny" => find_kind(PermissionOptionKind::RejectOnce),
        _ => None,
    }
}

fn has_interactive_client(store: &BackgroundStore, job_id: &str) -> bool {
    store.read_state(job_id).is_ok_and(|state| {
        state.has_live_client_lease(now_ms()) || state.lease.placement == JobPlacement::Foreground
    })
}

async fn ask_interactive_client(
    request: &OutboundPermissionRequest,
    interactive_tx: &tokio::sync::mpsc::UnboundedSender<OutboundPermissionQuery>,
) -> Option<RequestPermissionResult> {
    let (response_tx, response_rx) = tokio::sync::oneshot::channel();
    let tool_name = request
        .params
        .tool_name
        .clone()
        .or_else(|| request.params.title.clone())
        .unwrap_or_else(|| {
            rebon_acp_client::permission_tool_kind(&request.params)
                .unwrap_or("tool")
                .to_string()
        });
    let title = request
        .params
        .title
        .clone()
        .unwrap_or_else(|| tool_name.clone());
    let message = request.params.message.clone().unwrap_or_default();
    let options = request
        .params
        .options
        .iter()
        .map(|opt| PermissionQueryOption {
            option_id: opt.option_id.clone(),
            label: opt.name.clone(),
            kind: opt.kind,
        })
        .collect();
    let query = OutboundPermissionQuery {
        id: 0,
        tool_name,
        tool_call_id: request.params.tool_call.tool_call_id.clone(),
        session_id: request.params.session_id.clone(),
        title,
        message,
        tool_input: request.params.tool_input.clone(),
        metadata: request.params.metadata.clone(),
        options,
        response_tx,
    };
    if interactive_tx.send(query).is_err() {
        return None;
    }
    let answer = response_rx.await.ok()?;
    Some(match answer {
        PermissionAnswer::Selected {
            option_id,
            updated_input,
            ..
        } => match resolve_acp_permission_option_id(&option_id, &request.params.options) {
            Some(resolved) => RequestPermissionResult {
                outcome: PermissionOutcome::Selected,
                option_id: Some(resolved),
                updated_input,
            },
            None => RequestPermissionResult {
                outcome: PermissionOutcome::Cancelled,
                option_id: None,
                updated_input: None,
            },
        },
        PermissionAnswer::Cancelled => RequestPermissionResult {
            outcome: PermissionOutcome::Cancelled,
            option_id: None,
            updated_input: None,
        },
    })
}

/// A publisher for this turn's permission requests, answered by the
/// session's mode as it stands when each arrives (`/mode` between two
/// requests counts). The answering task ends with the turn, when the last
/// copy of the publisher goes.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn permission_publisher(
    mode: Arc<Mutex<PermissionMode>>,
) -> ChannelPermissionRequestPublisher {
    let (publisher, mut requests) = ChannelPermissionRequestPublisher::new();
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            let mode = *mode.lock().expect("permission mode cell poisoned");
            let result = answer(mode, &request);
            let _ = request
                .response_tx
                .send(make_permission_result_response(request.request_id, result));
        }
    });
    publisher
}

/// A publisher for hosted ACP turns: auto-allows operations permitted by the
/// session's mode, forwards operations requiring confirmation to an attached
/// interactive client (desktop app / hosted TUI / mobile) via `interactive_tx`,
/// and falls back to policy refusal when running unattended or in `plan` /
/// `dontAsk` modes.
pub(crate) fn interactive_permission_publisher(
    mode: Arc<Mutex<PermissionMode>>,
    store: BackgroundStore,
    job_id: String,
    interactive_tx: tokio::sync::mpsc::UnboundedSender<OutboundPermissionQuery>,
) -> ChannelPermissionRequestPublisher {
    let (publisher, mut requests) = ChannelPermissionRequestPublisher::new();
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            let current_mode = *mode.lock().expect("permission mode cell poisoned");
            let kind = rebon_acp_client::permission_tool_kind(&request.params);
            let result = if allows(current_mode, kind) {
                answer(current_mode, &request)
            } else if mode_may_prompt_user(current_mode) && has_interactive_client(&store, &job_id)
            {
                match ask_interactive_client(&request, &interactive_tx).await {
                    Some(interactive_result) => interactive_result,
                    None => answer(current_mode, &request),
                }
            } else {
                answer(current_mode, &request)
            };
            let _ = request
                .response_tx
                .send(make_permission_result_response(request.request_id, result));
        }
    });
    publisher
}

/// After a turn an ACP agent ran: when the session is a member of an agent
/// group, the turn's last message (read from the session's transcript)
/// answers what it had been asked and had not answered.
pub(crate) fn answer_group_with_turn(session_id: &str, last_message: Option<String>) {
    let Some(text) = last_message else {
        return;
    };
    let store = rebon_group::GroupStore::new(rebon_group::default_root(
        &crate::rebon_config::config_home_dir(),
    ));
    let member = rebon_group::model::MemberKey {
        agent: rebon_group::AgentKind::REBON.to_string(),
        session_id: session_id.to_string(),
    };
    match rebon_group::assign::answer_with_turn(&store, &member, &text) {
        Ok(replies) if !replies.is_empty() => tracing::info!(
            session_id,
            replies = replies.len(),
            "acp turn: the turn answered its group"
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            session_id,
            error = %format!("{error:#}"),
            "acp turn: the turn's answer could not be posted to its group"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rebon_proto::types::{PermissionOption, RequestPermissionParams};

    fn request(kind: Option<&str>, options: &[PermissionOptionKind]) -> RequestPermissionParams {
        serde_json::from_value(serde_json::json!({
            "sessionId": "s-1",
            "toolCall": { "toolCallId": "call-1" },
            "options": options
                .iter()
                .enumerate()
                .map(|(index, kind)| serde_json::to_value(PermissionOption {
                    option_id: format!("o{index}"),
                    name: format!("{kind:?}"),
                    kind: *kind,
                })
                .unwrap())
                .collect::<Vec<_>>(),
            "metadata": kind.map(|kind| serde_json::json!({ "toolKind": kind })),
        }))
        .unwrap()
    }

    const ALL: [PermissionOptionKind; 4] = [
        PermissionOptionKind::AllowAlways,
        PermissionOptionKind::AllowOnce,
        PermissionOptionKind::RejectOnce,
        PermissionOptionKind::RejectAlways,
    ];

    fn decide(mode: PermissionMode, kind: Option<&str>) -> Option<String> {
        let (response_tx, _response_rx) = tokio::sync::oneshot::channel();
        let outbound = OutboundPermissionRequest {
            request_id: rebon_proto::types::RequestId::Number(1),
            params: request(kind, &ALL),
            response_tx,
        };
        answer(mode, &outbound).option_id
    }

    #[test]
    fn each_mode_lets_through_its_kinds_of_call_and_refuses_the_rest() {
        const ALLOW: Option<&str> = Some("o1");
        const REJECT: Option<&str> = Some("o2");
        let cases: &[(PermissionMode, &[(&str, Option<&str>)])] = &[
            (
                PermissionMode::Plan,
                &[
                    ("read", ALLOW),
                    ("search", ALLOW),
                    ("fetch", ALLOW),
                    ("think", ALLOW),
                    ("edit", REJECT),
                    ("delete", REJECT),
                    ("execute", REJECT),
                    ("other", REJECT),
                ],
            ),
            (
                PermissionMode::AcceptEdits,
                &[
                    ("read", ALLOW),
                    ("edit", ALLOW),
                    ("move", ALLOW),
                    ("delete", ALLOW),
                    ("execute", REJECT),
                    ("other", REJECT),
                ],
            ),
            (
                PermissionMode::Auto,
                &[("edit", ALLOW), ("execute", REJECT)],
            ),
            (
                PermissionMode::Default,
                &[("read", ALLOW), ("edit", REJECT), ("execute", REJECT)],
            ),
            (
                PermissionMode::BypassPermissions,
                &[("execute", ALLOW), ("other", ALLOW), ("edit", ALLOW)],
            ),
        ];
        for (mode, kinds) in cases {
            for (kind, expected) in *kinds {
                assert_eq!(
                    decide(*mode, Some(kind)).as_deref(),
                    *expected,
                    "{mode:?} / {kind}"
                );
            }
        }
    }

    #[test]
    fn a_call_of_no_named_kind_is_a_persons_to_allow() {
        assert_eq!(
            decide(PermissionMode::AcceptEdits, None).as_deref(),
            Some("o2")
        );
        assert_eq!(
            decide(PermissionMode::BypassPermissions, None).as_deref(),
            Some("o1")
        );
    }

    #[test]
    fn a_standing_grant_is_never_chosen_and_a_missing_option_cancels() {
        let (response_tx, _response_rx) = tokio::sync::oneshot::channel();
        let only_always = OutboundPermissionRequest {
            request_id: rebon_proto::types::RequestId::Number(1),
            params: request(
                Some("read"),
                &[
                    PermissionOptionKind::AllowAlways,
                    PermissionOptionKind::RejectOnce,
                ],
            ),
            response_tx,
        };
        let result = answer(PermissionMode::BypassPermissions, &only_always);
        assert_eq!(result.outcome, PermissionOutcome::Cancelled);
        assert_eq!(result.option_id, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_publisher_answers_by_the_mode_as_it_is_when_asked() {
        let mode = Arc::new(Mutex::new(PermissionMode::Plan));
        let publisher = permission_publisher(Arc::clone(&mode));
        let refused = publisher
            .request_permission(request(Some("edit"), &ALL))
            .await
            .unwrap();
        assert_eq!(refused.option_id.as_deref(), Some("o2"));

        *mode.lock().unwrap() = PermissionMode::AcceptEdits;
        let allowed = publisher
            .request_permission(request(Some("edit"), &ALL))
            .await
            .unwrap();
        assert_eq!(allowed.option_id.as_deref(), Some("o1"), "/mode counts");
    }

    #[test]
    fn permission_mode_and_effort_map_to_acp_config_values() {
        assert_eq!(permission_mode_to_acp_mode(PermissionMode::Plan), "plan");
        assert_eq!(
            permission_mode_to_acp_mode(PermissionMode::AcceptEdits),
            "accept-edits"
        );
        assert_eq!(permission_mode_to_acp_mode(PermissionMode::Auto), "auto");
        assert_eq!(
            permission_mode_to_acp_mode(PermissionMode::BypassPermissions),
            "auto"
        );
        assert_eq!(
            permission_mode_to_acp_mode(PermissionMode::Default),
            "default"
        );

        let thought_opt = ConfigOption {
            id: "thought_level".into(),
            name: "Thought level".into(),
            description: None,
            category: Some("thought_level".into()),
            option_type: rebon_types::ConfigOptionType::Select,
            current_value: "high".into(),
            options: vec![
                rebon_types::ConfigOptionValue {
                    value: "low".into(),
                    name: "Low".into(),
                    description: None,
                },
                rebon_types::ConfigOptionValue {
                    value: "xhigh".into(),
                    name: "XHigh".into(),
                    description: None,
                },
            ],
        };
        assert_eq!(
            effort_to_acp_thought_level("low", &thought_opt).as_deref(),
            Some("low")
        );
        assert_eq!(
            effort_to_acp_thought_level("max", &thought_opt).as_deref(),
            Some("xhigh")
        );
    }

    #[test]
    fn interactive_permission_answer_maps_canonical_ids_to_agent_option_ids() {
        let offered = vec![
            PermissionOption {
                option_id: "allow".into(),
                name: "Allow".into(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                option_id: "always".into(),
                name: "Allow always".into(),
                kind: PermissionOptionKind::AllowAlways,
            },
            PermissionOption {
                option_id: "reject".into(),
                name: "Reject".into(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ];
        assert_eq!(
            resolve_acp_permission_option_id("allow", &offered).as_deref(),
            Some("allow")
        );
        assert_eq!(
            resolve_acp_permission_option_id("allow_always", &offered).as_deref(),
            Some("always")
        );
        assert_eq!(
            resolve_acp_permission_option_id("reject_once", &offered).as_deref(),
            Some("reject")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interactive_publisher_prompts_attached_client_and_refuses_when_unattended() {
        let dir = tempfile::tempdir().unwrap();
        let store = BackgroundStore::new(dir.path().to_path_buf());
        let mut job = BackgroundJobState::new(
            "run".into(),
            dir.path().to_string_lossy().into_owned(),
            rebon_session_host::BackgroundRuntimeFields {
                provider: None,
                model: None,
                fast_mode: None,
                channels: Vec::new(),
                development_channels: Vec::new(),
                provider_format: None,
                ui_mode: None,
                effort_level: None,
                permission_mode: None,
                capability_mode: rebon_types::AgentCapabilityMode::Normal,
                settings: Vec::new(),
                add_dirs: Vec::new(),
                plugin_dirs: Vec::new(),
                mcp_configs: Vec::new(),
                strict_mcp_config: false,
            },
            None,
        );
        let job_id = job.identity.job_id.clone();
        store.write_state(&job).unwrap();

        let mode = Arc::new(Mutex::new(PermissionMode::Default));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let publisher =
            interactive_permission_publisher(Arc::clone(&mode), store.clone(), job_id.clone(), tx);

        // No active client lease -> unattended refusal without touching interactive channel.
        let unattended = publisher
            .request_permission(request(Some("execute"), &ALL))
            .await
            .unwrap();
        assert_eq!(unattended.option_id.as_deref(), Some("o2"));
        assert!(rx.try_recv().is_err());

        // Attach an interactive App lease -> request reaches the UI channel and returns its choice.
        job.touch_client_lease(
            rebon_session_host::ClientLease {
                client_id: "desktop-1".into(),
                kind: rebon_session_host::ClientLeaseKind::App,
                pid: None,
                updated_at_ms: now_ms(),
            },
            now_ms(),
        );
        store.write_state(&job).unwrap();

        let responder = tokio::spawn(async move {
            let query = rx.recv().await.expect("interactive query received");
            let _ = query.response_tx.send(PermissionAnswer::Selected {
                option_id: "o1".into(),
                updated_input: None,
                extra_text: None,
            });
        });
        let approved = publisher
            .request_permission(request(Some("execute"), &ALL))
            .await
            .unwrap();
        responder.await.unwrap();
        assert_eq!(approved.outcome, PermissionOutcome::Selected);
        assert_eq!(approved.option_id.as_deref(), Some("o1"));
    }

    #[test]
    fn group_members_receive_their_group_dir_as_additional_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = rebon_group::GroupStore::new(rebon_group::default_root(dir.path()));
        let group = store.create("handoff", "C:/work/proj").unwrap();
        store
            .join(
                &group.id,
                rebon_group::Member {
                    agent: rebon_group::AgentKind::REBON.into(),
                    session_id: "s-member".into(),
                    alias: "agy".into(),
                    role: None,
                    delivery: rebon_group::Delivery::Auto,
                    joined_at_ms: 1,
                },
            )
            .unwrap();

        let base = vec!["C:/extra".to_string()];
        let expected_group_dir = store
            .group_dir(&group.id)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let member_dirs = effective_add_dirs_for_session_in(dir.path(), &base, "s-member");
        assert_eq!(member_dirs.len(), 2);
        assert_eq!(member_dirs[0], "C:/extra");
        assert!(rebon_group::store::same_dir(
            &member_dirs[1],
            &expected_group_dir
        ));
        assert!(store.group_doc_path(&group.id).is_file());

        // Deduplicates when already present.
        let deduped = effective_add_dirs_for_session_in(dir.path(), &member_dirs, "s-member");
        assert_eq!(deduped.len(), 2);

        // Sessions outside any group keep base unchanged.
        let outsider = effective_add_dirs_for_session_in(dir.path(), &base, "s-other");
        assert_eq!(outsider, base);
    }

    /// Live end-to-end smoke test verifying that a real `agy acp` group member:
    /// 1. Receives only a concise 3-line pointer prompt instead of a >800-char inline task;
    /// 2. Automatically receives `<config_home>/groups/<group-id>` via `additional_working_directories`;
    /// 3. Reads `handoffs/<id>.md` on its own and completes the task;
    /// 4. Has its reply automatically archived into `## Result` with `status: done` and surfaced
    ///    to the asking agent with the handoff file path.
    #[tokio::test]
    #[ignore]
    async fn live_agy_acp_group_handoff_doc_end_to_end() {
        use rebon_acp_client::{AcpAgentBackend, AcpBackendConfig, AgentCommand};
        use rebon_agent_core::{AgentBackend, MemorySessionUpdatePublisher, PromptRequest};
        use rebon_group::assign::{self, Access};
        use rebon_group::model::{Delivery, Member, MemberKey, Via};
        use rebon_group::{render, AgentKind, GroupStore};
        use rebon_types::{ContentBlock, PromptCancel, SessionUpdate, TextContent};

        let config_home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let cwd_str = work.path().to_string_lossy().into_owned();

        let store = GroupStore::new(rebon_group::default_root(config_home.path()));
        let group = store.create("handoff-live", &cwd_str).unwrap();
        let lead = MemberKey {
            agent: AgentKind::REBON.into(),
            session_id: "s-lead".into(),
        };
        let agy = MemberKey {
            agent: AgentKind::REBON.into(),
            session_id: "s-agy-member".into(),
        };
        store
            .join(
                &group.id,
                Member {
                    agent: lead.agent.clone(),
                    session_id: lead.session_id.clone(),
                    alias: "Lead".into(),
                    role: Some("main planner".into()),
                    delivery: Delivery::Auto,
                    joined_at_ms: 1,
                },
            )
            .unwrap();
        store
            .join(
                &group.id,
                Member {
                    agent: agy.agent.clone(),
                    session_id: agy.session_id.clone(),
                    alias: "Agy".into(),
                    role: Some("reviewer".into()),
                    delivery: Delivery::Auto,
                    joined_at_ms: 2,
                },
            )
            .unwrap();

        let padding = "Background context sentence for architecture review. ".repeat(18);
        let full_task = format!(
            "Audit handoff token verification\n\n{padding}\n\nVerification requirement: \
             reply with ONLY the exact token `HANDOFF_DOC_AGY_LIVE_7319` and nothing else."
        );
        assert!(full_task.chars().count() > rebon_group::handoff_doc::LONG_MESSAGE_CHARS);

        let task = store
            .append_awaited(&group.id, &lead, "Agy", &full_task)
            .unwrap();
        let task_id = task.id.clone().unwrap();
        let handoff_path = store
            .write_task_handoff(
                &group.id,
                &task,
                Some(Access::Read),
                render::AnswerBy::LastMessage,
                "task",
            )
            .unwrap();
        let group_doc = store.group_doc_path(&group.id);
        let group = store.load(&group.id).unwrap();

        // Concise pointer prompt: must NOT inline the >800-char task body.
        let trigger_prompt = render::task_handoff_prompt(
            &group,
            "Agy",
            &task,
            &handoff_path,
            Some(&group_doc),
            render::AnswerBy::LastMessage,
        );
        eprintln!("live handoff trigger prompt:\n{trigger_prompt}");
        assert!(
            !trigger_prompt.contains("HANDOFF_DOC_AGY_LIVE_7319"),
            "trigger prompt should only point to the handoff doc, not inline the body"
        );
        assert!(trigger_prompt.lines().count() <= 8, "{trigger_prompt}");

        // Mark delivered just as desktop launch does.
        if let Some(pending) = rebon_group::deliver::pending(&store, &agy) {
            rebon_group::deliver::delivered(&store, &agy, &pending, Via::Terminal);
        }

        // Runtime automatically resolves `<config_home>/groups/<group-id>` into add_dirs.
        let add_dirs = effective_add_dirs_for_session_in(config_home.path(), &[], &agy.session_id);
        assert_eq!(add_dirs.len(), 1);

        let cmd = AgentCommand::new("agy")
            .with_args(["acp", "--process-per-session"])
            .with_cwd(work.path());
        let backend = AcpAgentBackend::new(AcpBackendConfig::new("Google Antigravity", cmd));
        backend
            .start_session(AgentSessionSpec {
                session_id: agy.session_id.clone(),
                cwd: cwd_str.clone(),
                mcp_servers: Vec::new(),
                additional_working_directories: add_dirs.clone(),
                resume_session_id: None,
            })
            .await
            .expect("start real agy acp session");

        let opts = backend.session_config_options(&agy.session_id);
        if let Some(mode_opt) = find_config_option(&opts, "mode", "mode") {
            let _ = backend
                .set_config_option(&agy.session_id, &mode_opt.id, "plan")
                .await;
        }
        if let Some(thought_opt) = find_config_option(&opts, "thought_level", "thought_level") {
            if thought_opt.options.iter().any(|v| v.value == "low") {
                let _ = backend
                    .set_config_option(&agy.session_id, &thought_opt.id, "low")
                    .await;
            }
        }

        let updates = Arc::new(MemorySessionUpdatePublisher::new());
        let perms = permission_publisher(Arc::new(Mutex::new(PermissionMode::Plan)));
        let req = PromptRequest {
            user_prompt: None,
            effort_is_session_default: true,
            session_id: agy.session_id.clone(),
            cwd: cwd_str.clone(),
            prompt: vec![ContentBlock::Text(TextContent {
                text: trigger_prompt,
                annotations: None,
            })],
            mcp_servers: Vec::new(),
            update_publisher: Some(updates.clone()),
            permission_publisher: Some(perms),
            cancel: PromptCancel::new(),
            thinking_budget: None,
            max_tokens: None,
            reasoning_effort_ordinal: None,
            additional_working_directories: add_dirs,
            coordinator_mode: None,
            coordinator_report_paths: Vec::new(),
            user_message_uuid: None,
            background_agent_system: None,
            background_agent_tool_filter: None,
            execution_policy: None,
            replay_requests: Vec::new(),
            skill_invocations: Vec::new(),
        };

        let _outcome = backend
            .prompt(req)
            .await
            .expect("real agy acp should complete handoff task");
        let mut reply_text = String::new();
        let mut saw_tool = false;
        for u in updates.snapshot() {
            match u.update {
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::Text(t),
                } => reply_text.push_str(&t.text),
                SessionUpdate::ToolCall { .. } | SessionUpdate::ToolCallUpdate { .. } => {
                    saw_tool = true;
                }
                _ => {}
            }
        }
        eprintln!("live agy handoff reply (saw_tool={saw_tool}): {reply_text:?}");
        assert!(
            saw_tool,
            "agy should have used a read tool to inspect the handoff doc"
        );
        assert!(
            reply_text.contains("HANDOFF_DOC_AGY_LIVE_7319"),
            "expected token from handoff doc, got: {reply_text:?}"
        );

        // Archive reply through the exact ACP turn-completion path.
        let replies = assign::answer_with_turn(&store, &agy, &reply_text).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].re.as_deref(), Some(task_id.as_str()));

        let archived_doc = std::fs::read_to_string(&handoff_path).unwrap();
        assert!(archived_doc.contains("status: done"), "{archived_doc}");
        assert!(
            archived_doc.contains("HANDOFF_DOC_AGY_LIVE_7319"),
            "{archived_doc}"
        );

        let for_asker = assign::answer_for_asker_with_store(&store, &group.id, &replies[0]);
        assert!(
            for_asker.contains("HANDOFF_DOC_AGY_LIVE_7319") && for_asker.contains("(Handoff:"),
            "{for_asker}"
        );

        let _ = backend.close_session(&agy.session_id).await;
        backend.shutdown().await;
    }
}
