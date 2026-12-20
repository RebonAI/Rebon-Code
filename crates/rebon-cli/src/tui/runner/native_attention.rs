//! Rebon 自己持有结构化权限请求，无需从屏幕猜选项或模拟按键。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rebon_core::permission::PermissionOptionKind;
use rebon_permission_relay::{
    attention::{inbox_dir, Kind, Ticket, MAX_OPTION_BYTES, MAX_TEXT_BYTES},
    detect::contains_sensitive_text,
};
use rebon_session_host::ForegroundQuestionAnswer;

use super::foreground_mailbox::{answer_ask_user_questions, answer_pending_permission};
use crate::tui::app::AppState;
use crate::tui::permission_modal::{PendingPermission, PermissionKind};
use crate::tui::wiring::TuiEngineSession;

const POLL: Duration = Duration::from_millis(150);

pub(super) struct NativeAttention {
    inbox: Option<PathBuf>,
    active: Option<(Request, Ticket)>,
    local_review: Option<(String, u64)>,
    next_poll: Option<Instant>,
}

impl Default for NativeAttention {
    fn default() -> Self {
        Self {
            inbox: crate::tui::forward_native_requests().then(inbox_dir),
            active: None,
            local_review: None,
            next_poll: None,
        }
    }
}

impl NativeAttention {
    pub(super) fn tick(
        &mut self,
        app: &mut AppState,
        session: &TuiEngineSession,
        pending: &mut Option<PendingPermission>,
    ) {
        let Some(inbox) = self.inbox.as_deref() else {
            return;
        };
        // 已托管的后台任务由 Desktop 的 job 通道处理，避免重复、跨代答复。
        let Some(live) = pending.as_ref().filter(|p| {
            session.remote_background_attachment.is_none()
                && !app.has_resume_dialog()
                && !p.outbound.response_tx.is_closed()
                && p.outbound.session_id == session.session_id
                && p.outbound.id == p.view.query_id
                && p.outbound.tool_call_id == p.view.tool_call_id
        }) else {
            self.active = None;
            self.local_review = None;
            self.next_poll = None;
            return;
        };

        let now = Instant::now();
        if self.next_poll.is_some_and(|due| now < due) {
            return;
        }
        self.next_poll = Some(now + POLL);
        let mut request = Request::from_pending(live, &session.cwd);
        if self
            .local_review
            .as_ref()
            .is_some_and(|(session_id, query_id)| {
                session_id == &request.session && *query_id == request.query
            })
        {
            request.actions.clear();
            request.text =
                "File changed since the preview. Review the current file in Rebon Code.".into();
        } else {
            self.local_review = None;
        }
        if let Some((previous, ticket)) = &mut self.active {
            // 同一轮的查询 ID、会话、工具调用、展示内容和答案映射均须匹配。
            // 本地已经在编辑备注时，可操作请求也会退回只提醒状态。
            if *previous == request {
                match ticket.poll() {
                    Ok(None) => return,
                    Ok(Some(index)) => {
                        self.active = None;
                        if file_snapshot_unchanged(live, &session.cwd) {
                            request.submit(index, app, session, pending);
                        } else {
                            // 预览后发生了其他写入，不能重发同一份过期预览。
                            self.local_review = Some((request.session, request.query));
                            self.next_poll = None;
                        }
                        return;
                    }
                    Err(error) => tracing::debug!(%error, "terminal attention expired"),
                }
            }
            self.active = None;
        }
        let labels: Vec<_> = request.actions.iter().map(|(s, _)| s.clone()).collect();
        match Ticket::publish(
            inbox,
            &request.session,
            "Rebon Code",
            request.kind,
            &request.text,
            &labels,
        ) {
            Ok(ticket) => self.active = Some((request, ticket)),
            Err(error) => {
                self.next_poll = Some(now + Duration::from_secs(5));
                tracing::debug!(%error, "could not publish terminal attention");
            }
        }
    }
}

/// 跨进程点击与显示预览之间，另一个标签可能已改动文件。仅在用户
/// 点击时核对目标与原始快照，避免每个轮询周期都重新读取磁盘。
fn file_snapshot_unchanged(pending: &PendingPermission, cwd: &str) -> bool {
    let PermissionKind::FileChange(change) = &pending.view.kind else {
        return true;
    };
    let Some(path) = pending
        .outbound
        .tool_input
        .as_ref()
        .and_then(|v| v.get("file_path"))
        .and_then(|v| v.as_str())
    else {
        return false;
    };
    let target = Path::new(cwd).join(path);
    let metadata = match std::fs::symlink_metadata(&target) {
        Err(err) => {
            return err.kind() == std::io::ErrorKind::NotFound
                && change.original.is_none()
                && pending.outbound.tool_name == "Write"
        }
        Ok(metadata) => metadata,
    };
    let Some(previous) = &change.original else {
        return false;
    };
    if !metadata.is_file() || metadata.len() != previous.len() as u64 {
        return false;
    }
    let mut current = String::new();
    std::fs::File::open(target)
        .and_then(|file| file.take(metadata.len() + 1).read_to_string(&mut current))
        .is_ok()
        && current == *previous
}

#[derive(PartialEq, Eq)]
struct Request {
    session: String,
    query: u64,
    call: String,
    kind: Kind,
    text: String,
    actions: Vec<(String, Action)>,
}

#[derive(PartialEq, Eq)]
enum Action {
    Permission(String),
    Question(usize),
}

impl Request {
    fn from_pending(pending: &PendingPermission, cwd: &str) -> Self {
        let query = &pending.outbound;
        let view = &pending.view;
        let question = matches!(view.kind, PermissionKind::AskUserQuestion { .. });
        let mut request = Self {
            session: query.session_id.clone(),
            query: query.id,
            call: query.tool_call_id.clone(),
            kind: if question {
                Kind::Question
            } else {
                Kind::Confirm
            },
            text: match &view.kind {
                PermissionKind::AskUserQuestion { .. } => "Answer the question in Rebon Code.",
                PermissionKind::FileChange(_) => "Review the file changes in Rebon Code.",
                PermissionKind::WorkflowReview(_) => "Review the workflow in Rebon Code.",
                PermissionKind::EnterPlanMode | PermissionKind::ExitPlanMode { .. } => {
                    "Review the plan request in Rebon Code."
                }
                PermissionKind::AgentDirectories(_) => "Review directory access in Rebon Code.",
                PermissionKind::Profile(_) => "Review the profile changes in Rebon Code.",
                PermissionKind::Generic => "Review the full request in Rebon Code.",
            }
            .into(),
            actions: Vec::new(),
        };
        if view.extra_text_focused || !view.extra_text.is_empty() {
            return request;
        }

        let (text, actions) = match &view.kind {
            PermissionKind::AskUserQuestion {
                questions,
                answers,
                original_input,
                ..
            } => {
                let ([question], [answer]) = (questions.as_slice(), answers.as_slice()) else {
                    return request;
                };
                if query.tool_name != "AskUserQuestion"
                    || question.multi_select
                    || question.options.iter().any(|o| o.preview.is_some())
                    || original_input.pointer("/metadata/plan_hash").is_some()
                    || original_input.pointer("/metadata/intent").is_some()
                    || !query.options.iter().any(|o| {
                        o.option_id == "allow_once" && o.kind == PermissionOptionKind::AllowOnce
                    })
                    || question.question.trim().is_empty()
                    || !(2..=4).contains(&question.options.len())
                    || answer.has_answer(question)
                    || !answer.other_text.is_empty()
                    || query.tool_input.as_ref() != Some(original_input)
                {
                    return request;
                }
                let mut text = format!("{}\n{}", view.title, question.question);
                let mut actions = Vec::new();
                for (index, option) in question.options.iter().enumerate() {
                    if !option.description.is_empty() {
                        text.push_str(&format!("\n{} — {}", option.label, option.description));
                    }
                    actions.push((option.label.clone(), Action::Question(index)));
                }
                (text, actions)
            }
            PermissionKind::Generic | PermissionKind::FileChange(_) if query.metadata.is_none() => {
                // 只展示能完整放在一张卡内的原始请求。不能用截断的命令或文件摘要授权。
                let Some(input) = query.tool_input.as_ref() else {
                    return request;
                };
                let field = match query.tool_name.as_str() {
                    "Read" => "file_path",
                    "Edit" | "Write" if matches!(view.kind, PermissionKind::FileChange(_)) => {
                        "file_path"
                    }
                    "Glob" | "Grep" => "pattern",
                    "Bash" | "PowerShell" => "command",
                    _ => return request,
                };
                if query.message.len() > MAX_TEXT_BYTES
                    || input
                        .get("dangerouslyDisableSandbox")
                        .is_some_and(|v| v.as_bool() != Some(false))
                    || input
                        .get(field)
                        .and_then(|v| v.as_str())
                        .is_none_or(|s| s.len() > MAX_TEXT_BYTES || s.trim().is_empty())
                {
                    return request;
                }
                let mut text = format!("{}\n{cwd}\n{}", view.title, query.message);
                if let PermissionKind::FileChange(change) = &view.kind {
                    let path = input[field].as_str().unwrap_or_default();
                    let file = std::path::Path::new(path);
                    let filename = file
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if filename.starts_with(".env")
                        || filename.ends_with(".pem")
                        || filename.ends_with(".key")
                        || filename.starts_with("id_rsa")
                        || filename.starts_with("id_ed25519")
                        || filename.contains("credentials")
                        || change.new_text.len() > MAX_TEXT_BYTES
                        || change
                            .old_text
                            .as_ref()
                            .is_some_and(|old| old.len() > MAX_TEXT_BYTES)
                        || contains_sensitive_text(&change.new_text)
                        || change
                            .old_text
                            .as_ref()
                            .is_some_and(|old| contains_sensitive_text(old))
                    {
                        return request;
                    }
                    // Edit 的原文、新文及 replace_all 都在 input 里。Write 还要展示
                    // 将被覆盖的全部原文。无法读取旧文件时不能把覆盖误报为新建。
                    if query.tool_name == "Write" {
                        if let Some(old) = &change.original {
                            text.push_str(&format!("\nPrevious content\n{old}"));
                        } else if !matches!(
                            std::path::Path::new(cwd).join(file).try_exists(),
                            Ok(false)
                        ) {
                            return request;
                        }
                    }
                }
                text.push_str(&format!("\n{input}"));
                // 只提供一次性选项。永久授权规则必须在原终端中检查。
                let actions = view
                    .options
                    .iter()
                    .filter(|o| {
                        matches!(
                            (o.option_id.as_str(), o.kind),
                            ("allow_once", PermissionOptionKind::AllowOnce)
                                | ("reject_once", PermissionOptionKind::RejectOnce)
                        ) && query.options.iter().any(|raw| {
                            raw.option_id == o.option_id
                                && raw.kind == o.kind
                                && raw.label == o.label
                        })
                    })
                    .map(|o| (o.label.clone(), Action::Permission(o.option_id.clone())))
                    .collect();
                (text, actions)
            }
            _ => return request,
        };
        if actions.len() < 2
            || text.len() > MAX_TEXT_BYTES
            || contains_sensitive_text(&text)
            || actions.iter().enumerate().any(|(i, (label, action))| {
                label.len() > MAX_OPTION_BYTES
                    || label.trim().is_empty()
                    || contains_sensitive_text(label)
                    || actions[..i]
                        .iter()
                        .any(|(seen, previous)| seen.trim() == label.trim() || action == previous)
            })
        {
            return request;
        }
        request.text = text;
        request.actions = actions;
        request
    }

    fn submit(
        &self,
        index: usize,
        app: &mut AppState,
        session: &TuiEngineSession,
        pending: &mut Option<PendingPermission>,
    ) {
        let Some((_, action)) = self.actions.get(index) else {
            return;
        };
        let result = match action {
            Action::Permission(id) => {
                answer_pending_permission(app, session, pending, self.query, Some(id.clone()), None)
            }
            Action::Question(index) => answer_ask_user_questions(
                app,
                session,
                pending,
                self.query,
                vec![ForegroundQuestionAnswer {
                    selected_options: vec![*index],
                    other_text: None,
                }],
            ),
        };
        if let Err(error) = result {
            tracing::debug!(%error, "discarded stale terminal choice");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::runner::permission_flow::build_pending_permission;
    use crate::tui::runner::test_support::make_test_tui_session;
    use rebon_core::permission::{
        OutboundPermissionQuery, PermissionAnswer, PermissionQueryOption,
    };
    use rebon_permission_relay::attention::{answer, pending as notices};
    use serde_json::{json, Value};
    use tokio::sync::oneshot::{self, error::TryRecvError};

    fn ask(
        session: &TuiEngineSession,
        name: &str,
        input: Value,
    ) -> (
        Option<PendingPermission>,
        oneshot::Receiver<PermissionAnswer>,
    ) {
        let (response_tx, rx) = oneshot::channel();
        let query = OutboundPermissionQuery {
            id: 27,
            tool_name: name.into(),
            tool_call_id: "tool-one".into(),
            session_id: session.session_id.clone(),
            title: "Review".into(),
            message: "Review request".into(),
            tool_input: Some(input),
            metadata: None,
            options: [
                ("allow_once", "Allow once", PermissionOptionKind::AllowOnce),
                ("allow_always", "Always", PermissionOptionKind::AllowAlways),
                ("reject_once", "Deny", PermissionOptionKind::RejectOnce),
            ]
            .into_iter()
            .map(|(id, label, kind)| PermissionQueryOption {
                option_id: id.into(),
                label: label.into(),
                kind,
            })
            .collect(),
            response_tx,
        };
        (Some(build_pending_permission(&AppState::new(), query)), rx)
    }

    fn relay(inbox: &std::path::Path) -> NativeAttention {
        NativeAttention {
            inbox: Some(inbox.to_path_buf()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn native_permission_maps_only_one_time_choices_and_requires_a_click() {
        let tmp = tempfile::tempdir().unwrap();
        let mut relay = relay(tmp.path());
        let session = make_test_tui_session();
        let mut app = AppState::new();
        let (mut pending, mut rx) = ask(&session, "Bash", json!({"command": "echo 你好"}));
        relay.tick(&mut app, &session, &mut pending);
        let notice = notices(tmp.path()).pop().unwrap();
        assert_eq!(notice.kind, Kind::Confirm);
        assert_eq!(notice.options, ["Allow once", "Deny"]);
        assert!(notice.text.contains("echo 你好"));
        assert!(answer(tmp.path(), &notice, 2).is_err());
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        assert_eq!(notices(tmp.path()), std::slice::from_ref(&notice));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        answer(tmp.path(), &notice, 1).unwrap();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        assert!(
            matches!(rx.try_recv(), Ok(PermissionAnswer::Selected { option_id, .. })
            if option_id == "reject_once")
        );
        assert!(pending.is_none() && notices(tmp.path()).is_empty());
    }

    #[tokio::test]
    async fn desktop_answer_uses_local_question_payload_and_cannot_replace_a_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let mut relay = relay(tmp.path());
        let session = make_test_tui_session();
        let mut app = AppState::new();
        let input = json!({"questions": [{
            "question": "选择目标目录？",
            "options": [{"label": "甲"}, {"label": "乙", "description":"第二项"}]
        }]});
        let (mut pending, mut rx) = ask(&session, "AskUserQuestion", input);
        relay.tick(&mut app, &session, &mut pending);
        let notice = notices(tmp.path()).pop().unwrap();
        assert_eq!(notice.options, ["甲", "乙"]);
        assert!(notice.text.contains("第二项"));
        answer(tmp.path(), &notice, 1).unwrap();
        let PermissionKind::AskUserQuestion { answers, .. } =
            &mut pending.as_mut().unwrap().view.kind
        else {
            unreachable!()
        };
        answers[0].other_text = "正在输入".into();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        let preview = notices(tmp.path()).pop().unwrap();
        assert!(preview.options.is_empty() && !preview.text.contains("正在输入"));
        let PermissionKind::AskUserQuestion { answers, .. } =
            &mut pending.as_mut().unwrap().view.kind
        else {
            unreachable!()
        };
        answers[0].other_text.clear();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        let fresh = notices(tmp.path()).pop().unwrap();
        assert_ne!(fresh.id, notice.id);
        answer(tmp.path(), &fresh, 1).unwrap();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        assert!(matches!(rx.try_recv(), Ok(PermissionAnswer::Selected {
            option_id, updated_input: Some(value), ..
        }) if option_id == "allow_once" && value["answers"]["选择目标目录？"] == "乙"));
    }

    #[tokio::test]
    async fn replaced_cancelled_and_locally_answered_requests_cannot_consume_old_clicks() {
        let tmp = tempfile::tempdir().unwrap();
        let mut relay = relay(tmp.path());
        let session = make_test_tui_session();
        let mut app = AppState::new();
        let (mut pending, mut rx) = ask(&session, "Read", json!({"file_path": "a"}));
        relay.tick(&mut app, &session, &mut pending);
        let old = notices(tmp.path()).pop().unwrap();
        answer(tmp.path(), &old, 0).unwrap();
        let replacement = pending.as_mut().unwrap();
        replacement.outbound.id += 1;
        replacement.view.query_id = replacement.outbound.id;
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        let fresh = notices(tmp.path()).pop().unwrap();
        assert_ne!(fresh.id, old.id);
        assert!(answer(tmp.path(), &old, 0).is_err());
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        answer(tmp.path(), &fresh, 0).unwrap();
        answer_pending_permission(
            &mut app,
            &session,
            &mut pending,
            28,
            Some("reject_once".into()),
            None,
        )
        .unwrap();
        relay.tick(&mut app, &session, &mut pending);
        assert!(notices(tmp.path()).is_empty());
        assert!(
            matches!(rx.try_recv(), Ok(PermissionAnswer::Selected { option_id, .. })
            if option_id == "reject_once")
        );
        let (mut pending, rx) = ask(&session, "Read", json!({"file_path": "b"}));
        relay.tick(&mut app, &session, &mut pending);
        assert_eq!(notices(tmp.path()).len(), 1);
        drop(rx);
        relay.tick(&mut app, &session, &mut pending);
        assert!(notices(tmp.path()).is_empty());
    }

    #[tokio::test]
    async fn changed_command_and_foreign_session_invalidate_a_desktop_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let mut relay = relay(tmp.path());
        let session = make_test_tui_session();
        let mut app = AppState::new();
        let (mut pending, mut rx) = ask(&session, "Bash", json!({"command":"echo one"}));
        relay.tick(&mut app, &session, &mut pending);
        let old = notices(tmp.path()).pop().unwrap();
        answer(tmp.path(), &old, 0).unwrap();
        pending.as_mut().unwrap().outbound.tool_input = Some(json!({"command":"echo two"}));
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        let new = notices(tmp.path()).pop().unwrap();
        assert_ne!(old.id, new.id);
        assert!(new.text.contains("echo two"));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        answer(tmp.path(), &new, 0).unwrap();
        pending.as_mut().unwrap().outbound.session_id = "other".into();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(notices(tmp.path()).is_empty());
    }

    #[tokio::test]
    async fn complete_file_edits_offer_one_time_choices_and_sensitive_or_truncated_edits_do_not() {
        let session = make_test_tui_session();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("中文.txt");
        std::fs::write(&path, "before").unwrap();
        let (pending, _rx) = ask(
            &session,
            "Edit",
            json!({
                "file_path": path, "old_string":"before", "new_string":"after", "replace_all":true
            }),
        );
        let edit = Request::from_pending(&pending.unwrap(), &session.cwd);
        assert_eq!(edit.actions.len(), 2);
        for token in ["中文.txt", "before", "after", "replace_all"] {
            assert!(edit.text.contains(token));
        }
        let (pending, _rx) = ask(
            &session,
            "Write",
            json!({"file_path":path,"content":"覆盖"}),
        );
        let write = Request::from_pending(&pending.unwrap(), &session.cwd);
        assert_eq!(write.actions.len(), 2);
        assert!(write.text.contains("before") && write.text.contains("覆盖"));
        for input in [
            json!({"file_path":path,"content":"PRIVATE".repeat(1024)}),
            json!({"file_path":dir.path().join(".env.local"),"content":"PRIVATE"}),
            json!({"file_path":path,"content":"password=PRIVATE"}),
        ] {
            let (pending, _rx) = ask(&session, "Write", input);
            let redacted = Request::from_pending(&pending.unwrap(), &session.cwd);
            assert!(redacted.actions.is_empty());
            assert!(!redacted.text.contains("PRIVATE"));
        }
    }

    #[tokio::test]
    async fn identical_size_file_changes_invalidate_an_approval_before_the_tool_can_run() {
        let session = make_test_tui_session();
        let dir = tempfile::tempdir().unwrap();
        let inbox = dir.path().join("inbox");
        let path = dir.path().join("plan.txt");
        std::fs::write(&path, "first").unwrap();
        let (mut pending, mut response) = ask(
            &session,
            "Write",
            json!({"file_path":path,"content":"replacement"}),
        );
        let mut app = AppState::new();
        let mut relay = relay(&inbox);
        relay.tick(&mut app, &session, &mut pending);
        let request = notices(&inbox).pop().unwrap();
        assert!(request.text.contains("first"));
        answer(&inbox, &request, 0).unwrap();
        std::fs::write(&path, "other").unwrap();
        relay.next_poll = None;
        relay.tick(&mut app, &session, &mut pending);
        relay.tick(&mut app, &session, &mut pending);
        assert!(matches!(response.try_recv(), Err(TryRecvError::Empty)));
        let after = notices(&inbox).pop().unwrap();
        assert_ne!(request.id, after.id);
        assert!(after.options.is_empty());
        assert!(after.text.contains("File changed"));
    }

    #[tokio::test]
    async fn sensitive_and_complex_prompts_never_relay_bodies_or_options() {
        let session = make_test_tui_session();
        for (tool, input) in [
            ("Bash", json!({"command":"deploy --password PRIVATE"})),
            (
                "Bash",
                json!({"command":"run PRIVATE", "dangerouslyDisableSandbox":true}),
            ),
            ("ExitPlanMode", json!({"plan":"PRIVATE"})),
            (
                "AskUserQuestion",
                json!({"questions":[{"question":"PRIVATE", "options":[{"label":"A"},{"label":"B"}]}], "metadata":{"intent":"confirm_understanding"}}),
            ),
            (
                "AskUserQuestion",
                json!({"questions":[{"question":"PRIVATE", "multiSelect":true, "options":[{"label":"A"},{"label":"B"}]}]}),
            ),
            (
                "AskUserQuestion",
                json!({"questions":[{"question":"Pick?", "options":[{"label":"A"},{"label":"B","description":"password PRIVATE"}]}]}),
            ),
        ] {
            let (pending, _rx) = ask(&session, tool, input);
            let request = Request::from_pending(&pending.unwrap(), &session.cwd);
            assert!(request.actions.is_empty());
            assert!(!request.text.contains("PRIVATE"));
        }
    }
}
