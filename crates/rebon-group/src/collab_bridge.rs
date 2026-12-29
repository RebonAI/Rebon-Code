//! Per-group memory & channel auto-routing bridge.
//!
//! Keeps `rebon-group` pure-Rust and network-free while letting any agent
//! process (`rebon mcp serve`, Rebon's `groups` plugin, CLI hooks) read and
//! write external MCP/HTTP Memory & Mailbox adapters bound to the agent's
//! actual group:
//!
//! - `<group>/collab_cache.json`: external memory items and bound channel
//!   messages synced by the desktop runtime.
//! - `<group>/collab_ops/<op-id>.json`: queued writes/posts/refresh hints
//!   enqueued by agent tools and drained on sub-second `notify` ticks by the
//!   desktop runtime.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::adapters::{
    AdapterTransport, CollaborationAdaptersConfig, MailboxAdapterConfig, MailboxMessage,
    MailboxPost, MemoryAdapterConfig, MemoryItem, MemoryScope, MemoryWrite,
};
use crate::model::{Group, GroupCollabProfile};
use crate::store::{now_ms, write_json, GroupStore};

const COLLAB_CACHE_FILE: &str = "collab_cache.json";
const COLLAB_OPS_DIR: &str = "collab_ops";

static NEXT_OP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Snapshot of external (MCP/HTTP) memories and channel messages synced for a
/// specific group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupCollabCache {
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory_items: Vec<MemoryItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_messages: Vec<MailboxMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_mailbox_adapter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_channel: Option<String>,
}

/// Asynchronous bridge operation written by a headless agent tool process and
/// executed by the desktop runtime's MCP/HTTP adapter pool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum CollabPendingOp {
    #[serde(rename_all = "camelCase")]
    MemoryWrite {
        adapter_ids: Vec<String>,
        write: MemoryWrite,
        at_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    MailboxPost {
        adapter_id: String,
        post: MailboxPost,
        at_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    Refresh { reason: String, at_ms: u64 },
}

/// Resolved memory & channel routing targets for a group, computed from
/// `group.collab` plus `<config_home>/groups/adapters.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedGroupRouting {
    pub group_id: String,
    pub group_name: String,
    pub namespace: String,
    pub inherit_project_memory: bool,
    pub default_write_scope: MemoryScope,
    pub memory_adapters: Vec<String>,
    pub external_memory_adapters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mailbox_adapter: Option<String>,
    pub channel: String,
    pub channel_is_external: bool,
    pub channel_is_local_bus: bool,
}

/// Computes the concrete memory adapters and channel destination for `group`.
pub fn resolve_group_routing(
    config: &CollaborationAdaptersConfig,
    group: &Group,
) -> ResolvedGroupRouting {
    let namespace = group.collab.effective_namespace(&group.id);
    let enabled_memory: Vec<&MemoryAdapterConfig> = config
        .enabled_memory()
        .into_iter()
        .filter(|adapter| group.collab.allows_memory_adapter(&adapter.id))
        .collect();
    let memory_adapters: Vec<String> = enabled_memory.iter().map(|a| a.id.clone()).collect();
    let external_memory_adapters: Vec<String> = enabled_memory
        .iter()
        .filter(|a| matches!(a.transport, AdapterTransport::Mcp { .. }))
        .map(|a| a.id.clone())
        .collect();

    let resolved_mailbox = resolve_mailbox_adapter(config, group);
    let (mailbox_adapter, channel, channel_is_external, channel_is_local_bus) =
        match resolved_mailbox {
            Some(adapter) => {
                let channel = group
                    .collab
                    .channel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| GroupCollabProfile::default_channel_slug(group));
                let is_local_bus = matches!(adapter.transport, AdapterTransport::Filesystem { .. });
                let is_external = matches!(adapter.transport, AdapterTransport::Mcp { .. });
                (Some(adapter.id.clone()), channel, is_external, is_local_bus)
            }
            None => (
                None,
                group
                    .collab
                    .channel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| GroupCollabProfile::default_channel_slug(group)),
                false,
                false,
            ),
        };

    ResolvedGroupRouting {
        group_id: group.id.clone(),
        group_name: group.name.clone(),
        namespace,
        inherit_project_memory: group.collab.inherit_project_memory,
        default_write_scope: group.collab.default_write_scope,
        memory_adapters,
        external_memory_adapters,
        mailbox_adapter,
        channel,
        channel_is_external,
        channel_is_local_bus,
    }
}

/// Finds the non-native mailbox adapter bound to `group`, if any.
pub fn resolve_mailbox_adapter<'a>(
    config: &'a CollaborationAdaptersConfig,
    group: &Group,
) -> Option<&'a MailboxAdapterConfig> {
    if let Some(wanted) = group
        .collab
        .mailbox_adapter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if wanted.eq_ignore_ascii_case("native") {
            return None;
        }
        return config
            .mailbox
            .iter()
            .find(|a| a.enabled && a.id.eq_ignore_ascii_case(wanted));
    }
    if group
        .collab
        .channel
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty())
    {
        return config
            .enabled_mailbox()
            .into_iter()
            .find(|a| !matches!(a.transport, AdapterTransport::Native));
    }
    None
}

impl GroupStore {
    fn collab_cache_path(&self, group_id: &str) -> Result<PathBuf> {
        Ok(self.group_dir(group_id)?.join(COLLAB_CACHE_FILE))
    }

    fn collab_ops_dir(&self, group_id: &str) -> Result<PathBuf> {
        Ok(self.group_dir(group_id)?.join(COLLAB_OPS_DIR))
    }

    /// Reads the synced external memory/channel cache for `group_id`.
    pub fn read_collab_cache(&self, group_id: &str) -> GroupCollabCache {
        let Ok(path) = self.collab_cache_path(group_id) else {
            return GroupCollabCache::default();
        };
        let Ok(raw) = std::fs::read_to_string(path) else {
            return GroupCollabCache::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Atomically updates `<group>/collab_cache.json`.
    pub fn write_collab_cache(&self, group_id: &str, cache: &GroupCollabCache) -> Result<()> {
        let path = self.collab_cache_path(group_id)?;
        write_json(&path, cache)
    }

    /// Enqueues an external adapter operation under `<group>/collab_ops/`.
    pub fn enqueue_collab_op(&self, group_id: &str, op: CollabPendingOp) -> Result<String> {
        let dir = self.collab_ops_dir(group_id)?;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create {}", dir.display()))?;
        let seq = NEXT_OP_SEQ.fetch_add(1, Ordering::Relaxed);
        let op_id = format!("op-{:x}-{:x}-{seq}", now_ms(), std::process::id());
        let path = dir.join(format!("{op_id}.json"));
        write_json(&path, &op)?;
        Ok(op_id)
    }

    /// Lists pending external adapter operations for `group_id`, oldest first.
    pub fn list_collab_ops(&self, group_id: &str) -> Vec<(String, CollabPendingOp)> {
        let Ok(dir) = self.collab_ops_dir(group_id) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut ops = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(op) = serde_json::from_str::<CollabPendingOp>(&raw) {
                    ops.push((stem.to_string(), op));
                }
            }
        }
        ops.sort_by(|a, b| a.0.cmp(&b.0));
        ops
    }

    /// Removes a processed operation file from `<group>/collab_ops/`.
    pub fn remove_collab_op(&self, group_id: &str, op_id: &str) {
        if let Ok(dir) = self.collab_ops_dir(group_id) {
            let _ = std::fs::remove_file(dir.join(format!("{op_id}.json")));
        }
    }
}
