//! Focused built-in presets for cross-agent Memory and Mailbox adapters.
//!
//! Rebon ships an independent Obsidian-ready Memory Vault and native group
//! mailbox out of the box. External adapters focus strictly on what complements
//! that core cleanly:
//! - Magpie MCP federation (`magpie-memory`, `magpie-mailbox`)
//! - Local filesystem vaults, repo instruction docs, and shared JSONL buses
//! - Generic custom MCP escape hatches (`custom-mcp-memory`, `custom-mcp-mailbox`)

use std::collections::BTreeMap;

use serde_json::json;

use super::{
    AdapterTransport, FilesystemFormat, MailboxAdapterConfig, MailboxToolMapping,
    MemoryAdapterConfig, MemoryToolMapping,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterCategory {
    Memory,
    Mailbox,
}

/// Metadata describing one built-in preset in the catalog.
#[derive(Clone, Copy, Debug)]
pub struct AdapterPresetInfo {
    pub id: &'static str,
    pub category: AdapterCategory,
    pub display_name: &'static str,
    pub summary: &'static str,
    pub transport_label: &'static str,
    /// Substrings matched case-insensitively against configured MCP server names
    /// during automatic local discovery.
    pub detect_mcp_names: &'static [&'static str],
    pub default_read_only: bool,
    pub default_write_only: bool,
}

pub const MEMORY_PRESETS: &[AdapterPresetInfo] = &[
    AdapterPresetInfo {
        id: "native",
        category: AdapterCategory::Memory,
        display_name: "Rebon Native Memory",
        summary: "Built-in zero-dependency Global/Project/Room memory store with revision history.",
        transport_label: "Native",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "magpie-memory",
        category: AdapterCategory::Memory,
        display_name: "Magpie Memory (MCP)",
        summary: "Cross-agent shared memory federation via Magpie MCP (team/global sync).",
        transport_label: "MCP",
        detect_mcp_names: &["magpie-memory", "magpie_memory"],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "markdown-vault",
        category: AdapterCategory::Memory,
        display_name: "Markdown / Obsidian Folder",
        summary: "Pure-Rust full-text search & note writer over a local Markdown directory.",
        transport_label: "Filesystem",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "project-instructions",
        category: AdapterCategory::Memory,
        display_name: "Project Instructions (REBON/AGENTS/CLAUDE.md)",
        summary: "Zero-dependency read-only aggregator for repo instruction & convention docs.",
        transport_label: "Filesystem",
        detect_mcp_names: &[],
        default_read_only: true,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "custom-mcp-memory",
        category: AdapterCategory::Memory,
        display_name: "Custom MCP Memory",
        summary: "Connect any MCP server with custom tool names and argument templates.",
        transport_label: "MCP",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
];

pub const MAILBOX_PRESETS: &[AdapterPresetInfo] = &[
    AdapterPresetInfo {
        id: "native",
        category: AdapterCategory::Mailbox,
        display_name: "Rebon Native Mailbox",
        summary: "Built-in group log + handoffs/*.md with live filesystem event updates.",
        transport_label: "Native",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "magpie-mailbox",
        category: AdapterCategory::Mailbox,
        display_name: "Magpie Mailbox (MCP)",
        summary: "Cross-harness real-time channels (list_channels / post / read / wait).",
        transport_label: "MCP",
        detect_mcp_names: &["magpie-mailbox", "magpie_mailbox"],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "filesystem-bus",
        category: AdapterCategory::Mailbox,
        display_name: "Shared Directory JSONL Bus",
        summary: "Lock-safe cross-process / WSL / Docker / NAS channel bus on a shared folder.",
        transport_label: "Filesystem",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
    AdapterPresetInfo {
        id: "custom-mcp-mailbox",
        category: AdapterCategory::Mailbox,
        display_name: "Custom MCP Mailbox",
        summary: "Connect any MCP messaging server with declarative tool mappings.",
        transport_label: "MCP",
        detect_mcp_names: &[],
        default_read_only: false,
        default_write_only: false,
    },
];

pub fn memory_preset(id: &str) -> Option<&'static AdapterPresetInfo> {
    MEMORY_PRESETS.iter().find(|preset| preset.id == id)
}

pub fn mailbox_preset(id: &str) -> Option<&'static AdapterPresetInfo> {
    MAILBOX_PRESETS.iter().find(|preset| preset.id == id)
}

/// Builds a ready-to-save [`MemoryAdapterConfig`] from a preset id.
/// `server_or_target` overrides the MCP server name or filesystem root.
pub fn build_memory_config(
    preset_id: &str,
    server_or_target: Option<&str>,
) -> Option<MemoryAdapterConfig> {
    let info = memory_preset(preset_id)?;
    let target = server_or_target.map(str::trim).filter(|s| !s.is_empty());
    let (transport, mapping, priority, primary_write) = match preset_id {
        "native" => (
            AdapterTransport::Native,
            MemoryToolMapping::default(),
            20,
            true,
        ),
        "magpie-memory" => (
            mcp_transport(target.unwrap_or("magpie-memory")),
            MemoryToolMapping {
                search_tool: Some("memory_search".into()),
                search_args: Some(json!({
                    "query": "{{query}}",
                    "scope": "{{scope}}",
                    "limit": "{{limit}}"
                })),
                save_tool: Some("memory_save".into()),
                save_args: Some(json!({
                    "id": "{{id}}",
                    "text": "{{text}}",
                    "kind": "{{kind}}",
                    "scope": "{{scope}}",
                    "tags": "{{tags}}",
                    "why": "{{why}}"
                })),
                forget_tool: Some("memory_forget".into()),
                forget_args: Some(json!({ "id": "{{id}}" })),
                ..Default::default()
            },
            10,
            false,
        ),
        "markdown-vault" => (
            AdapterTransport::Filesystem {
                root: Some(target.unwrap_or(".plans").into()),
                format: FilesystemFormat::MarkdownVault,
            },
            MemoryToolMapping::default(),
            35,
            false,
        ),
        "project-instructions" => (
            AdapterTransport::Filesystem {
                root: target.map(str::to_string),
                format: FilesystemFormat::ProjectInstructions,
            },
            MemoryToolMapping::default(),
            40,
            false,
        ),
        "custom-mcp-memory" => (
            mcp_transport(target.unwrap_or("custom-memory")),
            MemoryToolMapping {
                search_tool: Some("search_memory".into()),
                search_args: Some(json!({ "query": "{{query}}", "limit": "{{limit}}" })),
                save_tool: Some("save_memory".into()),
                save_args: Some(json!({ "text": "{{text}}", "tags": "{{tags}}" })),
                forget_tool: Some("delete_memory".into()),
                forget_args: Some(json!({ "id": "{{id}}" })),
                ..Default::default()
            },
            60,
            false,
        ),
        _ => return None,
    };

    Some(MemoryAdapterConfig {
        id: preset_id.to_string(),
        name: info.display_name.to_string(),
        preset: preset_id.to_string(),
        enabled: true,
        read_only: info.default_read_only,
        primary_write,
        priority,
        transport,
        mapping,
    })
}

/// Builds a ready-to-save [`MailboxAdapterConfig`] from a preset id.
pub fn build_mailbox_config(
    preset_id: &str,
    server_or_target: Option<&str>,
) -> Option<MailboxAdapterConfig> {
    let info = mailbox_preset(preset_id)?;
    let target = server_or_target.map(str::trim).filter(|s| !s.is_empty());
    let (transport, mapping) = match preset_id {
        "native" => (AdapterTransport::Native, MailboxToolMapping::default()),
        "magpie-mailbox" => (
            mcp_transport(target.unwrap_or("magpie-mailbox")),
            MailboxToolMapping {
                list_tool: Some("list_channels".into()),
                list_args: Some(json!({})),
                read_tool: Some("read".into()),
                read_args: Some(json!({
                    "channel": "{{channel}}",
                    "since": "{{since}}",
                    "limit": "{{limit}}"
                })),
                post_tool: Some("post".into()),
                post_args: Some(json!({
                    "channel": "{{channel}}",
                    "text": "{{text}}",
                    "from": "{{from}}",
                    "role": "{{role}}",
                    "reply_to": "{{reply_to_int}}"
                })),
                wait_tool: Some("wait".into()),
                wait_args: Some(json!({
                    "channel": "{{channel}}",
                    "since": "{{since}}",
                    "timeout": "{{timeout}}"
                })),
                ..Default::default()
            },
        ),
        "filesystem-bus" => (
            AdapterTransport::Filesystem {
                root: Some(target.unwrap_or("~/.rebon/shared-bus").into()),
                format: FilesystemFormat::JsonlBus,
            },
            MailboxToolMapping::default(),
        ),
        "custom-mcp-mailbox" => (
            mcp_transport(target.unwrap_or("custom-mailbox")),
            MailboxToolMapping {
                list_tool: Some("list_channels".into()),
                list_args: Some(json!({})),
                read_tool: Some("read_messages".into()),
                read_args: Some(json!({ "channel": "{{channel}}", "limit": "{{limit}}" })),
                post_tool: Some("post_message".into()),
                post_args: Some(json!({
                    "channel": "{{channel}}",
                    "text": "{{text}}",
                    "from": "{{from}}"
                })),
                ..Default::default()
            },
        ),
        _ => return None,
    };

    Some(MailboxAdapterConfig {
        id: preset_id.to_string(),
        name: info.display_name.to_string(),
        preset: preset_id.to_string(),
        enabled: true,
        write_only: info.default_write_only,
        channels: vec!["*".to_string()],
        transport,
        mapping,
    })
}

fn mcp_transport(server: &str) -> AdapterTransport {
    AdapterTransport::Mcp {
        server: server.to_string(),
        command: None,
        args: Vec::new(),
        url: None,
        env: BTreeMap::new(),
    }
}
