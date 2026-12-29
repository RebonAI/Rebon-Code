//! Orchestrator-to-Bot dispatch bridge.
//!
//! Enables a lead agent (Rebon's top-level Router or any group's main agent)
//! to:
//! 1. Inspect currently mounted & resident Bots (`orchestrate_list_bots`),
//! 2. Propose a concrete multi-bot collaboration plan to the user via
//!    `AskUserQuestion`, and
//! 3. Once the user approves, submit a structured [`BotDispatchPlan`] that the
//!    Rebon desktop app consumes on sub-second ticks to create/reuse an
//!    isolated group (with its own group memory space), lazily start or
//!    silently compact the chosen mounted Bots, join them into the group, and
//!    inject each Bot's assigned task handoff.
//!
//! Pure-Rust and file-backed under `<groups_root>/`:
//! - `bot_status.json` — live snapshot of mounted/resident Bots written by the
//!   desktop app.
//! - `bot_dispatches/<id>.json` — queued and recent approved dispatch plans.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::assign::{Access, SpawnIsolation};
use crate::identity::AgentKind;
use crate::memory_vault::normalize_project_key;
use crate::store::{now_ms, write_json, GroupStore};

const BOT_STATUS_FILE: &str = "bot_status.json";
const BOT_DISPATCHES_DIR: &str = "bot_dispatches";
const BOT_DISPATCHES_LOCK: &str = "bot_dispatches.lock";

static NEXT_DISPATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Live status of one mounted Agent / resident Bot visible to the orchestrator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableBotInfo {
    /// Canonical agent kind id (`claude-code`, `codex`, `rebon`, `gemini-cli`, ...).
    pub agent: String,
    /// Friendly short display name (`Claude`, `Codex`, `Rebon`, ...).
    pub label: String,
    /// Whether the user pinned this agent as a resident Bot under Router.
    #[serde(default)]
    pub resident: bool,
    /// Whether the agent is allowed to join agent groups (`agents.json`).
    #[serde(default = "default_true")]
    pub allowed: bool,
    /// Live runtime status: `"standby"`, `"ready"`, `"working"`, `"needs-input"`, or `"unavailable"`.
    pub status: String,
    /// Active session or terminal tab id when already live in this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_id: Option<String>,
    /// Latest known context usage percent (0-100) when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_percent: Option<u8>,
    /// Whether this agent supports isolated git worktree execution.
    #[serde(default)]
    pub supports_worktree: bool,
    /// Compact command configured for idle / pre-send compaction.
    #[serde(default)]
    pub compact_command: String,
    /// Brief capability hint so the orchestrator picks suitable bots.
    #[serde(default)]
    pub strengths: String,
}

/// Snapshot persisted by the desktop app so headless MCP / Router sessions see
/// live resident Bot states per project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotStatusSnapshot {
    #[serde(default)]
    pub updated_at_ms: u64,
    /// Keyed by normalized project directory path.
    #[serde(default)]
    pub by_project: BTreeMap<String, Vec<AvailableBotInfo>>,
    /// Global list of available agent CLIs detected on PATH.
    #[serde(default)]
    pub detected_agents: Vec<String>,
}

/// One Bot assignment inside an approved orchestration dispatch plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDispatchSlot {
    /// Target agent kind (`claude-code`, `codex`, `rebon`, `gemini-cli`, ...).
    pub agent: String,
    /// Alias inside the target group (auto-derived if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// Concise role description (e.g. "Backend implementer", "Independent reviewer").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Self-contained task brief injected into the Bot.
    pub task: String,
    /// Short human-readable title shown on the group work board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default = "default_access")]
    pub access: Access,
    #[serde(default)]
    pub isolation: SpawnIsolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Prefer reusing the user's resident Bot slot (with silent pre-send compact)
    /// when `true` (default).
    #[serde(default = "default_true")]
    pub use_resident_bot: bool,
}

/// Execution state of a queued orchestration dispatch plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BotDispatchState {
    #[default]
    Pending,
    Claimed,
    Dispatched,
    Failed,
}

/// Complete approved orchestration plan queued for the desktop app to execute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotDispatchRecord {
    pub id: String,
    pub project_cwd: String,
    /// Existing group id to reuse, or `None` to auto-create one named `group_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// Human-readable group name when creating a new task group.
    pub group_name: String,
    /// Overall task goal for the group.
    pub goal: String,
    /// Whether the user explicitly confirmed this plan via `AskUserQuestion`.
    #[serde(default = "default_true")]
    pub user_confirmed: bool,
    /// Caller session (Router or group lead) that initiated the dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_session: Option<String>,
    /// Ordered Bot assignments to materialize and wake.
    pub slots: Vec<BotDispatchSlot>,
    #[serde(default)]
    pub state: BotDispatchState,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    /// Resolved group id after the desktop app materialized the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_group_id: Option<String>,
    /// Dispatched slot results / warnings reported back by the desktop app.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_access() -> Access {
    Access::Edit
}

/// Friendly short display label for a mounted agent kind.
pub fn agent_short_label(agent: &str) -> &'static str {
    match agent {
        AgentKind::REBON => "Rebon",
        AgentKind::CLAUDE_CODE => "Claude",
        AgentKind::CODEX => "Codex",
        AgentKind::ANTIGRAVITY => "Antigravity",
        AgentKind::GEMINI_CLI => "Gemini",
        AgentKind::QWEN_CODE => "Qwen",
        AgentKind::KIMI_CLI => "Kimi",
        AgentKind::OPENCODE => "OpenCode",
        AgentKind::PI => "Pi",
        AgentKind::ZCODE => "ZCode",
        AgentKind::AMP => "Amp",
        AgentKind::CURSOR_AGENT => "Cursor",
        AgentKind::GROK => "Grok",
        AgentKind::CRUSH => "Crush",
        AgentKind::DSH => "DSH",
        _ => "Agent",
    }
}

/// Short capability hint for orchestrator planning.
pub fn agent_strength_hint(agent: &str) -> &'static str {
    match agent {
        AgentKind::CLAUDE_CODE => "Architecture, deep reasoning, complex refactoring & code review",
        AgentKind::CODEX => "Fast focused coding, test generation & isolated worktree implementation",
        AgentKind::REBON => "Built-in Rebon session with full native tools & worktree isolation",
        AgentKind::ANTIGRAVITY => "Full-stack agentic coding, browser & multimodal research (agy)",
        AgentKind::GEMINI_CLI => "Large-context codebase analysis, docs & multimodal reasoning",
        AgentKind::QWEN_CODE => "General coding & repository exploration",
        AgentKind::OPENCODE => "Multi-provider CLI coding assistant",
        AgentKind::GROK => "Fast repo-wide analysis & coding via Grok CLI",
        AgentKind::DSH => "DeepSeek Harness coding & plugin workflows",
        AgentKind::ZCODE => "ZCode CLI coding assistant",
        _ => "Mounted external CLI agent",
    }
}

/// Normalizes common user/model aliases (`claude`, `@codex`, `gemini`, etc.)
/// into canonical [`AgentKind`] identifiers.
pub fn normalize_bot_agent(raw: &str) -> String {
    let clean = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    match clean.as_str() {
        "claude" | "claudecode" | "claude-code" | "claude_code" => {
            AgentKind::CLAUDE_CODE.to_string()
        }
        "codex" | "openai-codex" => AgentKind::CODEX.to_string(),
        "rebon" | "rebon-code" => AgentKind::REBON.to_string(),
        "agy" | "antigravity" | "antigravity-cli" => AgentKind::ANTIGRAVITY.to_string(),
        "gemini" | "gemini-cli" => AgentKind::GEMINI_CLI.to_string(),
        "qwen" | "qwen-code" => AgentKind::QWEN_CODE.to_string(),
        "kimi" | "kimi-cli" => AgentKind::KIMI_CLI.to_string(),
        "opencode" => AgentKind::OPENCODE.to_string(),
        "grok" | "grokcode" | "grok-code" | "grok-build" => AgentKind::GROK.to_string(),
        "dsh" | "deepseek-harness" => AgentKind::DSH.to_string(),
        "zcode" => AgentKind::ZCODE.to_string(),
        "cursor" | "cursor-agent" => AgentKind::CURSOR_AGENT.to_string(),
        other => other.to_string(),
    }
}

impl GroupStore {
    /// Persists the live resident Bot status snapshot written by the desktop app.
    pub fn save_bot_status_snapshot(&self, snapshot: &BotStatusSnapshot) -> Result<()> {
        std::fs::create_dir_all(self.root())?;
        write_json(&self.root().join(BOT_STATUS_FILE), snapshot)
    }

    /// Reads the latest desktop-written Bot status snapshot (empty when absent).
    pub fn load_bot_status_snapshot(&self) -> BotStatusSnapshot {
        let path = self.root().join(BOT_STATUS_FILE);
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Returns the merged list of mounted/resident Bots available for
    /// orchestration in `project_cwd`, combining live desktop status with
    /// `agents.json` policy.
    pub fn list_available_bots(&self, project_cwd: Option<&str>) -> Vec<AvailableBotInfo> {
        let policy = self.agent_policy().unwrap_or_default();
        let snapshot = self.load_bot_status_snapshot();
        let live_by_agent: BTreeMap<String, AvailableBotInfo> = project_cwd
            .and_then(|cwd| {
                let key = normalize_project_key(cwd);
                snapshot
                    .by_project
                    .iter()
                    .find(|(k, _)| normalize_project_key(k) == key)
                    .map(|(_, list)| {
                        list.iter()
                            .map(|b| (b.agent.clone(), b.clone()))
                            .collect::<BTreeMap<_, _>>()
                    })
            })
            .unwrap_or_default();

        let mut candidates: Vec<String> = policy.resident_bot_agents();
        for core in [
            AgentKind::CLAUDE_CODE,
            AgentKind::CODEX,
            AgentKind::REBON,
            AgentKind::GEMINI_CLI,
            AgentKind::QWEN_CODE,
            AgentKind::OPENCODE,
        ] {
            let s = core.to_string();
            if !candidates.contains(&s) && policy.allows(core) {
                candidates.push(s);
            }
        }
        for detected in &snapshot.detected_agents {
            if !candidates.contains(detected) && policy.allows(detected) {
                candidates.push(detected.clone());
            }
        }

        candidates
            .into_iter()
            .map(|agent| {
                if let Some(live) = live_by_agent.get(&agent) {
                    return live.clone();
                }
                let resident = policy.is_resident_bot(&agent);
                let allowed = policy.allows(&agent);
                let supports_worktree = matches!(
                    agent.as_str(),
                    AgentKind::REBON | AgentKind::CLAUDE_CODE | AgentKind::CODEX
                );
                AvailableBotInfo {
                    label: agent_short_label(&agent).to_string(),
                    resident,
                    allowed,
                    status: "standby".to_string(),
                    live_id: None,
                    context_percent: None,
                    supports_worktree,
                    compact_command: policy.compact_command(&agent),
                    strengths: agent_strength_hint(&agent).to_string(),
                    agent,
                }
            })
            .collect()
    }

    fn dispatches_dir(&self) -> PathBuf {
        self.root().join(BOT_DISPATCHES_DIR)
    }

    /// Enqueues an approved orchestration dispatch plan for the desktop app to
    /// materialize (create/reuse group, start/compact Bots, inject tasks).
    pub fn enqueue_bot_dispatch(&self, mut record: BotDispatchRecord) -> Result<BotDispatchRecord> {
        if record.slots.is_empty() {
            bail!("orchestration dispatch requires at least one bot slot");
        }
        if record.group_name.trim().is_empty() {
            bail!("group_name cannot be empty");
        }
        for slot in &mut record.slots {
            slot.agent = normalize_bot_agent(&slot.agent);
            if slot.task.trim().is_empty() {
                bail!("task for bot `{}` cannot be empty", slot.agent);
            }
        }
        let now = now_ms();
        if record.id.trim().is_empty() {
            let seq = NEXT_DISPATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            record.id = format!("disp-{now}-{seq}");
        }
        record.state = BotDispatchState::Pending;
        record.created_at_ms = now;
        record.updated_at_ms = now;

        with_dispatch_lock(self, || {
            let dir = self.dispatches_dir();
            std::fs::create_dir_all(&dir)?;
            write_json(&dir.join(format!("{}.json", record.id)), &record)?;
            Ok(record)
        })
    }

    /// Atomically claims all `Pending` dispatch records so the desktop app
    /// processes each approved plan exactly once.
    pub fn claim_pending_bot_dispatches(&self) -> Result<Vec<BotDispatchRecord>> {
        let dir = self.dispatches_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        with_dispatch_lock(self, || {
            let mut claimed = Vec::new();
            let now = now_ms();
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Ok(Vec::new());
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(mut rec) = serde_json::from_str::<BotDispatchRecord>(&text) else {
                    continue;
                };
                if rec.state == BotDispatchState::Pending {
                    rec.state = BotDispatchState::Claimed;
                    rec.updated_at_ms = now;
                    write_json(&path, &rec)?;
                    claimed.push(rec);
                }
            }
            claimed.sort_by_key(|r| r.created_at_ms);
            Ok(claimed)
        })
    }

    /// Updates a claimed dispatch record with the resolved group id and notes.
    pub fn finish_bot_dispatch(
        &self,
        dispatch_id: &str,
        state: BotDispatchState,
        resolved_group_id: Option<String>,
        notes: Vec<String>,
    ) -> Result<()> {
        with_dispatch_lock(self, || {
            let path = self.dispatches_dir().join(format!("{dispatch_id}.json"));
            if !path.is_file() {
                return Ok(());
            }
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let mut rec: BotDispatchRecord = serde_json::from_str(&text)?;
            rec.state = state;
            rec.updated_at_ms = now_ms();
            if resolved_group_id.is_some() {
                rec.resolved_group_id = resolved_group_id;
            }
            rec.notes = notes;
            write_json(&path, &rec)
        })
    }

    /// Lists recent dispatch records (newest first) for status inspection.
    pub fn list_bot_dispatches(&self, limit: usize) -> Vec<BotDispatchRecord> {
        let dir = self.dispatches_dir();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out: Vec<BotDispatchRecord> = entries
            .flatten()
            .filter_map(|e| {
                let text = std::fs::read_to_string(e.path()).ok()?;
                serde_json::from_str::<BotDispatchRecord>(&text).ok()
            })
            .collect();
        out.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        if limit > 0 {
            out.truncate(limit);
        }
        out
    }
}

fn with_dispatch_lock<T>(store: &GroupStore, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(store.root())?;
    let lock_path = store.root().join(BOT_DISPATCHES_LOCK);
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock.lock_exclusive()?;
    let res = f();
    let _ = lock.unlock();
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_dispatch_queue_normalizes_agents_and_claims_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));

        let queued = store
            .enqueue_bot_dispatch(BotDispatchRecord {
                id: String::new(),
                project_cwd: "/work/app".into(),
                group_id: None,
                group_name: "Auth Refactor".into(),
                goal: "Refactor OAuth2 flow".into(),
                user_confirmed: true,
                requested_by_agent: Some(AgentKind::REBON.into()),
                requested_by_session: Some("router-1".into()),
                slots: vec![
                    BotDispatchSlot {
                        agent: "@codex".into(),
                        alias: Some("Coder".into()),
                        role: Some("Implementer".into()),
                        task: "Refactor token store".into(),
                        title: Some("Refactor token store".into()),
                        access: Access::Edit,
                        isolation: SpawnIsolation::Worktree,
                        model: None,
                        use_resident_bot: true,
                    },
                    BotDispatchSlot {
                        agent: "claude".into(),
                        alias: Some("Reviewer".into()),
                        role: Some("Reviewer".into()),
                        task: "Audit security boundaries".into(),
                        title: Some("Security audit".into()),
                        access: Access::Read,
                        isolation: SpawnIsolation::Shared,
                        model: None,
                        use_resident_bot: true,
                    },
                ],
                state: BotDispatchState::Pending,
                created_at_ms: 0,
                updated_at_ms: 0,
                resolved_group_id: None,
                notes: Vec::new(),
            })
            .unwrap();

        assert_eq!(queued.slots[0].agent, AgentKind::CODEX);
        assert_eq!(queued.slots[1].agent, AgentKind::CLAUDE_CODE);

        let first_claim = store.claim_pending_bot_dispatches().unwrap();
        assert_eq!(first_claim.len(), 1);
        assert_eq!(first_claim[0].id, queued.id);

        // Second claim yields nothing (at-most-once execution).
        assert!(store.claim_pending_bot_dispatches().unwrap().is_empty());

        store
            .finish_bot_dispatch(
                &queued.id,
                BotDispatchState::Dispatched,
                Some("g-auth".into()),
                vec!["Dispatched 2 bots".into()],
            )
            .unwrap();
        let listed = store.list_bot_dispatches(10);
        assert_eq!(listed[0].state, BotDispatchState::Dispatched);
        assert_eq!(listed[0].resolved_group_id.as_deref(), Some("g-auth"));
    }

    #[test]
    fn list_available_bots_merges_live_desktop_status_and_resident_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        store
            .set_agent_resident_bot(AgentKind::CODEX, true, Some(true))
            .unwrap();

        let mut snap = BotStatusSnapshot::default();
        snap.by_project.insert(
            "/work/app".into(),
            vec![AvailableBotInfo {
                agent: AgentKind::CODEX.into(),
                label: "Codex".into(),
                resident: true,
                allowed: true,
                status: "ready".into(),
                live_id: Some("sess-codex".into()),
                context_percent: Some(32),
                supports_worktree: true,
                compact_command: "/compact".into(),
                strengths: "Fast coder".into(),
            }],
        );
        store.save_bot_status_snapshot(&snap).unwrap();

        let bots = store.list_available_bots(Some("/work/app"));
        let codex = bots
            .iter()
            .find(|b| b.agent == AgentKind::CODEX)
            .expect("codex present");
        assert!(codex.resident);
        assert_eq!(codex.status, "ready");
        assert_eq!(codex.context_percent, Some(32));
    }
}
