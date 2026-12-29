//! Auto-discovery of external Memory and Mailbox adapters from locally
//! configured MCP servers (`~/.rebon/config.json`, `.mcp.json`, Claude/Codex/
//! Antigravity configs).

use super::presets::{build_mailbox_config, build_memory_config, MAILBOX_PRESETS, MEMORY_PRESETS};
use super::{CollaborationAdaptersConfig, MailboxAdapterConfig, MemoryAdapterConfig};

/// Adapters discovered on this machine that are not yet registered in `config`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscoveredAdapters {
    pub memory: Vec<MemoryAdapterConfig>,
    pub mailbox: Vec<MailboxAdapterConfig>,
}

impl DiscoveredAdapters {
    pub fn is_empty(&self) -> bool {
        self.memory.is_empty() && self.mailbox.is_empty()
    }

    pub fn total(&self) -> usize {
        self.memory.len() + self.mailbox.len()
    }
}

/// Matches configured MCP server names against built-in Memory and Mailbox
/// preset signatures, skipping adapters already present in `existing`.
pub fn discover_from_mcp_servers<S: AsRef<str>>(
    mcp_server_names: &[S],
    existing: &CollaborationAdaptersConfig,
) -> DiscoveredAdapters {
    let mut out = DiscoveredAdapters::default();
    for raw in mcp_server_names {
        let server_name = raw.as_ref().trim();
        if server_name.is_empty() {
            continue;
        }
        let lower = server_name.to_ascii_lowercase();
        if let Some(preset) = MEMORY_PRESETS.iter().find(|preset| {
            preset
                .detect_mcp_names
                .iter()
                .any(|sig| lower == *sig || lower.contains(sig))
        }) {
            let already = existing.memory.iter().any(|item| {
                item.preset == preset.id
                    || matches!(&item.transport, super::AdapterTransport::Mcp { server, .. } if server.eq_ignore_ascii_case(server_name))
            }) || out.memory.iter().any(|item| item.preset == preset.id);
            if !already {
                if let Some(mut cfg) = build_memory_config(preset.id, Some(server_name)) {
                    cfg.id = unique_id(preset.id, existing.memory.iter().map(|i| i.id.as_str()));
                    out.memory.push(cfg);
                }
            }
        }
        if let Some(preset) = MAILBOX_PRESETS.iter().find(|preset| {
            preset
                .detect_mcp_names
                .iter()
                .any(|sig| lower == *sig || lower.contains(sig))
        }) {
            let already = existing.mailbox.iter().any(|item| {
                item.preset == preset.id
                    || matches!(&item.transport, super::AdapterTransport::Mcp { server, .. } if server.eq_ignore_ascii_case(server_name))
            }) || out.mailbox.iter().any(|item| item.preset == preset.id);
            if !already {
                if let Some(mut cfg) = build_mailbox_config(preset.id, Some(server_name)) {
                    cfg.id = unique_id(preset.id, existing.mailbox.iter().map(|i| i.id.as_str()));
                    out.mailbox.push(cfg);
                }
            }
        }
    }
    out
}

fn unique_id<'a>(base: &str, existing: impl Iterator<Item = &'a str>) -> String {
    let taken: std::collections::HashSet<&str> = existing.collect();
    if !taken.contains(base) {
        return base.to_string();
    }
    for n in 2..1000 {
        let candidate = format!("{base}-{n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    format!("{base}-extra")
}
