//! Unified bridge between `rebon-plugin-memory` (`SaveMemory`, `ReadMemory`,
//! background auto-capture, and startup memory prompt injection) and
//! `rebon-group`'s independent Memory Vault (Obsidian-native backend).
//!
//! Guarantees a single source of truth across both the built-in Rebon engine
//! tools and the cross-agent MCP memory tools (`memory_search` / `memory_save`):
//! - Every `SaveMemory` upsert/delete (including background `MemoryCapture`)
//!   mirrors deterministically into the Rebon Memory Vault / Obsidian Vault.
//! - If a session is running inside an agent group (`REBON_GROUP_ID`), repo
//!   writes automatically isolate into that group's vault namespace unless
//!   outside a group (where they land in project `Team/`).
//! - `ReadMemory` and startup memory prompt loading seamlessly surface entries
//!   written via MCP, Daily Auto-Memory, or edited directly inside Obsidian.

use std::path::Path;

use rebon_group::adapters::{MemoryKind, MemoryScope as VaultScope};
use rebon_group::memory_vault::{
    forget_vault_memory, save_vault_memory, search_vault, VaultSaveRequest, VaultSearchQuery,
};
use rebon_group::{default_root, GroupStore};
use rebon_session::memory_paths::MemoryScope;

use crate::memory::save::{MemoryContentType, MemorySource};

const MIRROR_ID_PREFIX: &str = "pm_";
const MAX_VAULT_SUPPLEMENT_ITEMS: usize = 20;

fn vault_store() -> Option<GroupStore> {
    let config_home = rebon_session::config_home_with_env(|name| std::env::var_os(name))?;
    Some(GroupStore::new(default_root(&config_home)))
}

fn active_group_binding(store: &GroupStore) -> Option<(String, String)> {
    let group_id = std::env::var("REBON_GROUP_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let group_name = store
        .load(&group_id)
        .map(|g| g.name)
        .unwrap_or_else(|_| group_id.clone());
    Some((group_id, group_name))
}

/// Deterministic vault record id for a `SaveMemory` file so updates modify in
/// place and deletes retire the exact mirrored record.
pub(crate) fn vault_record_id(scope: MemoryScope, file_name: &str) -> String {
    let scope_tag = match scope {
        MemoryScope::User => "user",
        MemoryScope::Repo => "repo",
    };
    let stem = file_name
        .strip_suffix(".md")
        .unwrap_or(file_name)
        .trim()
        .to_ascii_lowercase();
    let slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let clean = slug.trim_matches('-');
    format!(
        "{MIRROR_ID_PREFIX}{scope_tag}_{}",
        if clean.is_empty() { "note" } else { clean }
    )
}

fn map_kind(memory_type: MemoryContentType) -> MemoryKind {
    match memory_type {
        MemoryContentType::User => MemoryKind::Profile,
        MemoryContentType::Feedback => MemoryKind::Rule,
        MemoryContentType::Project => MemoryKind::Fact,
        MemoryContentType::Reference => MemoryKind::Reference,
    }
}

/// Mirrors a `SaveMemory` upsert into the unified Rebon Memory Vault (or
/// user-configured Obsidian Vault). Best-effort so legacy file writes never
/// fail if the vault root is temporarily unavailable.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_upsert_to_vault(
    cwd: Option<&str>,
    scope: MemoryScope,
    memory_type: MemoryContentType,
    title: &str,
    description: &str,
    content: &str,
    source: Option<MemorySource>,
    reason: Option<&str>,
    file_name: &str,
) {
    let Some(store) = vault_store() else {
        return;
    };
    let (vault_scope, group_id, group_name) = match scope {
        MemoryScope::User => (VaultScope::Global, None, None),
        MemoryScope::Repo => {
            if let Some((gid, gname)) = active_group_binding(&store) {
                (VaultScope::Room, Some(gid), Some(gname))
            } else {
                (VaultScope::Project, None, None)
            }
        }
    };

    let body = content.trim();
    let title_trimmed = title.trim();
    let text = if body.to_lowercase().starts_with(&title_trimmed.to_lowercase()) {
        body.to_string()
    } else if title_trimmed.is_empty() {
        body.to_string()
    } else {
        format!("{title_trimmed}: {body}")
    };

    let mut tags = vec![memory_type.as_str().to_string()];
    if let Some(src) = source {
        tags.push(src.as_str().to_string());
    }
    if let Some(gid) = &group_id {
        tags.push(format!("group:{gid}"));
    }

    let why = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let d = description.trim();
            (!d.is_empty()).then_some(d)
        })
        .map(str::to_string);

    let req = VaultSaveRequest {
        id: Some(vault_record_id(scope, file_name)),
        scope: vault_scope,
        kind: map_kind(memory_type),
        text,
        tags,
        why,
        project: (scope == MemoryScope::Repo)
            .then(|| cwd.map(str::to_string))
            .flatten(),
        group_id,
        group_name,
        author: Some("rebon".to_string()),
        agent: Some("rebon".to_string()),
        ..Default::default()
    };
    let _ = save_vault_memory(&store, req);
}

/// Retires the mirrored record in Rebon's Memory Vault when `SaveMemory`
/// deletes a memory file.
pub(crate) fn sync_delete_from_vault(
    cwd: Option<&str>,
    scope: MemoryScope,
    file_name: &str,
    reason: Option<&str>,
) {
    let Some(store) = vault_store() else {
        return;
    };
    let id = vault_record_id(scope, file_name);
    let caller_group = active_group_binding(&store).map(|(gid, _)| gid);
    let project = (scope == MemoryScope::Repo).then_some(cwd).flatten();
    let _ = forget_vault_memory(&store, project, caller_group.as_deref(), &id, reason);
}

/// Returns a compact Markdown supplement listing active entries in Rebon's
/// Memory Vault (including Obsidian notes, MCP `memory_save`, and Daily
/// Auto-Memory) that are not already mirrored from `SaveMemory` (`pm_*`).
///
/// Returns `None` when the vault has no additional entries, preserving exact
/// legacy output when the vault is empty.
pub(crate) fn vault_index_supplement(scope: MemoryScope, cwd: Option<&str>) -> Option<String> {
    let store = vault_store()?;
    let active_group = if scope == MemoryScope::Repo {
        active_group_binding(&store).map(|(gid, _)| gid)
    } else {
        None
    };

    let query = match scope {
        MemoryScope::User => VaultSearchQuery {
            scope: Some(VaultScope::Global),
            include_global: true,
            include_project: false,
            include_daily: false,
            limit: MAX_VAULT_SUPPLEMENT_ITEMS + 10,
            ..Default::default()
        },
        MemoryScope::Repo => {
            let project = cwd?.to_string();
            VaultSearchQuery {
                project: Some(project),
                group_id: active_group,
                include_project: true,
                include_global: false,
                include_daily: true,
                limit: MAX_VAULT_SUPPLEMENT_ITEMS + 10,
                ..Default::default()
            }
        }
    };

    let hits = search_vault(&store, &query).ok()?;
    let mut lines = Vec::new();
    for hit in hits {
        if hit.record.id.starts_with(MIRROR_ID_PREFIX) {
            continue;
        }
        let first_line = hit
            .record
            .text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        if first_line.is_empty() {
            continue;
        }
        let preview: String = first_line.chars().take(180).collect();
        let file_hint = Path::new(&hit.record.file_path)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(hit.record.id.as_str());
        lines.push(format!(
            "- [{file_hint}] ({}/{}) {preview}",
            hit.layer,
            hit.record.kind.as_str()
        ));
        if lines.len() >= MAX_VAULT_SUPPLEMENT_ITEMS {
            break;
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("### Rebon Memory Vault\n{}", lines.join("\n")))
}

/// Fallback reader for `ReadMemory` when a requested `.md` file lives in the
/// Rebon Memory Vault / Obsidian Vault rather than the legacy flat memory dir.
pub(crate) fn vault_read_fallback(
    scope: MemoryScope,
    cwd: Option<&str>,
    file_name: &str,
) -> Option<(String, String)> {
    let store = vault_store()?;
    let active_group = if scope == MemoryScope::Repo {
        active_group_binding(&store).map(|(gid, _)| gid)
    } else {
        None
    };
    let query = VaultSearchQuery {
        project: (scope == MemoryScope::Repo)
            .then(|| cwd.map(str::to_string))
            .flatten(),
        group_id: active_group,
        include_project: scope == MemoryScope::Repo,
        include_global: scope == MemoryScope::User,
        include_daily: scope == MemoryScope::Repo,
        limit: 100,
        ..Default::default()
    };
    let hits = search_vault(&store, &query).ok()?;
    let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
    for hit in hits {
        let path_match = Path::new(&hit.record.file_path)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(file_name));
        let id_match = hit.record.id.eq_ignore_ascii_case(stem)
            || hit.record.id.eq_ignore_ascii_case(file_name);
        if path_match || id_match {
            if !hit.record.file_path.is_empty() {
                if let Ok(raw) = std::fs::read_to_string(&hit.record.file_path) {
                    return Some((hit.record.file_path, raw));
                }
            }
            return Some((hit.record.id, hit.record.text));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::save::{save_memory, SaveMemoryAction, SaveMemoryRequest};
    use crate::memory::test_env::env_test_lock;
    use rebon_group::memory_vault::MemoryVaultConfig;

    #[test]
    fn save_memory_mirrors_upsert_and_delete_into_rebon_memory_vault() {
        let _lock = env_test_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let temp = tempfile::tempdir().unwrap();
        let config_dir = temp.path().join(".rebon-home");
        let project = temp.path().join("repo-a");
        let obsidian = temp.path().join("obsidian-vault");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&obsidian).unwrap();

        let prev_cfg = std::env::var_os("REBON_CONFIG_DIR");
        let prev_gid = std::env::var_os("REBON_GROUP_ID");
        std::env::set_var("REBON_CONFIG_DIR", &config_dir);
        std::env::remove_var("REBON_GROUP_ID");

        // Point Rebon's independent vault at a custom Obsidian Vault directory.
        let store = GroupStore::new(default_root(&config_dir));
        let mut cfg = MemoryVaultConfig::default();
        cfg.default_root = Some(obsidian.to_string_lossy().into_owned());
        store.save_memory_vault_config(&cfg).unwrap();

        let project_str = project.to_string_lossy().into_owned();
        let saved = save_memory(
            Some(&project_str),
            SaveMemoryRequest {
                action: SaveMemoryAction::Upsert,
                scope: MemoryScope::Repo,
                memory_type: Some(MemoryContentType::Project),
                title: Some("Build target drive".into()),
                description: Some("Always redirect target dir to E:".into()),
                content: Some("Pass --target-dir E:/cargo-target on Windows.".into()),
                source: Some(MemorySource::ExplicitUserRequest),
                reason: Some("F drive is full".into()),
                dedupe_key: None,
                target_file: None,
            },
        )
        .unwrap();

        // Search through the unified Rebon Memory Vault (Obsidian backend).
        let hits = search_vault(
            &store,
            &VaultSearchQuery {
                query: Some("cargo-target".into()),
                project: Some(project_str.clone()),
                include_project: true,
                include_global: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].record.text.contains("E:/cargo-target"));
        assert!(Path::new(&hits[0].record.file_path).starts_with(&obsidian));

        // Delete mirrors as soft-retire in the vault too.
        let file_name = saved
            .memory_path
            .as_ref()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        save_memory(
            Some(&project_str),
            SaveMemoryRequest {
                action: SaveMemoryAction::Delete,
                scope: MemoryScope::Repo,
                memory_type: None,
                title: None,
                description: None,
                content: None,
                source: Some(MemorySource::ForgetRequest),
                reason: Some("no longer needed".into()),
                dedupe_key: None,
                target_file: Some(file_name),
            },
        )
        .unwrap();

        let after_delete = search_vault(
            &store,
            &VaultSearchQuery {
                query: Some("cargo-target".into()),
                project: Some(project_str.clone()),
                include_project: true,
                include_global: true,
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(after_delete.is_empty());

        // Entries written directly via MCP / Vault surface in `vault_index_supplement`.
        save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: VaultScope::Project,
                kind: MemoryKind::Rule,
                text: "Prefer Obsidian wikilinks for architecture notes.".into(),
                project: Some(project_str.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let supplement = vault_index_supplement(MemoryScope::Repo, Some(&project_str))
            .expect("vault supplement");
        assert!(supplement.contains("Obsidian wikilinks"));

        match prev_cfg {
            Some(v) => std::env::set_var("REBON_CONFIG_DIR", v),
            None => std::env::remove_var("REBON_CONFIG_DIR"),
        }
        match prev_gid {
            Some(v) => std::env::set_var("REBON_GROUP_ID", v),
            None => std::env::remove_var("REBON_GROUP_ID"),
        }
    }
}
