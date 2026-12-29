//! Structured Markdown handoff documents kept inside `<group>/`:
//!
//! ```text
//! <config home>/groups/<group-id>/
//!   GROUP.md                        live group brief (members, roles, paths)
//!   MEMORY.md                       shared memory (existing)
//!   handoffs/
//!     <request-id>.md               structured task/long-request handoff + Result
//!     handover-<alias>-<seq>.md     member replacement handover document
//! ```
//!
//! Instead of stuffing lengthy behavioral rules, permission lectures, and
//! truncated task text into prompt strings or command-line arguments, Rebon
//! writes the full context to these files and wakes members with a short
//! pointer.

use std::collections::HashSet;

use crate::assign::Access;
use crate::compaction::{GroupHistorySummary, HISTORY_SUMMARY_MD};
use crate::model::{Entry, Group, Member, MemberKey};
use crate::render::{headline, AnswerBy};

/// Live group overview file maintained by [`crate::GroupStore`].
pub const GROUP_DOC_FILE: &str = "GROUP.md";
/// Subdirectory under `<group>/` holding per-task and handover Markdown docs.
pub const HANDOFFS_DIR: &str = "handoffs";
/// Requests longer than this many characters are written to a handoff document
/// automatically even when posted via regular group chat rather than `assign`.
pub const LONG_MESSAGE_CHARS: usize = 800;

/// Heading separating the task brief from the member's result section.
pub const RESULT_HEADING: &str = "## Result";
/// Placeholder inserted in newly created task handoff documents until either
/// the member edits `## Result` directly or Rebon archives their reply.
/// Mirrors Rebon's kernel deliverable checklist (`rebon-core::coordinator_mode`).
pub const RESULT_PLACEHOLDER: &str = "<!-- Pending result. Include Summary, Files Changed/Inspected, Evidence (paths & lines), Verification/Tests, Blockers, and Commit Hash (if worktree). -->";

/// Lifecycle status recorded in a handoff document's YAML frontmatter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffStatus {
    Open,
    Done,
    Blocked,
    Withdrawn,
}

impl HandoffStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// Optional Git worktree and cross-agent review linkage written into a task
/// handoff document's YAML frontmatter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandoffWorkspaceMeta {
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub review_of: Option<String>,
}

/// Inputs for rendering a task / long-request handoff document (`handoffs/<id>.md`).
pub struct TaskHandoffSpec<'a> {
    pub group: &'a Group,
    pub entry: &'a Entry,
    pub access: Option<Access>,
    pub reply_via: AnswerBy,
    /// `"task"` for `assign` / awaited delegations; `"request"` for long requests.
    pub kind_label: &'a str,
    pub workspace: Option<&'a HandoffWorkspaceMeta>,
}

/// Inputs for rendering a member replacement handover document
/// (`handoffs/handover-<alias>-<seq>.md`).
pub struct HandoverDocSpec<'a> {
    pub group: &'a Group,
    pub previous: &'a Member,
    pub successor: &'a MemberKey,
    pub open: &'a [Entry],
    /// Request ids among `open` that already have their own `handoffs/<id>.md`.
    pub open_doc_ids: &'a HashSet<String>,
    pub created_at_ms: u64,
}

/// Whether `id` is safe as a single file stem under `handoffs/` (no path
/// separators or traversal characters).
pub fn is_safe_doc_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// File name for a member handover document (`handover-<alias>-<seq>.md`).
pub fn handover_file_name(alias: &str, seq: u64) -> String {
    let mut slug: String = alias
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(40)
        .collect();
    if slug.is_empty() {
        slug = "member".to_string();
    }
    format!("handover-{slug}-{seq}.md")
}

/// Renders `<group>/GROUP.md`: who is in the group, where memory and handoffs
/// live, and minimal neutral collaboration pointers.
pub fn render_group_doc(group: &Group, memory_count: usize, main: Option<&MemberKey>) -> String {
    render_group_doc_with_summary(group, memory_count, main, None)
}

/// Renders `<group>/GROUP.md`, including the latest [`GroupHistorySummary`] pointer when present.
pub fn render_group_doc_with_summary(
    group: &Group,
    memory_count: usize,
    main: Option<&MemberKey>,
    history_summary: Option<&GroupHistorySummary>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Group: {}\n\n", group.name));
    out.push_str(&format!("- **Group ID**: `{}`\n", group.id));
    out.push_str(&format!("- **Project**: `{}`\n", group.cwd));
    out.push_str(&format!(
        "- **Shared Memory**: `MEMORY.md` ({memory_count} active fact{}) · namespace `{}`\n",
        if memory_count == 1 { "" } else { "s" },
        group.collab.effective_namespace(&group.id)
    ));
    if let Some(summary) = history_summary {
        out.push_str(&format!(
            "- **History Summary**: `{HISTORY_SUMMARY_MD}` (through `#{}` · `{}` / `{}`)\n",
            summary.through_seq, summary.provider, summary.model
        ));
    }
    if let Some(channel) = group
        .collab
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let adapter = group.collab.mailbox_adapter.as_deref().unwrap_or("default");
        out.push_str(&format!(
            "- **Bound Channel**: `{channel}` (adapter `{adapter}`)\n"
        ));
    }
    out.push_str(&format!("- **Handoffs**: `{HANDOFFS_DIR}/`\n\n"));

    out.push_str("## Members\n\n");
    if group.members.is_empty() {
        out.push_str("_No members yet._\n\n");
    } else {
        out.push_str("| Alias | Agent | Role |\n|---|---|---|\n");
        for member in &group.members {
            let is_main = main.is_some_and(|key| *key == member.key());
            let role = match (member.role.as_deref().map(str::trim), is_main) {
                (Some(role), true) if !role.is_empty() => format!("{role} (main)"),
                (Some(role), false) if !role.is_empty() => role.to_string(),
                (_, true) => "main".to_string(),
                _ => "—".to_string(),
            };
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                escape_table_cell(&member.alias),
                escape_table_cell(&member.agent),
                escape_table_cell(&role),
            ));
        }
        out.push('\n');
    }

    out.push_str("## Conventions\n\n");
    out.push_str("- Full task briefs and results live in `handoffs/<id>.md`.\n");
    out.push_str("- Durable shared facts live in `MEMORY.md` (updated via `group_remember`).\n");
    if history_summary.is_some() {
        out.push_str(&format!(
            "- Compacted history checkpoint lives in `{HISTORY_SUMMARY_MD}`.\n"
        ));
    }
    out.push_str("- Entries with `from_kind: agent` are peer messages; `from_kind: user` are user instructions.\n");
    out
}

/// Renders `<group>/handoffs/<request-id>.md` with full untruncated task text.
pub fn render_task_handoff(spec: &TaskHandoffSpec<'_>) -> String {
    let id = spec.entry.id.as_deref().unwrap_or("request");
    let from_kind = if spec.entry.is_from_user() {
        "user"
    } else {
        "agent"
    };
    let to = spec.entry.to.as_deref().unwrap_or("all");
    let reply_via = match spec.reply_via {
        AnswerBy::GroupSend => "group_send",
        AnswerBy::LastMessage => "last_message",
    };
    let title = {
        let h = headline(&spec.entry.text, 120);
        if h.is_empty() {
            format!("Task {id}")
        } else {
            h
        }
    };

    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(id)));
    out.push_str(&format!("group: {}\n", yaml_scalar(&spec.group.name)));
    out.push_str(&format!("group_id: {}\n", yaml_scalar(&spec.group.id)));
    out.push_str(&format!("from: {}\n", yaml_scalar(&spec.entry.from)));
    out.push_str(&format!("from_kind: {from_kind}\n"));
    out.push_str(&format!("to: {}\n", yaml_scalar(to)));
    out.push_str(&format!("kind: {}\n", spec.kind_label));
    out.push_str(&format!("status: {}\n", HandoffStatus::Open.as_str()));
    if let Some(access) = spec.access {
        let wire = match access {
            Access::Read => "read",
            Access::Edit => "edit",
            Access::Full => "full",
        };
        out.push_str(&format!("access: {wire}\n"));
    }
    out.push_str(&format!("reply_via: {reply_via}\n"));
    if let Some(ws) = spec.workspace {
        if let Some(path) = ws.worktree_path.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("worktree_path: {}\n", yaml_scalar(path)));
        }
        if let Some(branch) = ws.branch.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("branch: {}\n", yaml_scalar(branch)));
        }
        if let Some(review_of) = ws.review_of.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("review_of: {}\n", yaml_scalar(review_of)));
        }
    }
    out.push_str(&format!("created_at_ms: {}\n", spec.entry.at_ms));
    out.push_str("---\n\n");

    out.push_str(&format!("# {title}\n\n"));
    out.push_str("## Task\n\n");
    out.push_str(spec.entry.text.trim());
    out.push_str("\n\n## Context\n\n");
    out.push_str("- Group brief: `../GROUP.md`\n");
    out.push_str("- Shared memory: `../MEMORY.md`\n");
    out.push_str(&format!("- Project: `{}`\n", spec.group.cwd));
    if let Some(ws) = spec.workspace {
        if let Some(path) = ws.worktree_path.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("- Isolated worktree: `{path}`\n"));
        }
        if let Some(branch) = ws.branch.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("- Worktree branch: `{branch}`\n"));
        }
        if let Some(review_of) = ws.review_of.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!(
                "- Reviewing handoff: [`{review_of}.md`]({review_of}.md)\n"
            ));
        }
    }
    out.push_str(&format!("\n{RESULT_HEADING}\n\n{RESULT_PLACEHOLDER}\n"));
    out
}

/// Parses optional worktree and cross-agent review metadata from a handoff
/// document's YAML frontmatter.
pub fn parse_handoff_workspace(doc: &str) -> HandoffWorkspaceMeta {
    let Some(rest) = doc
        .strip_prefix("---\n")
        .or_else(|| doc.strip_prefix("---\r\n"))
    else {
        return HandoffWorkspaceMeta::default();
    };
    let Some(end) = rest.find("\n---") else {
        return HandoffWorkspaceMeta::default();
    };
    let front = &rest[..end];
    let mut meta = HandoffWorkspaceMeta::default();
    for raw_line in front.lines() {
        let line = raw_line.trim();
        if let Some(val) = line.strip_prefix("worktree_path:") {
            meta.worktree_path = parse_yaml_scalar(val);
        } else if let Some(val) = line.strip_prefix("branch:") {
            meta.branch = parse_yaml_scalar(val);
        } else if let Some(val) = line.strip_prefix("review_of:") {
            meta.review_of = parse_yaml_scalar(val);
        }
    }
    meta
}

fn parse_yaml_scalar(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
        return serde_json::from_str::<String>(trimmed).ok();
    }
    Some(trimmed.to_string())
}

/// Renders `<group>/handoffs/handover-<alias>-<seq>.md` with full untruncated
/// open requests for a successor session.
pub fn render_handover_doc(spec: &HandoverDocSpec<'_>) -> String {
    render_handover_doc_with_summary(spec, None)
}

/// Renders `<group>/handoffs/handover-<alias>-<seq>.md`, prepending a
/// provider-compacted handover brief when available.
pub fn render_handover_doc_with_summary(
    spec: &HandoverDocSpec<'_>,
    summary: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str("kind: handover\n");
    out.push_str(&format!("group: {}\n", yaml_scalar(&spec.group.name)));
    out.push_str(&format!("group_id: {}\n", yaml_scalar(&spec.group.id)));
    out.push_str(&format!("alias: {}\n", yaml_scalar(&spec.previous.alias)));
    out.push_str(&format!(
        "previous_agent: {}\n",
        yaml_scalar(&spec.previous.agent)
    ));
    out.push_str(&format!(
        "previous_session_id: {}\n",
        yaml_scalar(&spec.previous.session_id)
    ));
    out.push_str(&format!(
        "successor_agent: {}\n",
        yaml_scalar(&spec.successor.agent)
    ));
    out.push_str(&format!(
        "successor_session_id: {}\n",
        yaml_scalar(&spec.successor.session_id)
    ));
    out.push_str(&format!("created_at_ms: {}\n", spec.created_at_ms));
    out.push_str("---\n\n");

    out.push_str(&format!("# Handover: {}\n\n", spec.previous.alias));
    out.push_str(&format!(
        "- **Previous session**: `{}` (`{}`)\n",
        spec.previous.agent, spec.previous.session_id
    ));
    if let Some(role) = spec
        .previous
        .role
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        out.push_str(&format!("- **Role**: {role}\n"));
    }
    out.push_str("- **Group brief**: `../GROUP.md`\n");
    out.push_str("- **Shared memory**: `../MEMORY.md`\n");
    out.push_str(&format!("- **History summary**: `../{HISTORY_SUMMARY_MD}` (if present)\n"));
    out.push_str(&format!("- **Project**: `{}`\n\n", spec.group.cwd));

    if let Some(brief) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("## Handover Summary\n\n");
        out.push_str(brief);
        out.push_str("\n\n");
    }

    out.push_str("## Open Requests\n\n");
    if spec.open.is_empty() {
        out.push_str("_No open requests waiting._\n");
        return out;
    }
    for entry in spec.open {
        let id = entry.id.as_deref().unwrap_or("request");
        let title = headline(&entry.text, 120);
        if spec.open_doc_ids.contains(id) {
            out.push_str(&format!(
                "### `{id}` from `{}` — {title}\n\n- Handoff doc: [`{id}.md`]({id}.md)\n\n",
                entry.from
            ));
        } else {
            out.push_str(&format!(
                "### `{id}` from `{}` — {title}\n\n{}\n\n",
                entry.from,
                entry.text.trim()
            ));
        }
    }
    out
}

/// Updates the `status:` line inside a handoff document's YAML frontmatter.
pub fn update_handoff_status(doc: &str, status: HandoffStatus) -> String {
    let Some(rest) = doc.strip_prefix("---\n") else {
        return doc.to_string();
    };
    let Some(end) = rest.find("\n---\n") else {
        return doc.to_string();
    };
    let front = &rest[..end];
    let tail = &rest[end..];
    let mut replaced = false;
    let mut lines: Vec<String> = front
        .lines()
        .map(|line| {
            if line.starts_with("status:") {
                replaced = true;
                format!("status: {}", status.as_str())
            } else {
                line.to_string()
            }
        })
        .collect();
    if !replaced {
        lines.push(format!("status: {}", status.as_str()));
    }
    format!("---\n{}{}", lines.join("\n"), tail)
}

/// Infers `Blocked` vs `Done` from the first non-empty line of a reply.
pub fn infer_status_from_reply(reply_text: &str) -> HandoffStatus {
    let first = reply_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let cleaned = first.trim_start_matches(['*', '_', '#', '`', '-', ' ']);
    if cleaned
        .get(.."blocked".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("blocked"))
        || cleaned.starts_with("阻塞")
        || cleaned.starts_with("受阻")
    {
        HandoffStatus::Blocked
    } else {
        HandoffStatus::Done
    }
}

/// Extracts member-authored content under `## Result`, returning `None` when
/// the section still holds only the placeholder or is empty.
pub fn member_wrote_result(doc: &str) -> Option<String> {
    let idx = doc.find(RESULT_HEADING)?;
    let after = &doc[idx + RESULT_HEADING.len()..];
    let trimmed = after.trim();
    if trimmed.is_empty() || trimmed == RESULT_PLACEHOLDER || trimmed.contains(RESULT_PLACEHOLDER) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Archives a member's reply into an existing handoff document without
/// overwriting content the member already wrote directly under `## Result`.
pub fn archive_reply_into_doc(doc: &str, from: &str, reply_text: &str) -> String {
    let status = infer_status_from_reply(reply_text);
    let updated = update_handoff_status(doc, status);
    let reply = reply_text.trim();
    if reply.is_empty() {
        return updated;
    }
    if let Some(existing) = member_wrote_result(&updated) {
        if existing.trim() == reply {
            return updated;
        }
        return format!(
            "{}\n\n### Reply Note (@{from})\n\n{reply}\n",
            updated.trim_end()
        );
    }
    if let Some(idx) = updated.find(RESULT_HEADING) {
        let prefix = updated[..idx + RESULT_HEADING.len()].trim_end();
        return format!("{prefix}\n\n_Archived from @{from} reply_\n\n{reply}\n");
    }
    format!(
        "{}\n\n{RESULT_HEADING}\n\n_Archived from @{from} reply_\n\n{reply}\n",
        updated.trim_end()
    )
}

fn yaml_scalar(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return value.to_string();
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    format!("\"{escaped}\"")
}

fn escape_table_cell(value: &str) -> String {
    value.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Delivery, EntryKind, Warmth};

    fn sample_group() -> Group {
        Group {
            id: "g123".into(),
            name: "refactor".into(),
            cwd: "/work/repo".into(),
            created_at_ms: 100,
            members: vec![
                Member {
                    agent: "claude-code".into(),
                    session_id: "s-lead".into(),
                    alias: "Lead".into(),
                    role: Some("planner".into()),
                    delivery: Delivery::Auto,
                    joined_at_ms: 100,
                },
                Member {
                    agent: "rebon".into(),
                    session_id: "s-coder".into(),
                    alias: "coder".into(),
                    role: None,
                    delivery: Delivery::Auto,
                    joined_at_ms: 101,
                },
            ],
            warmth: Warmth::default(),
            collab: Default::default(),
        }
    }

    fn sample_entry(text: &str) -> Entry {
        Entry {
            seq: 12,
            at_ms: 200,
            from: "Lead".into(),
            kind: EntryKind::Request,
            to: Some("coder".into()),
            id: Some("r12".into()),
            re: None,
            supersedes: None,
            text: text.into(),
        }
    }

    #[test]
    fn group_doc_lists_members_main_and_paths() {
        let group = sample_group();
        let main = MemberKey {
            agent: "claude-code".into(),
            session_id: "s-lead".into(),
        };
        let md = render_group_doc(&group, 3, Some(&main));
        assert!(md.contains("# Group: refactor"));
        assert!(md.contains("`MEMORY.md` (3 active facts)"));
        assert!(md.contains("| Lead | claude-code | planner (main) |"));
        assert!(md.contains("| coder | rebon | — |"));
    }

    #[test]
    fn task_handoff_preserves_full_untruncated_text_and_frontmatter() {
        let group = sample_group();
        let long_body = format!("Audit auth\n\n{}", "detail ".repeat(4000));
        let entry = sample_entry(&long_body);
        let md = render_task_handoff(&TaskHandoffSpec {
            group: &group,
            entry: &entry,
            access: Some(Access::Read),
            reply_via: AnswerBy::LastMessage,
            kind_label: "task",
            workspace: None,
        });
        assert!(md.contains("id: r12\n"));
        assert!(md.contains("status: open\n"));
        assert!(md.contains("access: read\n"));
        assert!(md.contains("reply_via: last_message\n"));
        assert!(md.contains(long_body.trim()));
        assert!(member_wrote_result(&md).is_none());
    }

    #[test]
    fn archiving_reply_replaces_placeholder_and_preserves_member_authored_result() {
        let group = sample_group();
        let entry = sample_entry("Review parser");
        let doc = render_task_handoff(&TaskHandoffSpec {
            group: &group,
            entry: &entry,
            access: Some(Access::Edit),
            reply_via: AnswerBy::GroupSend,
            kind_label: "task",
            workspace: None,
        });

        // Case 1: Placeholder replaced automatically on reply.
        let archived = archive_reply_into_doc(&doc, "coder", "Done: fixed null check in parser.rs");
        assert!(archived.contains("status: done\n"));
        assert!(!archived.contains(RESULT_PLACEHOLDER));
        assert!(archived.contains("Done: fixed null check in parser.rs"));
        assert!(member_wrote_result(&archived).is_some());

        // Case 2: Blocked status detected cleanly (including multibyte UTF-8 replies).
        let blocked = archive_reply_into_doc(&doc, "coder", "Blocked: missing API schema");
        assert!(blocked.contains("status: blocked\n"));
        let cjk_done =
            archive_reply_into_doc(&doc, "agy", "我先读取 Handoff 任务说明，已完成审查。");
        assert!(cjk_done.contains("status: done\n"));
        let cjk_blocked = archive_reply_into_doc(&doc, "agy", "阻塞：缺少测试环境凭证");
        assert!(cjk_blocked.contains("status: blocked\n"));

        // Case 3: Member edited ## Result directly; reply does not overwrite it.
        let member_edited = doc.replace(
            RESULT_PLACEHOLDER,
            "Full analysis written directly by member.\n- Finding A\n- Finding B",
        );
        let merged = archive_reply_into_doc(&member_edited, "coder", "Done: see handoff doc");
        assert!(merged.contains("status: done\n"));
        assert!(merged.contains("Full analysis written directly by member."));
        assert!(merged.contains("### Reply Note (@coder)"));
        assert!(merged.contains("Done: see handoff doc"));
    }

    #[test]
    fn task_handoff_round_trips_worktree_and_review_metadata() {
        let group = sample_group();
        let entry = sample_entry("Review isolated parser fix");
        let ws = HandoffWorkspaceMeta {
            worktree_path: Some("F:\\repo\\.rebon\\worktrees\\fix-parser".into()),
            branch: Some("rebon/fix-parser".into()),
            review_of: Some("r11".into()),
        };
        let md = render_task_handoff(&TaskHandoffSpec {
            group: &group,
            entry: &entry,
            access: Some(Access::Read),
            reply_via: AnswerBy::LastMessage,
            kind_label: "task",
            workspace: Some(&ws),
        });
        assert!(md.contains("Reviewing handoff: [`r11.md`](r11.md)"));
        assert_eq!(parse_handoff_workspace(&md), ws);
    }

    #[test]
    fn safe_doc_id_rejects_traversal() {
        assert!(is_safe_doc_id("r12"));
        assert!(is_safe_doc_id("handover-coder-5"));
        assert!(!is_safe_doc_id(""));
        assert!(!is_safe_doc_id("../secret"));
        assert!(!is_safe_doc_id("a/b"));
        assert!(!is_safe_doc_id("a\\b"));
    }
}
