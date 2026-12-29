//! Group history compaction checkpoints, provider-targeted configuration, and
//! structured handoff prompt builders.
//!
//! Raw `log.jsonl` is never mutated or truncated: compaction folds entries
//! incrementally into `<group>/history_summary.json` + `<group>/HISTORY_SUMMARY.md`,
//! updates `GROUP.md`, and feeds fresh/compacted members through `render::briefing`.
//!
//! Host-neutral by design: this module owns storage, threshold checks, and
//! prompt construction, while the desktop app calls the user-selected provider
//! through `rebon_harness::resolve_runtime_model`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{Entry, EntryKind, Group, Member};
use crate::store::{write_json, GroupStore};

/// Global compaction configuration stored under `<groups_root>/compaction.json`.
pub const COMPACTION_CONFIG_FILE: &str = "compaction.json";
/// Machine-readable checkpoint stored under `<group>/history_summary.json`.
pub const HISTORY_SUMMARY_JSON: &str = "history_summary.json";
/// Human- and agent-readable checkpoint stored under `<group>/HISTORY_SUMMARY.md`.
pub const HISTORY_SUMMARY_MD: &str = "HISTORY_SUMMARY.md";

/// Default number of new substantive entries before auto-compaction triggers.
pub const DEFAULT_TRIGGER_ENTRIES: u32 = 24;
/// Default total character volume of new substantive entries before auto-compaction triggers.
pub const DEFAULT_TRIGGER_CHARS: u32 = 18_000;
/// Default minimum cooldown between automatic group compactions (2 minutes).
pub const DEFAULT_COOLDOWN_SECS: u64 = 120;
/// Maximum input characters fed into a single compaction prompt.
const MAX_PROMPT_DELTA_CHARS: usize = 32_000;
/// Maximum excerpt characters fed into a direct cross-agent handoff prompt.
const MAX_DIRECT_EXCERPT_CHARS: usize = 24_000;

fn default_true() -> bool {
    true
}

fn default_trigger_entries() -> u32 {
    DEFAULT_TRIGGER_ENTRIES
}

fn default_trigger_chars() -> u32 {
    DEFAULT_TRIGGER_CHARS
}

fn default_cooldown_secs() -> u64 {
    DEFAULT_COOLDOWN_SECS
}

/// Per-group override for history compaction and handover summarization.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupHistoryCompactionOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_on_handover: Option<bool>,
}

impl GroupHistoryCompactionOverride {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && clean_opt(&self.provider).is_none()
            && clean_opt(&self.model).is_none()
            && self.compact_on_handover.is_none()
    }
}

/// Global compaction configuration plus per-group overrides (`compaction.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupCompactionConfig {
    /// Whether automatic background compaction of long group histories is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// User-selected provider name (`None` = active default provider).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional model override for the chosen provider (`None` = provider default / small model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Minimum new substantive entries past `through_seq` to trigger auto-compaction.
    #[serde(default = "default_trigger_entries")]
    pub trigger_entries: u32,
    /// Minimum cumulative characters past `through_seq` to trigger auto-compaction.
    #[serde(default = "default_trigger_chars")]
    pub trigger_chars: u32,
    /// Whether member handover & cross-agent handoff summarize context via the chosen provider.
    #[serde(default = "default_true")]
    pub compact_on_handover: bool,
    /// Minimum seconds between two automatic compactions of the same group.
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    /// Optional per-group overrides keyed by `group_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_overrides: BTreeMap<String, GroupHistoryCompactionOverride>,
}

impl Default for GroupCompactionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: None,
            model: None,
            trigger_entries: DEFAULT_TRIGGER_ENTRIES,
            trigger_chars: DEFAULT_TRIGGER_CHARS,
            compact_on_handover: true,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            group_overrides: BTreeMap::new(),
        }
    }
}

/// Effective compaction settings resolved for one group (`group override > global`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveCompactionConfig {
    pub enabled: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub trigger_entries: u32,
    pub trigger_chars: u32,
    pub compact_on_handover: bool,
    pub cooldown_secs: u64,
}

impl GroupCompactionConfig {
    /// Resolves effective settings for `group_id` (`group override > global`).
    pub fn effective_for(&self, group_id: Option<&str>) -> EffectiveCompactionConfig {
        let ov = group_id.and_then(|id| self.group_overrides.get(id));
        let provider_override = ov.and_then(|o| clean_opt(&o.provider));
        let model_override = ov.and_then(|o| clean_opt(&o.model));
        let global_provider = clean_opt(&self.provider);
        let global_model = clean_opt(&self.model);

        let provider = provider_override.clone().or(global_provider);
        // If a group overrides only the provider without specifying a model,
        // avoid leaking an incompatible global model from another provider.
        let model = if provider_override.is_some() {
            model_override
        } else {
            model_override.or(global_model)
        };

        EffectiveCompactionConfig {
            enabled: ov.and_then(|o| o.enabled).unwrap_or(self.enabled),
            provider,
            model,
            trigger_entries: self.trigger_entries.max(4),
            trigger_chars: self.trigger_chars.max(2_000),
            compact_on_handover: ov
                .and_then(|o| o.compact_on_handover)
                .unwrap_or(self.compact_on_handover),
            cooldown_secs: self.cooldown_secs,
        }
    }
}

/// Persisted incremental summary checkpoint (`<group>/history_summary.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupHistorySummary {
    /// Highest `log.jsonl` sequence number folded into this summary.
    pub through_seq: u64,
    /// Cumulative substantive entries summarized across all compactions.
    pub entries_covered: usize,
    /// Number of compaction passes completed for this group.
    pub compaction_count: u32,
    /// Provider name used to generate the latest checkpoint.
    pub provider: String,
    /// Model name used to generate the latest checkpoint.
    pub model: String,
    /// Wall-clock timestamp (ms) when this checkpoint was written.
    pub updated_at_ms: u64,
    /// Structured Markdown summary body.
    pub summary_markdown: String,
}

/// Uncompacted log volume after the last checkpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PendingDeltaStats {
    pub through_seq: u64,
    pub latest_seq: u64,
    pub entries: usize,
    pub chars: usize,
}

fn clean_opt(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_substantive(entry: &Entry) -> bool {
    !matches!(entry.kind, EntryKind::Join | EntryKind::Leave) && !entry.text.trim().is_empty()
}

/// Counts substantive log entries and characters added after `summary.through_seq`.
pub fn pending_delta_stats(
    log: &[Entry],
    summary: Option<&GroupHistorySummary>,
) -> PendingDeltaStats {
    let through_seq = summary.map_or(0, |s| s.through_seq);
    let mut latest_seq = through_seq;
    let mut entries = 0usize;
    let mut chars = 0usize;
    for entry in log {
        if entry.seq > latest_seq {
            latest_seq = entry.seq;
        }
        if entry.seq <= through_seq || !is_substantive(entry) {
            continue;
        }
        entries += 1;
        chars += entry.text.chars().count();
    }
    PendingDeltaStats {
        through_seq,
        latest_seq,
        entries,
        chars,
    }
}

/// Whether the group's uncompacted delta warrants an automatic compaction pass.
pub fn needs_auto_compaction(
    log: &[Entry],
    summary: Option<&GroupHistorySummary>,
    effective: &EffectiveCompactionConfig,
    now_ms: u64,
) -> bool {
    if !effective.enabled {
        return false;
    }
    if let Some(existing) = summary {
        let cooldown_ms = effective.cooldown_secs.saturating_mul(1_000);
        if now_ms.saturating_sub(existing.updated_at_ms) < cooldown_ms {
            return false;
        }
    }
    let delta = pending_delta_stats(log, summary);
    if delta.entries == 0 || delta.latest_seq <= delta.through_seq {
        return false;
    }
    delta.entries >= effective.trigger_entries as usize
        || delta.chars >= effective.trigger_chars as usize
}

/// Builds `(system_prompt, user_prompt)` for incremental group history compaction.
pub fn build_history_compaction_prompt(
    group: &Group,
    existing: Option<&GroupHistorySummary>,
    log: &[Entry],
    memory: &[Entry],
    open_requests: &[Entry],
) -> (String, String) {
    let system = "You are a concise, factual engineering coordinator compressing an agent group's collaboration log into a durable Markdown checkpoint. Preserve exact file paths, branches, worktrees, decisions, request IDs (like r12), blockers, and unresolved tasks. Omit chatter and duplicate status lines. Output clean Markdown directly with these 5 sections:\n\n## Goals & Decisions\n## Completed Progress & Files\n## Open Requests & Blockers\n## Active Constraints\n## Recommended Next Steps".to_string();

    let through_seq = existing.map_or(0, |s| s.through_seq);
    let mut user = format!(
        "Group: {} (id: {})\nProject: {}\n",
        group.name, group.id, group.cwd
    );
    if !group.members.is_empty() {
        let roster: Vec<String> = group
            .members
            .iter()
            .map(|m| match m.role.as_deref() {
                Some(role) if !role.trim().is_empty() => format!("{} ({}, {})", m.alias, m.agent, role),
                _ => format!("{} ({})", m.alias, m.agent),
            })
            .collect();
        user.push_str(&format!("Members: {}\n", roster.join(", ")));
    }

    if let Some(prev) = existing {
        user.push_str(&format!(
            "\n### Previous Summary Checkpoint (through #{}, {} compactions)\n{}\n",
            prev.through_seq,
            prev.compaction_count,
            prev.summary_markdown.trim()
        ));
    }

    if !memory.is_empty() {
        user.push_str("\n### Active Group Memory\n");
        for fact in memory.iter().rev().take(20).rev() {
            user.push_str(&format!(
                "- #{} ({}): {}\n",
                fact.seq,
                fact.from,
                clip_chars(fact.text.trim(), 320)
            ));
        }
    }

    if !open_requests.is_empty() {
        user.push_str("\n### Currently Open Requests\n");
        for req in open_requests.iter().take(16) {
            let id = req.id.as_deref().unwrap_or("req");
            let to = req.to.as_deref().unwrap_or("all");
            user.push_str(&format!(
                "- [{id}] {} -> {}: {}\n",
                req.from,
                to,
                clip_chars(req.text.trim(), 280)
            ));
        }
    }

    user.push_str(&format!(
        "\n### New Log Entries (after #{through_seq})\n"
    ));
    let mut delta_lines: Vec<String> = Vec::new();
    let mut budget = MAX_PROMPT_DELTA_CHARS;
    for entry in log.iter().rev() {
        if entry.seq <= through_seq {
            break;
        }
        if !is_substantive(entry) {
            continue;
        }
        let id_part = entry
            .id
            .as_deref()
            .or(entry.re.as_deref())
            .map(|id| format!(" [{id}]"))
            .unwrap_or_default();
        let to_part = entry
            .to
            .as_deref()
            .map(|to| format!(" -> {to}"))
            .unwrap_or_default();
        let line = format!(
            "#{}{} ({}{}{}): {}",
            entry.seq,
            id_part,
            entry.kind.as_str(),
            format!(" {} ", entry.from),
            to_part,
            clip_chars(entry.text.trim(), 1200)
        );
        let len = line.chars().count() + 1;
        if len > budget && !delta_lines.is_empty() {
            break;
        }
        budget = budget.saturating_sub(len);
        delta_lines.push(line);
    }
    delta_lines.reverse();
    if delta_lines.is_empty() {
        user.push_str("(No new substantive entries.)\n");
    } else {
        for line in delta_lines {
            user.push_str(&line);
            user.push('\n');
        }
    }

    (system, user)
}

/// Builds `(system_prompt, user_prompt)` for summarizing context before a member handover.
pub fn build_handover_compaction_prompt(
    group: &Group,
    previous: &Member,
    existing_summary: Option<&GroupHistorySummary>,
    log: &[Entry],
    open_requests: &[Entry],
) -> (String, String) {
    let system = "You are writing a high-signal engineering handover brief for a replacement agent taking over a teammate's role. Keep it sharp, actionable, and grounded strictly in facts from the log. Include exact file paths, worktree/branches, pending request IDs, and what the successor should do first. Use concise Markdown bullet sections: `### Situation`, `### Active Responsibilities`, `### Immediate Next Actions`.".to_string();

    let mut user = format!(
        "Group: {} ({})\nOutgoing member: {} (agent: {}, role: {})\n",
        group.name,
        group.cwd,
        previous.alias,
        previous.agent,
        previous.role.as_deref().unwrap_or("unspecified"),
    );

    if let Some(summary) = existing_summary {
        user.push_str(&format!(
            "\n### Group History Summary (through #{})\n{}\n",
            summary.through_seq,
            clip_chars(summary.summary_markdown.trim(), 6_000)
        ));
    }

    if !open_requests.is_empty() {
        user.push_str("\n### Open Requests Assigned to Outgoing Member\n");
        for req in open_requests {
            let id = req.id.as_deref().unwrap_or("req");
            user.push_str(&format!(
                "- [{id}] from {}: {}\n",
                req.from,
                clip_chars(req.text.trim(), 800)
            ));
        }
    }

    user.push_str("\n### Recent Relevant Activity\n");
    let relevant: Vec<&Entry> = log
        .iter()
        .rev()
        .filter(|entry| {
            is_substantive(entry)
                && (entry.from.eq_ignore_ascii_case(&previous.alias)
                    || entry
                        .to
                        .as_deref()
                        .is_some_and(|to| to.eq_ignore_ascii_case(&previous.alias))
                    || entry.kind == EntryKind::Memory)
        })
        .take(24)
        .collect();
    for entry in relevant.into_iter().rev() {
        let to = entry.to.as_deref().unwrap_or("all");
        user.push_str(&format!(
            "- #{} [{}] {} -> {}: {}\n",
            entry.seq,
            entry.kind.as_str(),
            entry.from,
            to,
            clip_chars(entry.text.trim(), 700)
        ));
    }

    (system, user)
}

/// Builds `(system_prompt, user_prompt)` for handing off an ordinary (non-group)
/// session to another mounted agent / resident bot.
pub fn build_direct_handoff_prompt(
    source_agent: &str,
    source_title: &str,
    cwd: &str,
    branch: Option<&str>,
    user_note: Option<&str>,
    transcript_excerpt: &str,
) -> (String, String) {
    let system = "You are preparing a clean, high-signal task handoff brief from one coding agent session to another agent. Preserve concrete goals, decisions made, exact file paths, commands/errors, current workspace state, and clear next steps for the receiving agent. Output concise Markdown with sections: `## Goal`, `## Current State & Files`, `## Decisions & Constraints`, `## Requested Action`.".to_string();

    let mut user = format!(
        "Source agent: {source_agent}\nSession title: {source_title}\nProject directory: {cwd}\n"
    );
    if let Some(branch) = branch.map(str::trim).filter(|b| !b.is_empty()) {
        user.push_str(&format!("Branch: {branch}\n"));
    }
    if let Some(note) = user_note.map(str::trim).filter(|n| !n.is_empty()) {
        user.push_str(&format!("\n### User Handoff Instruction\n{note}\n"));
    }
    user.push_str("\n### Source Conversation Transcript\n");
    user.push_str(&clip_tail_chars(
        transcript_excerpt.trim(),
        MAX_DIRECT_EXCERPT_CHARS,
    ));
    user.push('\n');

    (system, user)
}

/// Renders `<group>/HISTORY_SUMMARY.md` from a persisted [`GroupHistorySummary`].
pub fn render_history_summary_markdown(group: &Group, summary: &GroupHistorySummary) -> String {
    format!(
        "---\ngroup: {}\ngroup_id: {}\nthrough_seq: {}\nentries_covered: {}\ncompaction_count: {}\nprovider: {}\nmodel: {}\nupdated_at_ms: {}\n---\n\n# {} — Group History Summary\n\n> Auto-maintained checkpoint covering `log.jsonl` through `#{}` ({} entries, {} compaction{} · `{}` / `{}`). Raw log remains intact.\n\n{}\n",
        yaml_inline(&group.name),
        yaml_inline(&group.id),
        summary.through_seq,
        summary.entries_covered,
        summary.compaction_count,
        yaml_inline(&summary.provider),
        yaml_inline(&summary.model),
        summary.updated_at_ms,
        group.name,
        summary.through_seq,
        summary.entries_covered,
        summary.compaction_count,
        if summary.compaction_count == 1 { "" } else { "s" },
        summary.provider,
        summary.model,
        summary.summary_markdown.trim(),
    )
}

fn yaml_inline(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        value.to_string()
    } else {
        serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
    }
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    let mut iter = text.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn clip_tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let skip = total - max_chars;
    let tail: String = text.chars().skip(skip).collect();
    format!("…(earlier context omitted)…\n{tail}")
}

/// Reads `<dir>/history_summary.json` if present and valid.
pub(crate) fn read_history_summary_in_dir(dir: &Path) -> Option<GroupHistorySummary> {
    let bytes = std::fs::read(dir.join(HISTORY_SUMMARY_JSON)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl GroupStore {
    /// Path to `<group>/HISTORY_SUMMARY.md`.
    pub fn history_summary_md_path(&self, id: &str) -> PathBuf {
        self.root().join(id).join(HISTORY_SUMMARY_MD)
    }

    /// Reads `<groups_root>/compaction.json`; missing file returns defaults.
    pub fn compaction_config(&self) -> Result<GroupCompactionConfig> {
        let path = self.root().join(COMPACTION_CONFIG_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("{} is not valid", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(GroupCompactionConfig::default())
            }
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Persists `<groups_root>/compaction.json` atomically.
    pub fn save_compaction_config(&self, config: &GroupCompactionConfig) -> Result<()> {
        std::fs::create_dir_all(self.root())
            .with_context(|| format!("failed to create {}", self.root().display()))?;
        let mut cleaned = config.clone();
        cleaned.provider = clean_opt(&cleaned.provider);
        cleaned.model = clean_opt(&cleaned.model);
        cleaned.group_overrides.retain(|_, ov| !ov.is_empty());
        write_json(&self.root().join(COMPACTION_CONFIG_FILE), &cleaned)
    }

    /// Updates one group's override inside `compaction.json` and returns the saved config.
    pub fn set_group_compaction_override(
        &self,
        group_id: &str,
        override_cfg: GroupHistoryCompactionOverride,
    ) -> Result<GroupCompactionConfig> {
        let mut cfg = self.compaction_config()?;
        let normalized = GroupHistoryCompactionOverride {
            enabled: override_cfg.enabled,
            provider: clean_opt(&override_cfg.provider),
            model: clean_opt(&override_cfg.model),
            compact_on_handover: override_cfg.compact_on_handover,
        };
        if normalized.is_empty() {
            cfg.group_overrides.remove(group_id);
        } else {
            cfg.group_overrides.insert(group_id.to_string(), normalized);
        }
        self.save_compaction_config(&cfg)?;
        Ok(cfg)
    }

    /// Reads a group's persisted history compaction checkpoint if one exists.
    pub fn history_summary(&self, id: &str) -> Result<Option<GroupHistorySummary>> {
        let dir = self.group_dir(id)?;
        let path = dir.join(HISTORY_SUMMARY_JSON);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("failed to parse {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Atomically persists `<group>/history_summary.json` and `HISTORY_SUMMARY.md`,
    /// then refreshes `GROUP.md` under the group's exclusive lock.
    pub fn save_history_summary(
        &self,
        id: &str,
        summary: GroupHistorySummary,
    ) -> Result<PathBuf> {
        self.save_history_summary_locked(id, summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Delivery, GroupCollabProfile, Member, Warmth};

    fn sample_group() -> Group {
        Group {
            id: "g-1".into(),
            name: "Checkout Squad".into(),
            cwd: "/work/app".into(),
            created_at_ms: 1_000,
            members: vec![Member {
                agent: "claude-code".into(),
                session_id: "c1".into(),
                alias: "Coder".into(),
                role: Some("implementer".into()),
                delivery: Delivery::Auto,
                joined_at_ms: 1_000,
            }],
            warmth: Warmth::default(),
            collab: GroupCollabProfile::default(),
        }
    }

    fn entry(seq: u64, kind: EntryKind, from: &str, to: Option<&str>, text: &str) -> Entry {
        Entry {
            seq,
            at_ms: seq * 1_000,
            from: from.into(),
            kind,
            to: to.map(str::to_string),
            id: (kind == EntryKind::Request).then(|| format!("r{seq}")),
            re: None,
            supersedes: None,
            text: text.into(),
        }
    }

    #[test]
    fn config_round_trips_and_resolves_group_overrides_without_leaking_model() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        assert_eq!(store.compaction_config().unwrap(), GroupCompactionConfig::default());

        let mut cfg = GroupCompactionConfig::default();
        cfg.provider = Some("deepseek".into());
        cfg.model = Some("deepseek-chat".into());
        store.save_compaction_config(&cfg).unwrap();

        // Group override picks another provider without explicit model -> must not leak deepseek-chat.
        let updated = store
            .set_group_compaction_override(
                "g-1",
                GroupHistoryCompactionOverride {
                    enabled: Some(true),
                    provider: Some("anthropic".into()),
                    model: None,
                    compact_on_handover: Some(false),
                },
            )
            .unwrap();
        let eff_g1 = updated.effective_for(Some("g-1"));
        assert_eq!(eff_g1.provider.as_deref(), Some("anthropic"));
        assert_eq!(eff_g1.model, None);
        assert!(!eff_g1.compact_on_handover);

        let eff_other = updated.effective_for(Some("g-2"));
        assert_eq!(eff_other.provider.as_deref(), Some("deepseek"));
        assert_eq!(eff_other.model.as_deref(), Some("deepseek-chat"));
        assert!(eff_other.compact_on_handover);
    }

    #[test]
    fn needs_auto_compaction_checks_entries_chars_and_cooldown() {
        let mut cfg = GroupCompactionConfig::default();
        cfg.trigger_entries = 4;
        cfg.trigger_chars = 2_000;
        cfg.cooldown_secs = 60;
        let eff = cfg.effective_for(None);

        let log = vec![
            entry(1, EntryKind::Join, "Coder", None, "joined"),
            entry(2, EntryKind::Request, "user", Some("Coder"), "fix bug"),
            entry(3, EntryKind::Reply, "Coder", Some("user"), "fixed"),
            entry(4, EntryKind::Note, "Coder", Some("all"), "tests pass"),
        ];
        assert!(!needs_auto_compaction(&log, None, &eff, 100_000));

        let mut log2 = log.clone();
        log2.push(entry(5, EntryKind::Note, "Coder", Some("all"), "ready"));
        assert!(needs_auto_compaction(&log2, None, &eff, 100_000));

        let existing = GroupHistorySummary {
            through_seq: 3,
            entries_covered: 2,
            compaction_count: 1,
            provider: "deepseek".into(),
            model: "deepseek-chat".into(),
            updated_at_ms: 90_000,
            summary_markdown: "old".into(),
        };
        // Within 60s cooldown -> false even if enough chars.
        let mut big = log2.clone();
        big.push(entry(6, EntryKind::Note, "Coder", Some("all"), &"x".repeat(2500)));
        assert!(!needs_auto_compaction(&big, Some(&existing), &eff, 120_000));
        // Past cooldown -> true on char threshold.
        assert!(needs_auto_compaction(&big, Some(&existing), &eff, 160_000));
    }

    #[test]
    fn save_history_summary_writes_json_markdown_and_updates_group_doc() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let group = store.create("Alpha", "/work/app").unwrap();

        let summary = GroupHistorySummary {
            through_seq: 12,
            entries_covered: 10,
            compaction_count: 1,
            provider: "deepseek".into(),
            model: "deepseek-chat".into(),
            updated_at_ms: 42_000,
            summary_markdown: "## Goals & Decisions\n- Ship stable compaction.".into(),
        };
        let md_path = store.save_history_summary(&group.id, summary.clone()).unwrap();
        assert!(md_path.is_file());
        assert_eq!(store.history_summary(&group.id).unwrap(), Some(summary));

        let md = std::fs::read_to_string(&md_path).unwrap();
        assert!(md.contains("through_seq: 12"));
        assert!(md.contains("Ship stable compaction."));

        let group_doc = std::fs::read_to_string(store.group_doc_path(&group.id)).unwrap();
        assert!(group_doc.contains(HISTORY_SUMMARY_MD));
        assert!(group_doc.contains("#12"));
    }

    #[test]
    fn prompt_builders_include_previous_checkpoint_and_user_instruction() {
        let group = sample_group();
        let prev = GroupHistorySummary {
            through_seq: 2,
            entries_covered: 2,
            compaction_count: 1,
            provider: "openai".into(),
            model: "gpt-4.1-mini".into(),
            updated_at_ms: 5_000,
            summary_markdown: "## Goals & Decisions\n- Old decision".into(),
        };
        let log = vec![
            entry(1, EntryKind::Request, "user", Some("Coder"), "old"),
            entry(3, EntryKind::Note, "Coder", Some("all"), "new finding in src/lib.rs"),
        ];
        let (sys, user) = build_history_compaction_prompt(&group, Some(&prev), &log, &[], &[]);
        assert!(sys.contains("## Goals & Decisions"));
        assert!(user.contains("Old decision"));
        assert!(user.contains("new finding in src/lib.rs"));
        assert!(!user.contains("#1 "));

        let (_, direct_user) = build_direct_handoff_prompt(
            "claude-code",
            "Refactor auth",
            "/work/app",
            Some("feat/auth"),
            Some("Please finish unit tests"),
            "User: refactor auth\nAssistant: updated auth.rs",
        );
        assert!(direct_user.contains("Please finish unit tests"));
        assert!(direct_user.contains("feat/auth"));
        assert!(direct_user.contains("updated auth.rs"));
    }
}
