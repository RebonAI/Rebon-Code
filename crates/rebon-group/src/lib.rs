//! Agent groups (RFC-0009, `docs/rfc-agent-groups` in the desktop repo).
//!
//! A group is a handful of agents working in one project — Rebon sessions,
//! Claude Code conversations, other CLIs — that talk through a log Rebon
//! keeps for them instead of through each other's context:
//!
//! ```text
//! <config home>/groups/<group id>/
//!     group.json     who is in it, under which alias, and how they are reached
//!     log.jsonl      notes, requests, replies, memory — one entry per line, by seq
//!     cursors.json   per member: the last entry delivered, the last one read
//!     MEMORY.md      the group's memory as a document, rebuilt from the log
//!     lock           held while any of the above changes
//! ```
//!
//! Everything a member does is an append: a note, a request, the reply to it
//! and a remembered fact differ only in their kind. Nothing is ever pushed
//! into an agent's system prompt or rewritten in its history; reading the
//! log is the agent's own tool call.
//!
//! - [`store`] — the files and the lock.
//! - [`assign`] — work a member hands another and waits for, and the new
//!   members it asks the app to start for it.
//! - [`agents`] — which agent programs may join at all.
//! - [`identity`] — which session a server belongs to, from the environment
//!   the agent started it with.
//! - [`tools`] — the tool schemas and what each call does, as JSON in and
//!   JSON out, for whichever host offers them.
//! - [`deliver`] — what a member has not been handed yet, and the hook
//!   channel end to end.
//! - [`render`] — how pending entries read in an attachment, a hook's
//!   context or a terminal.
//! - [`warmth`] — whether a member can be woken cheaply, from its agent's
//!   own session files.
//!
//! Host-neutral on purpose: this crate knows nothing of MCP or of the
//! engine. `rebon mcp serve` wraps [`tools`] for any MCP client; a Rebon
//! session is meant to get the same tools from a feature plugin.

pub mod adapters;
pub mod agents;
pub mod assign;
pub mod collab_bridge;
pub mod compaction;
pub mod daily_memory;
pub mod deliver;
pub mod handoff_doc;
pub mod identity;
pub mod memory_vault;
pub mod model;
pub mod orchestration;
pub mod render;
pub mod skill;
pub mod store;
pub mod tools;
pub mod warmth;

pub use agents::{
    AgentBotPolicy, AgentIdleCompactPolicy, AgentPolicy, ResolvedIdleCompact,
    DEFAULT_IDLE_COMPACT_MINUTES,
};
pub use compaction::{
    EffectiveCompactionConfig, GroupCompactionConfig, GroupHistoryCompactionOverride,
    GroupHistorySummary, PendingDeltaStats,
};
pub use daily_memory::{
    DailyActivityBundle, DailyDigestOutcome, DailyDigestPayload, DailyDigestTrigger,
    DailyMemoryCursor,
};
pub use identity::{AgentKind, Caller};
pub use memory_vault::{
    DailyMemoryConfig, MemoryCandidate, MemoryVaultConfig, ProjectMemoryVaultConfig,
    ResolvedVaultPaths, VaultMemoryRecord, VaultSaveRequest, VaultSearchHit, VaultSearchQuery,
    VaultStats,
};
pub use model::{
    Delivery, Entry, EntryKind, Group, GroupCollabProfile, Handoff, Member, Via, Warmth,
};
pub use orchestration::{
    AvailableBotInfo, BotDispatchRecord, BotDispatchSlot, BotDispatchState, BotStatusSnapshot,
};
pub use store::GroupStore;

/// Where groups live under a config home.
pub fn default_root(config_home: &std::path::Path) -> std::path::PathBuf {
    config_home.join("groups")
}

#[cfg(test)]
mod user_requests_tests;
