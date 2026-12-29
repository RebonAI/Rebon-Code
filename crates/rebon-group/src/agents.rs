//! Which agent programs may be in groups at all — the desktop app's
//! 设置 > 群组 switches.
//!
//! One file under the groups root, `agents.json`, names the programs
//! switched out: `{"excluded": ["codex"]}`. No file means every program may
//! join. [`GroupStore::join`] is the gate, so every way in — `rebon mcp
//! serve`, the `groups` plugin on a Rebon session, the desktop app's own
//! pickers — is refused alike; `rebon mcp serve` also stops listing the
//! tools to a program switched out, once it can tell who is calling.
//!
//! Switching a program out does not take its sessions out of the groups
//! they are already in. The app does that, after asking whether their
//! sessions go too, because only it can ask.
//!
//! The same file says how an agent other than Rebon, Claude Code and Codex
//! comes in: by default as a member Rebon runs over ACP, which writes
//! nothing into the project; with `{"projectFiles": ["gemini-cli"]}`, also
//! through the project files that let one the user starts in its own
//! terminal join (`.gemini/settings.json` and the like).

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::identity::AgentKind;
use crate::store::{write_json, GroupStore};

const AGENTS_FILE: &str = "agents.json";

/// Default idle threshold (minutes) before a mounted agent is automatically
/// sent its CLI compact command.
pub const DEFAULT_IDLE_COMPACT_MINUTES: u32 = 5;

fn default_true() -> bool {
    true
}

/// Per-agent idle auto-compact policy stored inside `agents.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdleCompactPolicy {
    pub enabled: bool,
    /// Slash command typed into the agent's CLI (`None` uses [`default_compact_command`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Idle minutes threshold (`None` uses [`DEFAULT_IDLE_COMPACT_MINUTES`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_minutes: Option<u32>,
}

/// Per-agent resident bot policy (non-group Orca-style always-available bot).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBotPolicy {
    /// Whether this mounted agent is exposed as an on-demand resident bot in the sidebar.
    #[serde(default)]
    pub resident: bool,
    /// Automatically run hidden `/compact` on the bot's prior history before sending a new task.
    #[serde(default = "default_true")]
    pub compact_before_send: bool,
}

impl Default for AgentBotPolicy {
    fn default() -> Self {
        Self {
            resident: false,
            compact_before_send: true,
        }
    }
}

/// Resolved idle auto-compact instruction for a running mounted agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedIdleCompact {
    pub command: String,
    pub idle_minutes: u32,
}

/// Built-in default idle auto-compact toggle for `agent`.
pub fn default_idle_compact_enabled(agent: &str) -> bool {
    matches!(
        agent,
        AgentKind::REBON | AgentKind::CLAUDE_CODE | AgentKind::CODEX
    )
}

/// Built-in CLI slash command used to compact `agent`'s context.
pub fn default_compact_command(agent: &str) -> &'static str {
    match agent {
        AgentKind::GEMINI_CLI | AgentKind::QWEN_CODE => "/compress",
        _ => "/compact",
    }
}

/// `agents.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPolicy {
    /// Agent programs (`AgentKind` names) that may not join a group.
    #[serde(default)]
    pub excluded: BTreeSet<String>,
    /// Agent programs past Rebon, Claude Code and Codex whose project files
    /// the app writes ([`Self::writes_project_files`]). None by default.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub project_files: BTreeSet<String>,
    /// Per-agent idle auto-compact switches and CLI command mappings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub idle_compact: BTreeMap<String, AgentIdleCompactPolicy>,
    /// Per-instance (`"<agent>:<session_id>"` or `"bot:<agent>"`) tri-state overrides
    /// (`true` = force on, `false` = force off; absent = inherit agent policy).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub session_idle_compact: BTreeMap<String, bool>,
    /// Per-agent resident bot switches (always-available mounted bots without a group).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resident_bots: BTreeMap<String, AgentBotPolicy>,
}

impl AgentPolicy {
    pub fn allows(&self, agent: &str) -> bool {
        !self.excluded.contains(agent)
    }

    /// Whether the app puts `agent`'s group tools in a project's files, for
    /// a session the user starts in its own terminal: always for Rebon,
    /// Claude Code and Codex, whose members it starts that way; for any
    /// other agent only once the user asked for it, since that agent joins
    /// as a member Rebon runs over ACP without them.
    pub fn writes_project_files(&self, agent: &str) -> bool {
        matches!(
            agent,
            AgentKind::REBON | AgentKind::CLAUDE_CODE | AgentKind::CODEX
        ) || self.project_files.contains(agent)
    }

    /// Whether idle auto-compact is enabled for `agent` in settings.
    pub fn idle_compact_enabled(&self, agent: &str) -> bool {
        self.idle_compact
            .get(agent)
            .map_or_else(|| default_idle_compact_enabled(agent), |p| p.enabled)
    }

    /// Slash command sent to compact `agent`'s context.
    pub fn compact_command(&self, agent: &str) -> String {
        self.idle_compact
            .get(agent)
            .and_then(|p| p.command.as_deref())
            .map(str::trim)
            .filter(|cmd| !cmd.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_compact_command(agent).to_string())
    }

    /// Idle threshold in minutes before auto-compacting `agent`.
    pub fn idle_compact_minutes(&self, agent: &str) -> u32 {
        self.idle_compact
            .get(agent)
            .and_then(|p| p.idle_minutes)
            .filter(|&m| m > 0)
            .unwrap_or(DEFAULT_IDLE_COMPACT_MINUTES)
    }

    /// Tri-state override stored for a specific member/session/bot key.
    pub fn session_idle_compact_override(&self, instance_key: &str) -> Option<bool> {
        self.session_idle_compact.get(instance_key).copied()
    }

    /// Resolves whether a running mounted agent should be idle-compacted now.
    ///
    /// Precedence: explicit instance override > explicit per-agent setting >
    /// `(global_enabled && built-in default)`.
    pub fn effective_idle_compact(
        &self,
        agent: &str,
        instance_key: Option<&str>,
        global_enabled: bool,
    ) -> Option<ResolvedIdleCompact> {
        let enabled = match instance_key.and_then(|k| self.session_idle_compact.get(k).copied()) {
            Some(explicit) => explicit,
            None => match self.idle_compact.get(agent) {
                Some(policy) => policy.enabled,
                None => global_enabled && default_idle_compact_enabled(agent),
            },
        };
        enabled.then(|| ResolvedIdleCompact {
            command: self.compact_command(agent),
            idle_minutes: self.idle_compact_minutes(agent),
        })
    }

    /// Whether `agent` is enabled as a resident bot (non-group direct dispatch).
    pub fn is_resident_bot(&self, agent: &str) -> bool {
        self.resident_bots.get(agent).is_some_and(|p| p.resident)
    }

    /// Whether sending a new task to resident bot `agent` runs a hidden compact first.
    pub fn bot_compact_before_send(&self, agent: &str) -> bool {
        self.resident_bots
            .get(agent)
            .map_or(true, |p| p.compact_before_send)
    }

    /// All agents currently enabled as resident bots, in deterministic order.
    pub fn resident_bot_agents(&self) -> Vec<String> {
        self.resident_bots
            .iter()
            .filter(|(_, p)| p.resident)
            .map(|(agent, _)| agent.clone())
            .collect()
    }
}

impl GroupStore {
    /// The switches as they stand. A missing file is everyone in; a file
    /// that does not parse is an error, so the gate in `join` fails closed
    /// rather than reading a damaged switch as on.
    pub fn agent_policy(&self) -> Result<AgentPolicy> {
        let path = self.root().join(AGENTS_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("{} is not valid", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(AgentPolicy::default())
            }
            Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
        }
    }

    /// Lets `agent` into groups, or keeps it out of new ones.
    pub fn set_agent_allowed(&self, agent: &str, allowed: bool) -> Result<AgentPolicy> {
        let mut policy = self.agent_policy()?;
        if allowed {
            policy.excluded.remove(agent);
        } else {
            policy.excluded.insert(agent.to_string());
        }
        self.write_agent_policy(&policy)?;
        Ok(policy)
    }

    /// Lets the app write `agent`'s project files
    /// ([`AgentPolicy::writes_project_files`]), or stops it writing more.
    /// Files already written stay where they are.
    pub fn set_project_files(&self, agent: &str, on: bool) -> Result<AgentPolicy> {
        let mut policy = self.agent_policy()?;
        if on {
            policy.project_files.insert(agent.to_string());
        } else {
            policy.project_files.remove(agent);
        }
        self.write_agent_policy(&policy)?;
        Ok(policy)
    }

    /// Configures idle auto-compact for one mounted `agent`.
    pub fn set_agent_idle_compact(
        &self,
        agent: &str,
        enabled: bool,
        command: Option<String>,
        idle_minutes: Option<u32>,
    ) -> Result<AgentPolicy> {
        let mut policy = self.agent_policy()?;
        let clean_cmd = command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != default_compact_command(agent))
            .map(str::to_string);
        let clean_mins = idle_minutes.filter(|&m| m > 0 && m != DEFAULT_IDLE_COMPACT_MINUTES);
        if enabled == default_idle_compact_enabled(agent)
            && clean_cmd.is_none()
            && clean_mins.is_none()
        {
            policy.idle_compact.remove(agent);
        } else {
            policy.idle_compact.insert(
                agent.to_string(),
                AgentIdleCompactPolicy {
                    enabled,
                    command: clean_cmd,
                    idle_minutes: clean_mins,
                },
            );
        }
        self.write_agent_policy(&policy)?;
        Ok(policy)
    }

    /// Sets or clears a tri-state idle auto-compact override for a specific
    /// member/session/bot key (`None` restores inheritance from agent policy).
    pub fn set_session_idle_compact(
        &self,
        instance_key: &str,
        override_enabled: Option<bool>,
    ) -> Result<AgentPolicy> {
        let mut policy = self.agent_policy()?;
        match override_enabled {
            Some(on) => {
                policy
                    .session_idle_compact
                    .insert(instance_key.to_string(), on);
            }
            None => {
                policy.session_idle_compact.remove(instance_key);
            }
        }
        self.write_agent_policy(&policy)?;
        Ok(policy)
    }

    /// Toggles whether `agent` is enabled as a resident mounted bot (and optionally
    /// whether it auto-compacts prior history before dispatching new messages).
    pub fn set_agent_resident_bot(
        &self,
        agent: &str,
        resident: bool,
        compact_before_send: Option<bool>,
    ) -> Result<AgentPolicy> {
        let mut policy = self.agent_policy()?;
        let prev = policy
            .resident_bots
            .get(agent)
            .cloned()
            .unwrap_or_default();
        let next = AgentBotPolicy {
            resident,
            compact_before_send: compact_before_send.unwrap_or(prev.compact_before_send),
        };
        if !next.resident && next.compact_before_send {
            policy.resident_bots.remove(agent);
        } else {
            policy.resident_bots.insert(agent.to_string(), next);
        }
        self.write_agent_policy(&policy)?;
        Ok(policy)
    }

    fn write_agent_policy(&self, policy: &AgentPolicy) -> Result<()> {
        std::fs::create_dir_all(self.root())
            .with_context(|| format!("failed to create {}", self.root().display()))?;
        write_json(&self.root().join(AGENTS_FILE), policy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Delivery, Member};

    fn member(agent: &str, session_id: &str) -> Member {
        Member {
            agent: agent.into(),
            session_id: session_id.into(),
            alias: format!("{agent}-{session_id}"),
            role: None,
            delivery: Delivery::Auto,
            joined_at_ms: 1,
        }
    }

    #[test]
    fn with_no_file_every_agent_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let policy = store.agent_policy().unwrap();
        assert_eq!(policy, AgentPolicy::default());
        for agent in [
            AgentKind::REBON,
            AgentKind::CLAUDE_CODE,
            AgentKind::CODEX,
            "unknown",
        ] {
            assert!(policy.allows(agent), "{agent}");
        }
    }

    #[test]
    fn switching_out_and_back_in_round_trips_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        // The root does not exist yet: the first switch creates it.
        let store = GroupStore::new(dir.path().join("groups"));
        let out = store.set_agent_allowed(AgentKind::CODEX, false).unwrap();
        assert!(!out.allows(AgentKind::CODEX));
        assert!(out.allows(AgentKind::CLAUDE_CODE));
        assert_eq!(store.agent_policy().unwrap(), out);
        let text = std::fs::read_to_string(store.root().join(AGENTS_FILE)).unwrap();
        assert!(text.contains("\"excluded\""), "{text}");

        // Twice out is still once in the set.
        store.set_agent_allowed(AgentKind::CODEX, false).unwrap();
        assert_eq!(store.agent_policy().unwrap().excluded.len(), 1);

        let back = store.set_agent_allowed(AgentKind::CODEX, true).unwrap();
        assert!(back.allows(AgentKind::CODEX));
        assert_eq!(store.agent_policy().unwrap(), AgentPolicy::default());
    }

    #[test]
    fn a_switched_out_agent_cannot_join_and_the_others_still_can() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        let group = store.create("refactor", "/work/app").unwrap();
        store
            .set_agent_allowed(AgentKind::CLAUDE_CODE, false)
            .unwrap();

        let refused = store
            .join(&group.id, member(AgentKind::CLAUDE_CODE, "c1"))
            .unwrap_err();
        assert!(
            refused.to_string().contains(AgentKind::CLAUDE_CODE),
            "{refused:#}"
        );
        assert!(store.load(&group.id).unwrap().members.is_empty());

        store
            .join(&group.id, member(AgentKind::CODEX, "x1"))
            .unwrap();
        store
            .set_agent_allowed(AgentKind::CLAUDE_CODE, true)
            .unwrap();
        store
            .join(&group.id, member(AgentKind::CLAUDE_CODE, "c1"))
            .unwrap();
        assert_eq!(store.load(&group.id).unwrap().members.len(), 2);
    }

    #[test]
    fn every_known_agent_can_be_admitted_excluded_and_reenabled() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        let group = store.create("clients", "/work/app").unwrap();
        for &agent in AgentKind::KNOWN {
            store.set_agent_allowed(agent, false).unwrap();
            assert!(
                store.join(&group.id, member(agent, "s1")).is_err(),
                "{agent}"
            );
            assert!(store.load(&group.id).unwrap().members.is_empty());
            store.set_agent_allowed(agent, true).unwrap();
            let joining = member(agent, "s1");
            store.join(&group.id, joining.clone()).unwrap();
            assert_eq!(store.load(&group.id).unwrap().members[0].agent, agent);
            store.leave(&group.id, &joining.key()).unwrap();
        }
        assert_eq!(store.agent_policy().unwrap(), AgentPolicy::default());
    }

    #[test]
    fn switching_out_leaves_existing_members_where_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        let group = store.create("refactor", "/work/app").unwrap();
        store
            .join(&group.id, member(AgentKind::CODEX, "x1"))
            .unwrap();
        store.set_agent_allowed(AgentKind::CODEX, false).unwrap();
        assert_eq!(store.load(&group.id).unwrap().members.len(), 1);
    }

    #[test]
    fn a_damaged_file_refuses_joins_instead_of_reading_as_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        let group = store.create("refactor", "/work/app").unwrap();
        std::fs::write(dir.path().join(AGENTS_FILE), "{ not json").unwrap();

        assert!(store.agent_policy().is_err());
        assert!(store
            .join(&group.id, member(AgentKind::REBON, "r1"))
            .is_err());
        assert!(store.set_agent_allowed(AgentKind::REBON, false).is_err());
        assert!(store.set_project_files(AgentKind::PI, true).is_err());
    }

    #[test]
    fn only_the_agents_the_app_starts_in_terminals_get_project_files_unasked() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let policy = store.agent_policy().unwrap();
        for agent in [AgentKind::REBON, AgentKind::CLAUDE_CODE, AgentKind::CODEX] {
            assert!(policy.writes_project_files(agent), "{agent}");
        }
        for agent in [
            AgentKind::PI,
            AgentKind::GEMINI_CLI,
            AgentKind::QWEN_CODE,
            AgentKind::CURSOR_AGENT,
            AgentKind::AMP,
            AgentKind::OPENCODE,
        ] {
            assert!(
                !policy.writes_project_files(agent),
                "{agent} joins over ACP"
            );
        }

        let on = store
            .set_project_files(AgentKind::GEMINI_CLI, true)
            .unwrap();
        assert!(on.writes_project_files(AgentKind::GEMINI_CLI));
        assert!(!on.writes_project_files(AgentKind::PI));
        assert!(on.allows(AgentKind::GEMINI_CLI), "a separate switch");
        assert_eq!(store.agent_policy().unwrap(), on);
        let text = std::fs::read_to_string(store.root().join(AGENTS_FILE)).unwrap();
        assert!(text.contains("\"projectFiles\""), "{text}");

        let off = store
            .set_project_files(AgentKind::GEMINI_CLI, false)
            .unwrap();
        assert_eq!(off, AgentPolicy::default());
        let text = std::fs::read_to_string(store.root().join(AGENTS_FILE)).unwrap();
        assert!(
            !text.contains("projectFiles"),
            "an empty list is not written: {text}"
        );
    }

    #[test]
    fn a_file_from_before_project_files_reads_as_none_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        std::fs::write(dir.path().join(AGENTS_FILE), r#"{"excluded":["codex"]}"#).unwrap();
        let policy = store.agent_policy().unwrap();
        assert!(!policy.allows(AgentKind::CODEX));
        assert!(policy.project_files.is_empty());
        assert!(policy.idle_compact.is_empty());
        assert!(policy.resident_bots.is_empty());
    }

    #[test]
    fn per_agent_idle_compact_and_session_override_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));

        // Built-in defaults: codex on (/compact), gemini off (/compress).
        let policy = store.agent_policy().unwrap();
        assert_eq!(
            policy.effective_idle_compact(AgentKind::CODEX, None, true),
            Some(ResolvedIdleCompact {
                command: "/compact".into(),
                idle_minutes: DEFAULT_IDLE_COMPACT_MINUTES,
            })
        );
        assert_eq!(
            policy.effective_idle_compact(AgentKind::GEMINI_CLI, None, true),
            None
        );

        // User explicitly enables gemini-cli and disables codex.
        store
            .set_agent_idle_compact(AgentKind::GEMINI_CLI, true, None, Some(10))
            .unwrap();
        let policy = store
            .set_agent_idle_compact(AgentKind::CODEX, false, None, None)
            .unwrap();
        assert_eq!(
            policy.effective_idle_compact(AgentKind::GEMINI_CLI, None, false),
            Some(ResolvedIdleCompact {
                command: "/compress".into(),
                idle_minutes: 10,
            })
        );
        assert_eq!(
            policy.effective_idle_compact(AgentKind::CODEX, None, true),
            None
        );

        // Per-instance tri-state override beats per-agent switch.
        let policy = store
            .set_session_idle_compact("codex:s1", Some(true))
            .unwrap();
        assert_eq!(
            policy.effective_idle_compact(AgentKind::CODEX, Some("codex:s1"), false),
            Some(ResolvedIdleCompact {
                command: "/compact".into(),
                idle_minutes: DEFAULT_IDLE_COMPACT_MINUTES,
            })
        );
        let policy = store.set_session_idle_compact("codex:s1", None).unwrap();
        assert_eq!(
            policy.effective_idle_compact(AgentKind::CODEX, Some("codex:s1"), true),
            None
        );
    }

    #[test]
    fn resident_bot_policy_round_trips_and_defaults_compact_before_send_on() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let policy = store.agent_policy().unwrap();
        assert!(!policy.is_resident_bot(AgentKind::CODEX));
        assert!(policy.bot_compact_before_send(AgentKind::CODEX));

        let on = store
            .set_agent_resident_bot(AgentKind::CODEX, true, None)
            .unwrap();
        assert!(on.is_resident_bot(AgentKind::CODEX));
        assert!(on.bot_compact_before_send(AgentKind::CODEX));
        assert_eq!(on.resident_bot_agents(), vec![AgentKind::CODEX.to_string()]);

        let off = store
            .set_agent_resident_bot(AgentKind::CODEX, false, Some(true))
            .unwrap();
        assert!(!off.is_resident_bot(AgentKind::CODEX));
        assert!(off.resident_bots.is_empty());
    }
}
