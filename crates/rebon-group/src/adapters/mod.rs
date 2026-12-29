//! Pluggable collaboration adapters for cross-agent memory and mailbox buses.
//!
//! Keeps Rebon's independent Memory Vault, handoff documents (`GROUP.md`,
//! `handoffs/*.md`), member identity, and permission boundaries fixed while
//! letting users layer clean local or MCP backends:
//!
//! - [`AdapterTransport::Native`] — built-in zero-dependency Rebon storage;
//! - [`AdapterTransport::Filesystem`] — local Markdown vaults, project
//!   instruction files (`AGENTS.md`/`CLAUDE.md`/`REBON.md`), or shared
//!   directory JSONL buses across WSL/Docker/NAS;
//! - [`AdapterTransport::Mcp`] — declarative tool mapping over any MCP server
//!   (Magpie federation or custom MCP servers).

pub mod discovery;
pub mod local_drivers;
pub mod mapping;
pub mod presets;

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{write_json, GroupStore};

const ADAPTERS_FILE: &str = "adapters.json";
const ADAPTERS_LOCK: &str = "adapters.lock";

/// Where a memory entry applies across projects and collaboration rooms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryScope {
    Global,
    #[default]
    Project,
    Room,
    Agent,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Room => "room",
            Self::Agent => "agent",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "global" | "everywhere" | "user" => Self::Global,
            "room" | "group" | "channel" => Self::Room,
            "agent" | "private" | "self" => Self::Agent,
            _ => Self::Project,
        }
    }
}

/// Canonical memory taxonomy aligned with cross-agent memory stores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryKind {
    Profile,
    Preference,
    Rule,
    Reference,
    #[default]
    Fact,
    Procedure,
    Episode,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::Preference => "preference",
            Self::Rule => "rule",
            Self::Reference => "reference",
            Self::Fact => "fact",
            Self::Procedure => "procedure",
            Self::Episode => "episode",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "profile" => Self::Profile,
            "preference" | "pref" => Self::Preference,
            "rule" | "constraint" | "policy" => Self::Rule,
            "reference" | "ref" | "link" => Self::Reference,
            "procedure" | "workflow" | "howto" => Self::Procedure,
            "episode" | "decision" | "event" => Self::Episode,
            _ => Self::Fact,
        }
    }
}

/// One memory item normalized from any MemoryAdapter backend.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryItem {
    pub id: String,
    pub adapter_id: String,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub read_only: bool,
}

/// Parameters for searching across one or more memory adapters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryQuery {
    pub query: Option<String>,
    pub scope: Option<MemoryScope>,
    pub project: Option<String>,
    pub group_id: Option<String>,
    pub tags: Vec<String>,
    pub limit: usize,
}

/// Parameters for saving or revising a memory item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryWrite {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub scope: MemoryScope,
    #[serde(default)]
    pub kind: MemoryKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// Summary of one channel hosted by a MailboxAdapter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxChannel {
    pub adapter_id: String,
    pub name: String,
    #[serde(default)]
    pub message_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_at_text: Option<String>,
    #[serde(default)]
    pub last_at_ms: u64,
}

/// One normalized message from a MailboxAdapter channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxMessage {
    pub id: String,
    pub adapter_id: String,
    pub channel: String,
    #[serde(default)]
    pub seq: u64,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at_text: Option<String>,
    #[serde(default)]
    pub at_ms: u64,
}

/// Input payload for posting a message to a MailboxAdapter channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxPost {
    pub channel: String,
    pub text: String,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_path: Option<String>,
}

/// Storage format for filesystem-backed adapters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FilesystemFormat {
    /// Directory tree of Markdown files (Obsidian vaults, `.plans/`, docs).
    #[default]
    MarkdownVault,
    /// Project instruction files (`REBON.md`, `AGENTS.md`, `CLAUDE.md`, `MEMORY.md`).
    ProjectInstructions,
    /// Shared directory JSONL channel bus with `fs2` locking.
    JsonlBus,
}

/// Underlying transport for a Memory or Mailbox adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum AdapterTransport {
    /// Built-in zero-dependency Rebon implementation.
    #[default]
    Native,
    /// Local or network-mounted directory (Markdown vault, instructions, or JSONL bus).
    #[serde(rename_all = "camelCase")]
    Filesystem {
        #[serde(skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default)]
        format: FilesystemFormat,
    },
    /// Any MCP server configured in `~/.rebon/config.json` / `.mcp.json` or inline.
    #[serde(rename_all = "camelCase")]
    Mcp {
        /// Server key in `mcpServers`, or a display key when inline command/url is provided.
        server: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    /// Legacy persisted transport (e.g. removed `http` webhooks) kept solely so
    /// existing `adapters.json` files continue to deserialize cleanly.
    #[serde(other)]
    LegacyUnsupported,
}

/// Declarative operation mapping for MCP memory backends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryToolMapping {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forget_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forget_args: Option<Value>,
    /// Optional JSON key hint where items live in responses (e.g. `memories`, `items`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items_field: Option<String>,
}

/// Declarative operation mapping for MCP mailbox backends.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxToolMapping {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_args: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_args: Option<Value>,
    /// Optional JSON key hint for lists/messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items_field: Option<String>,
}

/// One configured Memory adapter instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryAdapterConfig {
    pub id: String,
    pub name: String,
    pub preset: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub read_only: bool,
    /// Primary write target when saving from unified UI without choosing a specific adapter.
    #[serde(default)]
    pub primary_write: bool,
    /// Lower value ranks earlier in merged search results.
    #[serde(default = "default_priority")]
    pub priority: u32,
    #[serde(default)]
    pub transport: AdapterTransport,
    #[serde(default)]
    pub mapping: MemoryToolMapping,
}

/// One configured Mailbox adapter instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxAdapterConfig {
    pub id: String,
    pub name: String,
    pub preset: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Write-only webhook adapters (Slack/Discord/Feishu) cannot list or read channels.
    #[serde(default)]
    pub write_only: bool,
    /// Channel allow-list (`["*"]` mounts every channel discovered from the adapter).
    #[serde(default = "default_wildcard")]
    pub channels: Vec<String>,
    #[serde(default)]
    pub transport: AdapterTransport,
    #[serde(default)]
    pub mapping: MailboxToolMapping,
}

impl MailboxAdapterConfig {
    pub fn allows_channel(&self, channel: &str) -> bool {
        if self.channels.is_empty() {
            return true;
        }
        self.channels.iter().any(|pattern| {
            let trimmed = pattern.trim();
            trimmed == "*" || trimmed.eq_ignore_ascii_case(channel)
        })
    }
}

/// Persisted adapter stack stored in `<config_home>/groups/adapters.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollaborationAdaptersConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub memory: Vec<MemoryAdapterConfig>,
    #[serde(default)]
    pub mailbox: Vec<MailboxAdapterConfig>,
}

impl Default for CollaborationAdaptersConfig {
    fn default() -> Self {
        Self {
            version: 1,
            memory: vec![
                presets::build_memory_config("native", None).expect("native memory preset")
            ],
            mailbox: vec![
                presets::build_mailbox_config("native", None).expect("native mailbox preset")
            ],
        }
    }
}

impl CollaborationAdaptersConfig {
    pub fn enabled_memory(&self) -> Vec<&MemoryAdapterConfig> {
        let mut list: Vec<&MemoryAdapterConfig> =
            self.memory.iter().filter(|item| item.enabled).collect();
        list.sort_by_key(|item| (item.priority, item.id.as_str()));
        list
    }

    pub fn enabled_mailbox(&self) -> Vec<&MailboxAdapterConfig> {
        self.mailbox.iter().filter(|item| item.enabled).collect()
    }

    /// Selects the preferred writable memory adapter: explicit `primary_write`
    /// first, else the highest-priority enabled writable adapter.
    pub fn primary_memory_writer(&self) -> Option<&MemoryAdapterConfig> {
        let enabled = self.enabled_memory();
        enabled
            .iter()
            .copied()
            .find(|item| item.primary_write && !item.read_only)
            .or_else(|| enabled.into_iter().find(|item| !item.read_only))
    }

    pub fn upsert_memory(&mut self, config: MemoryAdapterConfig) {
        if config.primary_write {
            for existing in &mut self.memory {
                existing.primary_write = false;
            }
        }
        if let Some(slot) = self.memory.iter_mut().find(|item| item.id == config.id) {
            *slot = config;
        } else {
            self.memory.push(config);
        }
    }

    pub fn upsert_mailbox(&mut self, config: MailboxAdapterConfig) {
        if let Some(slot) = self.mailbox.iter_mut().find(|item| item.id == config.id) {
            *slot = config;
        } else {
            self.mailbox.push(config);
        }
    }

    pub fn remove_memory(&mut self, id: &str) -> bool {
        let before = self.memory.len();
        self.memory.retain(|item| item.id != id);
        self.memory.len() != before
    }

    pub fn remove_mailbox(&mut self, id: &str) -> bool {
        let before = self.mailbox.len();
        self.mailbox.retain(|item| item.id != id);
        self.mailbox.len() != before
    }
}

fn default_true() -> bool {
    true
}

fn default_priority() -> u32 {
    50
}

fn default_version() -> u32 {
    1
}

fn default_wildcard() -> Vec<String> {
    vec!["*".to_string()]
}

/// Validates adapter ids so they remain clean file/UI identifiers.
pub fn validate_adapter_id(id: &str) -> Result<()> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("invalid adapter id `{id}`");
    }
    Ok(())
}

impl GroupStore {
    pub fn adapters_config_path(&self) -> PathBuf {
        self.root().join(ADAPTERS_FILE)
    }

    /// Loads `<groups>/adapters.json`, returning the built-in zero-config native
    /// defaults when the file has not been created yet.
    pub fn load_adapters_config(&self) -> Result<CollaborationAdaptersConfig> {
        let path = self.adapters_config_path();
        if !path.is_file() {
            return Ok(CollaborationAdaptersConfig::default());
        }
        let bytes =
            std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
        let config: CollaborationAdaptersConfig = serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        Ok(config)
    }

    /// Atomically saves `<groups>/adapters.json` under an exclusive file lock.
    pub fn save_adapters_config(&self, config: &CollaborationAdaptersConfig) -> Result<()> {
        for item in &config.memory {
            validate_adapter_id(&item.id)?;
        }
        for item in &config.mailbox {
            validate_adapter_id(&item.id)?;
        }
        std::fs::create_dir_all(self.root())
            .with_context(|| format!("failed to create {}", self.root().display()))?;
        let lock_path = self.root().join(ADAPTERS_LOCK);
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("failed to open {}", lock_path.display()))?;
        lock.lock_exclusive()
            .with_context(|| format!("failed to lock {}", lock_path.display()))?;
        let outcome = write_json(&self.adapters_config_path(), config);
        let _ = lock.unlock();
        outcome
    }
}

/// Ensures every adapter path resolved from user config stays clean.
pub fn expand_user_path(raw: &str, project_cwd: Option<&Path>) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        {
            return home.join(rest);
        }
    }
    let path = PathBuf::from(trimmed);
    if path.is_relative() {
        if let Some(project) = project_cwd {
            return project.join(path);
        }
    }
    path
}

#[cfg(test)]
mod tests;
