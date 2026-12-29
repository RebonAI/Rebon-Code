use std::collections::HashMap;

use serde_json::{json, Value};

use super::discovery::discover_from_mcp_servers;
use super::local_drivers::{
    forget_local_memory, list_fs_bus_channels, post_fs_bus_channel, read_fs_bus_channel,
    save_local_memory, search_local_memory,
};
use super::mapping::{
    parse_mailbox_channels_response, parse_mailbox_messages_response, parse_memory_response,
    render_template,
};
use super::presets::{build_mailbox_config, build_memory_config, MAILBOX_PRESETS, MEMORY_PRESETS};
use super::{
    validate_adapter_id, CollaborationAdaptersConfig, MailboxPost, MemoryKind, MemoryQuery,
    MemoryScope, MemoryWrite,
};
use crate::GroupStore;

#[test]
fn every_memory_and_mailbox_preset_builds_valid_config() {
    assert_eq!(MEMORY_PRESETS.len(), 5);
    assert_eq!(MAILBOX_PRESETS.len(), 4);
    for preset in MEMORY_PRESETS {
        let cfg = build_memory_config(preset.id, None).expect("memory preset builds");
        assert_eq!(cfg.preset, preset.id);
        validate_adapter_id(&cfg.id).expect("valid adapter id");
    }
    for preset in MAILBOX_PRESETS {
        let cfg = build_mailbox_config(preset.id, None).expect("mailbox preset builds");
        assert_eq!(cfg.preset, preset.id);
        validate_adapter_id(&cfg.id).expect("valid adapter id");
    }
}

#[test]
fn legacy_http_transport_deserializes_gracefully_as_unsupported() {
    let raw = json!({
        "kind": "http",
        "baseUrl": "https://example.invalid/webhook"
    });
    let transport: super::AdapterTransport = serde_json::from_value(raw).unwrap();
    assert_eq!(transport, super::AdapterTransport::LegacyUnsupported);
}

#[test]
fn adapters_config_persists_and_loads_with_native_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let default_cfg = store.load_adapters_config().unwrap();
    assert_eq!(default_cfg.memory.len(), 1);
    assert_eq!(default_cfg.memory[0].preset, "native");
    assert_eq!(default_cfg.mailbox.len(), 1);
    assert_eq!(default_cfg.mailbox[0].preset, "native");

    let mut updated = default_cfg;
    let mut magpie = build_memory_config("magpie-memory", Some("magpie-memory")).unwrap();
    magpie.primary_write = true;
    updated.upsert_memory(magpie);
    updated.upsert_mailbox(build_mailbox_config("magpie-mailbox", Some("magpie-mailbox")).unwrap());
    store.save_adapters_config(&updated).unwrap();

    let reloaded = store.load_adapters_config().unwrap();
    assert_eq!(reloaded.memory.len(), 2);
    assert_eq!(reloaded.mailbox.len(), 2);
    assert_eq!(
        reloaded.primary_memory_writer().map(|m| m.id.as_str()),
        Some("magpie-memory")
    );
}

#[test]
fn template_rendering_preserves_types_drops_nulls_and_interpolates_strings() {
    let template = json!({
        "query": "{{query}}",
        "limit": "{{limit}}",
        "optional": "{{missing}}",
        "banner": "[{{channel}}] {{from}}: {{text}}"
    });
    let mut vars: HashMap<&str, Value> = HashMap::new();
    vars.insert("query", json!("worktree"));
    vars.insert("limit", json!(20));
    vars.insert("channel", json!("verve-workspaces"));
    vars.insert("from", json!("codex"));
    vars.insert("text", json!("done"));

    let rendered = render_template(&template, &vars);
    assert_eq!(rendered["query"], "worktree");
    assert_eq!(rendered["limit"], 20);
    assert!(rendered.get("optional").is_none());
    assert_eq!(rendered["banner"], "[verve-workspaces] codex: done");
}

#[test]
fn parses_real_magpie_memory_and_mailbox_text_and_json_formats() {
    let mem_cfg = build_memory_config("magpie-memory", None).unwrap();
    let magpie_mem_payload = json!({
        "content": [{
            "type": "text",
            "text": "[m_0e0aa3d4849a] fact, this project (nas.taila4c97f.ts.net/boninall/Rebon), #rebon #handoff, 2026-12-25T14:19+08:00: Use GROUP.md and handoffs/*.md. (why: user approved)\n[m_8ec93b359142] rule, everywhere, #git #worktree, 2026-12-25T11:52+08:00: Always place worktrees in .rebon/worktrees/.\n(looked in: everywhere)"
        }]
    });
    let parsed = parse_memory_response(&magpie_mem_payload, &mem_cfg);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "m_0e0aa3d4849a");
    assert_eq!(parsed[0].kind, MemoryKind::Fact);
    assert_eq!(parsed[0].scope, MemoryScope::Project);
    assert_eq!(parsed[0].tags, vec!["rebon", "handoff"]);
    assert_eq!(parsed[0].text, "Use GROUP.md and handoffs/*.md.");
    assert_eq!(parsed[0].why.as_deref(), Some("user approved"));
    assert_eq!(parsed[1].scope, MemoryScope::Global);
    assert_eq!(parsed[1].kind, MemoryKind::Rule);

    // Custom MCP JSON items format.
    let custom_cfg = build_memory_config("custom-mcp-memory", None).unwrap();
    let graph_payload = json!({
        "entities": [{
            "name": "RebonRouter",
            "entityType": "architecture",
            "observations": ["Fail-closed confirmation", "Watches external WT tabs"]
        }]
    });
    let graph_items = parse_memory_response(&graph_payload, &custom_cfg);
    assert_eq!(graph_items.len(), 1);
    assert!(graph_items[0].text.contains("RebonRouter"));
    assert!(graph_items[0].text.contains("Fail-closed confirmation"));

    // Magpie Mailbox real `list_channels` + `read` formats.
    let mb_cfg = build_mailbox_config("magpie-mailbox", None).unwrap();
    let channels_payload = json!({
        "content": [{
            "type": "text",
            "text": "verve-workspaces: 304 messages, last 304 by 右键菜单 (codex) at 2026-12-27T23:35+08:00\nverve-obsidian-scroll: 54 messages, last 54 by 崩溃主线 (antigravity-client) at 2026-12-27T15:32+08:00"
        }]
    });
    let channels = parse_mailbox_channels_response(&channels_payload, &mb_cfg);
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0].name, "verve-workspaces");
    assert_eq!(channels[0].message_count, 304);
    assert_eq!(channels[0].last_seq, Some(304));
    assert_eq!(channels[0].last_author.as_deref(), Some("右键菜单"));
    assert_eq!(channels[0].last_agent.as_deref(), Some("codex"));

    let read_payload = json!({
        "content": [{
            "type": "text",
            "text": "#303 [2026-12-27T23:30+08:00] planner (antigravity-client): Kick off menu polish\n#304 [2026-12-27T23:35+08:00] 右键菜单 (codex) (reply to #303): Fixed context menu hit testing\nnext: 304"
        }]
    });
    let messages = parse_mailbox_messages_response(&read_payload, "verve-workspaces", &mb_cfg);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].seq, 303);
    assert_eq!(messages[1].seq, 304);
    assert_eq!(messages[1].reply_to.as_deref(), Some("303"));
    assert_eq!(messages[1].agent.as_deref(), Some("codex"));
}

#[test]
fn local_drivers_support_native_vault_instructions_and_filesystem_bus() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path().join("groups"));

    // 1. Native global memory CRUD
    let native = build_memory_config("native", None).unwrap();
    let saved = save_local_memory(
        &store,
        &native,
        &MemoryWrite {
            scope: MemoryScope::Global,
            kind: MemoryKind::Rule,
            text: "Never bypass Cargo lock rules".into(),
            tags: vec!["rust".into(), "cargo".into()],
            why: Some("shared target junction".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let found = search_local_memory(
        &store,
        &native,
        &MemoryQuery {
            query: Some("Cargo".into()),
            tags: vec!["rust".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, saved.id);
    assert!(forget_local_memory(&store, &native, &saved.id, None).unwrap());
    let after = search_local_memory(&store, &native, &MemoryQuery::default()).unwrap();
    assert!(after.is_empty());

    // 2. Markdown Vault write + search
    let vault_dir = dir.path().join("vault");
    let vault = build_memory_config("markdown-vault", Some(&vault_dir.to_string_lossy())).unwrap();
    save_local_memory(
        &store,
        &vault,
        &MemoryWrite {
            id: Some("handoff-guide".into()),
            scope: MemoryScope::Project,
            kind: MemoryKind::Procedure,
            text: "Always review worktree diffs before merge".into(),
            tags: vec!["review".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let vault_hits = search_local_memory(
        &store,
        &vault,
        &MemoryQuery {
            query: Some("worktree".into()),
            tags: vec!["review".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(vault_hits.len(), 1);

    // 3. Project instructions aggregator
    let proj_dir = dir.path().join("project");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(proj_dir.join("REBON.md"), "Keep functions under 300 lines.").unwrap();
    let inst =
        build_memory_config("project-instructions", Some(&proj_dir.to_string_lossy())).unwrap();
    let inst_hits = search_local_memory(
        &store,
        &inst,
        &MemoryQuery {
            query: Some("300 lines".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(inst_hits.len(), 1);
    assert!(inst_hits[0].read_only);

    // 4. Filesystem JSONL bus + oversized message auto-handoff spill
    let bus_dir = dir.path().join("bus");
    let bus = build_mailbox_config("filesystem-bus", Some(&bus_dir.to_string_lossy())).unwrap();
    let short = post_fs_bus_channel(
        &bus,
        &MailboxPost {
            channel: "sync-main".into(),
            text: "ready for review".into(),
            from: "codex".into(),
            agent: Some("codex".into()),
            role: Some("implementer".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(short.seq, 1);
    assert!(short.handoff_path.is_none());

    let long_body = "detailed analysis ".repeat(80);
    let long = post_fs_bus_channel(
        &bus,
        &MailboxPost {
            channel: "sync-main".into(),
            text: long_body,
            from: "agy".into(),
            agent: Some("antigravity".into()),
            reply_to: Some("1".into()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    assert_eq!(long.seq, 2);
    assert!(long
        .handoff_path
        .as_deref()
        .is_some_and(|p| std::path::Path::new(p).is_file()));

    let channels = list_fs_bus_channels(&bus, None).unwrap();
    assert_eq!(channels.len(), 1);
    assert_eq!(channels[0].message_count, 2);
    let delta = read_fs_bus_channel(&bus, "sync-main", 1, 20, None).unwrap();
    assert_eq!(delta.len(), 1);
    assert_eq!(delta[0].seq, 2);
}

#[test]
fn discovery_detects_known_mcp_servers_and_skips_existing() {
    let mut cfg = CollaborationAdaptersConfig::default();
    let discovered = discover_from_mcp_servers(
        &[
            "magpie-memory",
            "magpie-mailbox",
            "unrelated-server",
        ],
        &cfg,
    );
    assert_eq!(discovered.memory.len(), 1);
    assert_eq!(discovered.mailbox.len(), 1);

    for item in discovered.memory {
        cfg.upsert_memory(item);
    }
    for item in discovered.mailbox {
        cfg.upsert_mailbox(item);
    }
    let second = discover_from_mcp_servers(&["magpie-memory", "magpie-mailbox"], &cfg);
    assert!(second.is_empty());
}
