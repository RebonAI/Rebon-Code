//! Rebon independent deep memory vault with native Obsidian Vault compatibility
//! and Magpie-compatible semantics.
//!
//! Directory layout under each project's resolved vault root (default
//! `<config_home>/memory/Projects/<project-slug>/`, or a user-configured
//! Obsidian Vault directory / per-project override):
//!
//! ```text
//! <VaultRoot>/
//! ├── INDEX.md                     # Obsidian-friendly MOC entrypoint
//! ├── Team/
//! │   ├── MEMORY.md                # Team / project-wide shared memory index
//! │   └── items/m_<id>.md          # Durable team facts, rules, architecture
//! ├── Groups/
//! │   └── <group-slug>/
//! │       ├── MEMORY.md            # Per-group isolated memory index
//! │       └── items/m_<id>.md      # Strictly isolated group memories (default write target)
//! ├── Topics/
//! │   └── <topic-slug>.md          # Tag/entity topic cards with [[wikilinks]]
//! ├── Daily/
//! │   └── YYYY-MM-DD.md            # Daily auto-memory digest notes (Obsidian Daily Notes)
//! └── .rebon-memory/               # Hidden metadata (ignored by Obsidian)
//!     ├── records.json             # Structured index + access counts + revision chain
//!     ├── candidates.json          # Pending team-memory promotion candidates
//!     ├── daily_cursor.json        # Incremental daily auto-memory cursor
//!     └── lock                     # fs2 exclusive file lock
//! ```
//!
//! Global memories live alongside projects under `<GlobalRoot>/Global/`.
//!
//! Core guarantees:
//! 1. **Strict per-group isolation**: memories saved inside a group default to
//!    `scope = room` (`Groups/<group>/`) and never leak into other groups or
//!    external global Magpie stores.
//! 2. **Controlled team promotion**: explicit `scope = team/project` writes go
//!    to `Team/`; group items or daily digest extractions can be promoted to
//!    `Team/` cleanly with provenance links.
//! 3. **Obsidian native**: YAML frontmatter, `[[wikilinks]]`, `INDEX.md`,
//!    `Topics/`, and `Daily/YYYY-MM-DD.md` work out of the box inside Obsidian,
//!    and user-edited Markdown files inside the vault are picked up on search.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::adapters::{expand_user_path, MemoryKind, MemoryScope};
use crate::store::{now_ms, write_json, GroupStore};

const VAULT_CONFIG_FILE: &str = "memory_vault.json";
const VAULT_CONFIG_LOCK: &str = "memory_vault.lock";
const META_DIR: &str = ".rebon-memory";
const RECORDS_FILE: &str = "records.json";
const CANDIDATES_FILE: &str = "candidates.json";
const LOCK_FILE: &str = "lock";

/// Settings for the Daily Auto-Memory tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyMemoryConfig {
    /// Enable scheduled + catch-up daily memory consolidation.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// When `true`, high-confidence daily project facts are written directly to
    /// `Team/`. When `false` (default), they land in the pending candidate
    /// queue for one-click review/promotion.
    #[serde(default)]
    pub auto_promote_team: bool,
    /// Preferred local hour (0-23) to run the daily digest (default 23).
    #[serde(default = "default_daily_hour")]
    pub hour_local: u8,
    /// Minimum new activity entries required before invoking the provider.
    #[serde(default = "default_min_daily_items")]
    pub min_new_items: usize,
    /// Last calendar day (`YYYY-MM-DD`) consolidated globally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_date: Option<String>,
}

impl Default for DailyMemoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_promote_team: false,
            hour_local: default_daily_hour(),
            min_new_items: default_min_daily_items(),
            last_run_date: None,
        }
    }
}

/// Optional per-project override for the memory vault backend.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMemoryVaultConfig {
    /// Dedicated vault root for this project (e.g. an Obsidian Vault folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_root: Option<String>,
    /// Override Obsidian frontmatter + `[[wikilinks]]` formatting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obsidian_mode: Option<bool>,
    /// Override daily auto-memory enabled state for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_enabled: Option<bool>,
    /// Override automatic promotion of daily candidates into `Team/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_promote_team: Option<bool>,
}

/// Global configuration persisted at `<groups_root>/memory_vault.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryVaultConfig {
    /// Optional default vault root across all projects (blank = `<config_home>/memory`).
    /// Point this directly to an Obsidian Vault folder to make Obsidian the
    /// live backend for Rebon memories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_root: Option<String>,
    /// Emit Obsidian-native YAML frontmatter, `[[wikilinks]]`, `INDEX.md`, and
    /// `Topics/` cards (default `true`).
    #[serde(default = "default_true")]
    pub obsidian_mode: bool,
    /// Mirror `global` and `team/project` writes to an enabled external
    /// `magpie-memory` adapter while keeping `group` memories strictly local.
    #[serde(default = "default_true")]
    pub federate_external_magpie: bool,
    /// Daily Auto-Memory tool configuration.
    #[serde(default)]
    pub daily_memory: DailyMemoryConfig,
    /// Per-project overrides keyed by normalized project directory path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_overrides: BTreeMap<String, ProjectMemoryVaultConfig>,
}

impl Default for MemoryVaultConfig {
    fn default() -> Self {
        Self {
            default_root: None,
            obsidian_mode: true,
            federate_external_magpie: true,
            daily_memory: DailyMemoryConfig::default(),
            project_overrides: BTreeMap::new(),
        }
    }
}

/// Resolved effective settings and on-disk directories for a specific project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedVaultPaths {
    pub global_root: PathBuf,
    pub project_root: PathBuf,
    pub obsidian_mode: bool,
    pub federate_external_magpie: bool,
    pub daily_enabled: bool,
    pub auto_promote_team: bool,
    pub is_custom_backend: bool,
}

/// One durable structured memory record stored in the Rebon vault.
/// Superset of Magpie's memory schema (`kind`, `scope`, `text`, `tags`, `why`, `project`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultMemoryRecord {
    pub id: String,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default)]
    pub created_at_ms: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub access_count: u32,
    #[serde(default)]
    pub last_accessed_ms: u64,
    #[serde(default)]
    pub retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_reason: Option<String>,
    /// Absolute path to the rendered Markdown note on disk.
    #[serde(default)]
    pub file_path: String,
}

/// Request payload to save or revise a memory in the Rebon vault.
#[derive(Clone, Debug, Default)]
pub struct VaultSaveRequest {
    pub id: Option<String>,
    pub scope: MemoryScope,
    pub kind: MemoryKind,
    pub text: String,
    pub tags: Vec<String>,
    pub why: Option<String>,
    pub project: Option<String>,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    pub author: Option<String>,
    pub agent: Option<String>,
    pub supersedes: Option<String>,
    pub links: Vec<String>,
    pub evidence: Option<String>,
}

/// Query parameters for searching the Rebon memory vault.
#[derive(Clone, Debug, Default)]
pub struct VaultSearchQuery {
    pub query: Option<String>,
    pub kind: Option<MemoryKind>,
    pub scope: Option<MemoryScope>,
    pub tags: Vec<String>,
    pub project: Option<String>,
    pub group_id: Option<String>,
    pub include_project: bool,
    pub include_global: bool,
    pub include_daily: bool,
    pub include_retired: bool,
    pub limit: usize,
}

/// One ranked search hit returned by [`search_vault`].
#[derive(Clone, Debug, PartialEq)]
pub struct VaultSearchHit {
    pub record: VaultMemoryRecord,
    pub score: f64,
    /// `"group"`, `"team"`, `"global"`, `"daily"`, or `"obsidian"`.
    pub layer: String,
}

/// A candidate memory extracted by the Daily Auto-Memory tool awaiting user
/// review/promotion to `Team/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryCandidate {
    pub id: String,
    pub date: String,
    pub kind: MemoryKind,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_group: Option<String>,
    #[serde(default)]
    pub created_at_ms: u64,
}

/// Lightweight summary of a vault's contents for UI cards & `memory_context`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStats {
    pub project_root: String,
    pub global_root: String,
    pub obsidian_mode: bool,
    pub is_custom_backend: bool,
    pub group_count: usize,
    pub team_count: usize,
    pub global_count: usize,
    pub daily_count: usize,
    pub candidate_count: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordsFile {
    #[serde(default)]
    records: BTreeMap<String, VaultMemoryRecord>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidatesFile {
    #[serde(default)]
    candidates: Vec<MemoryCandidate>,
}

fn default_true() -> bool {
    true
}

fn default_daily_hour() -> u8 {
    23
}

fn default_min_daily_items() -> usize {
    2
}

/// Normalizes a project path into a stable lookup key across Windows/Unix.
pub fn normalize_project_key(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_end_matches('/');
    if cfg!(windows) {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_string()
    }
}

/// Produces a clean filesystem-safe slug for a project or group directory name.
pub fn safe_slug(raw: &str, fallback: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw);
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let short_hash = short_hex_hash(raw);
    if slug.is_empty() {
        format!("{fallback}-{short_hash}")
    } else if raw.contains('/') || raw.contains('\\') {
        format!("{slug}-{short_hash}")
    } else {
        slug
    }
}

fn short_hex_hash(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalize_project_key(raw).as_bytes());
    let digest = hasher.finalize();
    format!("{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2])
}

/// Converts a Unix timestamp (ms) into `YYYY-MM-DD` (UTC).
pub fn ymd_from_ms(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's civil-from-days algorithm (pure integer, zero deps).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

impl GroupStore {
    /// Reads `<groups_root>/memory_vault.json` (returns defaults when absent).
    pub fn memory_vault_config(&self) -> Result<MemoryVaultConfig> {
        let path = self.root().join(VAULT_CONFIG_FILE);
        if !path.is_file() {
            return Ok(MemoryVaultConfig::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let cfg: MemoryVaultConfig = serde_json::from_str(&text)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        Ok(cfg)
    }

    /// Persists `<groups_root>/memory_vault.json` atomically under a lock.
    pub fn save_memory_vault_config(&self, config: &MemoryVaultConfig) -> Result<()> {
        std::fs::create_dir_all(self.root())?;
        let lock_path = self.root().join(VAULT_CONFIG_LOCK);
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        lock.lock_exclusive()?;
        let res = write_json(&self.root().join(VAULT_CONFIG_FILE), config);
        let _ = lock.unlock();
        res
    }
}

/// Resolves the effective vault directories and behavior flags for `project_cwd`.
pub fn resolve_vault_paths(
    store: &GroupStore,
    config: &MemoryVaultConfig,
    project_cwd: Option<&str>,
) -> ResolvedVaultPaths {
    let default_base = store
        .root()
        .parent()
        .map(|p| p.join("memory"))
        .unwrap_or_else(|| store.root().join("memory"));

    let global_base = config
        .default_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| expand_user_path(raw, project_cwd.map(Path::new)))
        .unwrap_or_else(|| default_base.clone());
    let global_root = global_base.join("Global");

    let override_cfg = project_cwd.and_then(|cwd| {
        let key = normalize_project_key(cwd);
        config
            .project_overrides
            .iter()
            .find(|(k, _)| normalize_project_key(k) == key)
            .map(|(_, v)| v)
    });

    let custom_project_root = override_cfg
        .and_then(|ov| ov.vault_root.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| expand_user_path(raw, project_cwd.map(Path::new)));

    let is_custom_backend = custom_project_root.is_some()
        || config
            .default_root
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());

    let project_root = if let Some(custom) = custom_project_root {
        custom
    } else if let Some(cwd) = project_cwd.filter(|s| !s.trim().is_empty()) {
        global_base.join("Projects").join(safe_slug(cwd, "project"))
    } else {
        global_base.join("Projects").join("default")
    };

    let obsidian_mode = override_cfg
        .and_then(|ov| ov.obsidian_mode)
        .unwrap_or(config.obsidian_mode);
    let daily_enabled = override_cfg
        .and_then(|ov| ov.daily_enabled)
        .unwrap_or(config.daily_memory.enabled);
    let auto_promote_team = override_cfg
        .and_then(|ov| ov.auto_promote_team)
        .unwrap_or(config.daily_memory.auto_promote_team);

    ResolvedVaultPaths {
        global_root,
        project_root,
        obsidian_mode,
        federate_external_magpie: config.federate_external_magpie,
        daily_enabled,
        auto_promote_team,
        is_custom_backend,
    }
}

/// Saves or updates a memory inside the Rebon vault (creating Obsidian-friendly
/// Markdown notes, updating indexes/topics, and maintaining revision chains).
pub fn save_vault_memory(
    store: &GroupStore,
    req: VaultSaveRequest,
) -> Result<VaultMemoryRecord> {
    let text = req.text.trim();
    if text.is_empty() {
        bail!("memory text cannot be empty");
    }
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, req.project.as_deref());
    let target_root = if req.scope == MemoryScope::Global {
        resolved.global_root.clone()
    } else {
        resolved.project_root.clone()
    };

    with_vault_lock(&target_root, || {
        let mut index = load_records(&target_root)?;
        let now = now_ms();

        // Deduplicate / merge when saving the exact same active fact in the same scope/group.
        let target_id = if let Some(explicit) = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            explicit.to_string()
        } else if let Some(dup_id) = find_duplicate_id(&index, &req, text) {
            dup_id
        } else {
            generate_memory_id(text, now)
        };

        let mut record = index.records.get(&target_id).cloned().unwrap_or_default();
        let is_new = record.id.is_empty();
        record.id = target_id.clone();
        record.scope = req.scope;
        record.kind = req.kind;
        record.text = text.to_string();
        record.tags = merge_tags(&record.tags, &req.tags);
        if req.why.is_some() {
            record.why = req.why.clone();
        }
        if req.project.is_some() {
            record.project = req.project.clone();
        }
        if req.group_id.is_some() {
            record.group_id = req.group_id.clone();
        }
        if req.group_name.is_some() {
            record.group_name = req.group_name.clone();
        }
        if req.author.is_some() {
            record.author = req.author.clone();
        }
        if req.agent.is_some() {
            record.agent = req.agent.clone();
        }
        if req.supersedes.is_some() {
            record.supersedes = req.supersedes.clone();
        }
        record.links = merge_tags(&record.links, &req.links);
        if req.evidence.is_some() {
            record.evidence = req.evidence.clone();
        }
        if is_new || record.created_at_ms == 0 {
            record.created_at_ms = now;
        }
        record.updated_at_ms = now;
        record.retired = false;
        record.retired_reason = None;

        // Maintain supersedes revision chain.
        if let Some(old_id) = record.supersedes.clone() {
            if old_id != record.id {
                if let Some(old_rec) = index.records.get_mut(&old_id) {
                    old_rec.superseded_by = Some(record.id.clone());
                    old_rec.updated_at_ms = now;
                    let old_clone = old_rec.clone();
                    write_record_markdown(&target_root, &old_clone, resolved.obsidian_mode)?;
                }
            }
        }

        let note_path = write_record_markdown(&target_root, &record, resolved.obsidian_mode)?;
        record.file_path = note_path.display().to_string();
        index.records.insert(record.id.clone(), record.clone());
        save_records(&target_root, &index)?;

        rebuild_vault_views(&target_root, &index, resolved.obsidian_mode, req.scope == MemoryScope::Global)?;
        Ok(record)
    })
}

/// Retires (soft-forgets) a memory item while preserving audit provenance.
/// Refuses cross-group deletion of another group's isolated memory.
pub fn forget_vault_memory(
    store: &GroupStore,
    project_cwd: Option<&str>,
    caller_group_id: Option<&str>,
    id: &str,
    reason: Option<&str>,
) -> Result<bool> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, project_cwd);
    let id = id.trim();
    if id.is_empty() {
        return Ok(false);
    }

    for (root, is_global) in [(&resolved.project_root, false), (&resolved.global_root, true)] {
        if !root.exists() {
            continue;
        }
        let changed = with_vault_lock(root, || {
            let mut index = load_records(root)?;
            let Some(rec) = index.records.get_mut(id) else {
                return Ok(false);
            };
            if rec.scope == MemoryScope::Room {
                if let (Some(owner), Some(caller)) = (rec.group_id.as_deref(), caller_group_id) {
                    if owner != caller {
                        bail!("cannot forget memory `{id}` belonging to another group");
                    }
                }
            }
            if rec.retired {
                return Ok(false);
            }
            rec.retired = true;
            rec.retired_reason = reason.map(str::to_string);
            rec.updated_at_ms = now_ms();
            let rec_clone = rec.clone();
            write_record_markdown(root, &rec_clone, resolved.obsidian_mode)?;
            save_records(root, &index)?;
            rebuild_vault_views(root, &index, resolved.obsidian_mode, is_global)?;
            Ok(true)
        })?;
        if changed {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Promotes an isolated group memory into the project's shared `Team/` layer,
/// preserving provenance links back to the originating group.
pub fn promote_memory_to_team(
    store: &GroupStore,
    project_cwd: &str,
    record_id: &str,
) -> Result<VaultMemoryRecord> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, Some(project_cwd));
    let index = load_records(&resolved.project_root)?;
    let Some(src) = index.records.get(record_id).cloned() else {
        bail!("memory `{record_id}` not found in project vault");
    };
    let mut tags: Vec<String> = src
        .tags
        .iter()
        .filter(|t| !t.starts_with("group:"))
        .cloned()
        .collect();
    if !tags.iter().any(|t| t.eq_ignore_ascii_case("promoted")) {
        tags.push("promoted".to_string());
    }
    let mut links = src.links.clone();
    if let Some(g) = src.group_name.as_deref().or(src.group_id.as_deref()) {
        links.push(format!("Groups/{}/MEMORY", safe_slug(g, "group")));
    }
    let why = match (&src.why, &src.group_name) {
        (Some(w), Some(g)) => Some(format!("promoted from group {g}: {w}")),
        (None, Some(g)) => Some(format!("promoted from group {g}")),
        (Some(w), None) => Some(w.clone()),
        (None, None) => Some("promoted to team memory".to_string()),
    };
    save_vault_memory(
        store,
        VaultSaveRequest {
            id: None,
            scope: MemoryScope::Project,
            kind: src.kind,
            text: src.text,
            tags,
            why,
            project: Some(project_cwd.to_string()),
            group_id: None,
            group_name: None,
            author: src.author,
            agent: src.agent,
            supersedes: None,
            links,
            evidence: Some(src.id),
        },
    )
}

/// Searches the Rebon vault across permitted scopes with multi-factor ranking
/// (BM25-like term frequency + tag match + scope priority + recency + access)
/// while strictly isolating other groups' memories.
pub fn search_vault(store: &GroupStore, query: &VaultSearchQuery) -> Result<Vec<VaultSearchHit>> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, query.project.as_deref());
    let limit = if query.limit == 0 { 40 } else { query.limit.min(200) };

    let mut pool: Vec<(VaultMemoryRecord, String)> = Vec::new();
    let mut tracked_paths: HashSet<String> = HashSet::new();

    // 1. Project vault records (strictly isolating other groups).
    if resolved.project_root.exists() {
        let index = load_records(&resolved.project_root).unwrap_or_default();
        for rec in index.records.into_values() {
            if !rec.file_path.is_empty() {
                tracked_paths.insert(normalize_project_key(&rec.file_path));
            }
            if !record_visible(&rec, query) {
                continue;
            }
            let layer = match rec.scope {
                MemoryScope::Room | MemoryScope::Agent => "group",
                MemoryScope::Project => "team",
                MemoryScope::Global => "global",
            };
            pool.push((rec, layer.to_string()));
        }

        // 2. Pick up user-authored / user-edited Markdown notes inside allowed
        //    Obsidian directories (`Team/`, `Groups/<this-group>/`, `Daily/`, `Topics/`).
        collect_external_vault_notes(&resolved.project_root, query, &tracked_paths, &mut pool);
    }

    // 3. Global vault records.
    if query.include_global && query.scope.is_none_or(|s| s == MemoryScope::Global) && resolved.global_root.exists() {
        let index = load_records(&resolved.global_root).unwrap_or_default();
        for rec in index.records.into_values() {
            if rec.retired && !query.include_retired {
                continue;
            }
            if rec.superseded_by.is_some() && !query.include_retired {
                continue;
            }
            if query.kind.is_some_and(|k| rec.kind != k) {
                continue;
            }
            if !matches_required_tags(&rec.tags, &query.tags) {
                continue;
            }
            pool.push((rec, "global".to_string()));
        }
    }

    let now = now_ms();
    let query_text = query
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query_tokens = query_text.map(tokenize).unwrap_or_default();
    let query_lower = query_text.map(|q| q.to_lowercase());

    let mut hits: Vec<VaultSearchHit> = Vec::new();
    for (rec, layer) in pool {
        let score = score_record(
            &rec,
            &layer,
            query_lower.as_deref(),
            &query_tokens,
            now,
        );
        if query_text.is_some() && score <= 0.0 {
            continue;
        }
        hits.push(VaultSearchHit {
            record: rec,
            score,
            layer,
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.record.updated_at_ms.cmp(&a.record.updated_at_ms))
    });
    hits.truncate(limit);
    Ok(hits)
}

/// Computes lightweight counts for the UI & `memory_context`.
pub fn vault_stats(
    store: &GroupStore,
    project_cwd: Option<&str>,
    group_id: Option<&str>,
) -> VaultStats {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, project_cwd);
    let project_index = load_records(&resolved.project_root).unwrap_or_default();
    let global_index = load_records(&resolved.global_root).unwrap_or_default();

    let mut group_count = 0usize;
    let mut team_count = 0usize;
    for rec in project_index.records.values() {
        if rec.retired || rec.superseded_by.is_some() {
            continue;
        }
        match rec.scope {
            MemoryScope::Room => {
                if group_id.is_none_or(|gid| rec.group_id.as_deref() == Some(gid)) {
                    group_count += 1;
                }
            }
            MemoryScope::Project => team_count += 1,
            _ => {}
        }
    }
    let global_count = global_index
        .records
        .values()
        .filter(|r| !r.retired && r.superseded_by.is_none())
        .count();
    let daily_count = list_daily_note_dates(&resolved.project_root).len();
    let candidate_count = list_candidates(store, project_cwd).unwrap_or_default().len();

    VaultStats {
        project_root: resolved.project_root.display().to_string(),
        global_root: resolved.global_root.display().to_string(),
        obsidian_mode: resolved.obsidian_mode,
        is_custom_backend: resolved.is_custom_backend,
        group_count,
        team_count,
        global_count,
        daily_count,
        candidate_count,
    }
}

/// Lists all daily digest dates (`YYYY-MM-DD`, newest first) under `Daily/`.
pub fn list_daily_note_dates(project_root: &Path) -> Vec<String> {
    let dir = project_root.join("Daily");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut dates: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".md").map(str::to_string)
        })
        .collect();
    dates.sort();
    dates.reverse();
    dates
}

/// Lists pending team-memory promotion candidates for `project_cwd`.
pub fn list_candidates(
    store: &GroupStore,
    project_cwd: Option<&str>,
) -> Result<Vec<MemoryCandidate>> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, project_cwd);
    let path = resolved.project_root.join(META_DIR).join(CANDIDATES_FILE);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)?;
    let file: CandidatesFile = serde_json::from_str(&text).unwrap_or_default();
    Ok(file.candidates)
}

/// Appends new deduplicated team-memory promotion candidates for `project_cwd`.
pub fn add_candidates(
    store: &GroupStore,
    project_cwd: &str,
    new_items: Vec<MemoryCandidate>,
) -> Result<usize> {
    if new_items.is_empty() {
        return Ok(0);
    }
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, Some(project_cwd));
    with_vault_lock(&resolved.project_root, || {
        let meta = resolved.project_root.join(META_DIR);
        std::fs::create_dir_all(&meta)?;
        let path = meta.join(CANDIDATES_FILE);
        let mut file: CandidatesFile = if path.is_file() {
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
                .unwrap_or_default()
        } else {
            CandidatesFile::default()
        };
        let mut seen: HashSet<String> = file
            .candidates
            .iter()
            .map(|c| c.text.trim().to_lowercase())
            .collect();
        let mut added = 0usize;
        for item in new_items {
            let key = item.text.trim().to_lowercase();
            if !key.is_empty() && seen.insert(key) {
                file.candidates.push(item);
                added += 1;
            }
        }
        write_json(&path, &file)?;
        Ok(added)
    })
}

/// Accepts a pending candidate, promoting it into `Team/` and removing it from
/// the queue.
pub fn accept_candidate(
    store: &GroupStore,
    project_cwd: &str,
    candidate_id: &str,
) -> Result<Option<VaultMemoryRecord>> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, Some(project_cwd));
    let popped = with_vault_lock(&resolved.project_root, || {
        let path = resolved.project_root.join(META_DIR).join(CANDIDATES_FILE);
        if !path.is_file() {
            return Ok(None);
        }
        let mut file: CandidatesFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
                .unwrap_or_default();
        let pos = file.candidates.iter().position(|c| c.id == candidate_id);
        let removed = pos.map(|idx| file.candidates.remove(idx));
        if removed.is_some() {
            write_json(&path, &file)?;
        }
        Ok(removed)
    })?;
    let Some(cand) = popped else {
        return Ok(None);
    };
    let saved = save_vault_memory(
        store,
        VaultSaveRequest {
            id: None,
            scope: MemoryScope::Project,
            kind: cand.kind,
            text: cand.text,
            tags: cand.tags,
            why: cand
                .why
                .or_else(|| Some(format!("promoted from daily memory {}", cand.date))),
            project: Some(project_cwd.to_string()),
            group_id: None,
            group_name: None,
            author: Some("daily-memory".to_string()),
            agent: Some("rebon".to_string()),
            supersedes: None,
            links: vec![format!("Daily/{}", cand.date)],
            evidence: cand.source_group,
        },
    )?;
    Ok(Some(saved))
}

/// Dismisses a pending candidate without saving it to `Team/`.
pub fn dismiss_candidate(
    store: &GroupStore,
    project_cwd: &str,
    candidate_id: &str,
) -> Result<bool> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, Some(project_cwd));
    with_vault_lock(&resolved.project_root, || {
        let path = resolved.project_root.join(META_DIR).join(CANDIDATES_FILE);
        if !path.is_file() {
            return Ok(false);
        }
        let mut file: CandidatesFile =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default())
                .unwrap_or_default();
        let before = file.candidates.len();
        file.candidates.retain(|c| c.id != candidate_id);
        if file.candidates.len() != before {
            write_json(&path, &file)?;
            return Ok(true);
        }
        Ok(false)
    })
}

/// Rebuilds `INDEX.md` and `Topics/` after a daily note is written.
pub fn refresh_vault_index(store: &GroupStore, project_cwd: &str) -> Result<()> {
    let config = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &config, Some(project_cwd));
    with_vault_lock(&resolved.project_root, || {
        let index = load_records(&resolved.project_root)?;
        rebuild_vault_views(&resolved.project_root, &index, resolved.obsidian_mode, false)
    })
}

// ---------------------------------------------------------------------------
// Internal storage, Markdown rendering & ranking
// ---------------------------------------------------------------------------

fn with_vault_lock<T>(root: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let meta = root.join(META_DIR);
    std::fs::create_dir_all(&meta)?;
    let lock_path = meta.join(LOCK_FILE);
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock.lock_exclusive()?;
    let result = f();
    let _ = lock.unlock();
    result
}

fn load_records(root: &Path) -> Result<RecordsFile> {
    let path = root.join(META_DIR).join(RECORDS_FILE);
    if !path.is_file() {
        return Ok(RecordsFile::default());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    Ok(serde_json::from_str(&text).unwrap_or_default())
}

fn save_records(root: &Path, file: &RecordsFile) -> Result<()> {
    let meta = root.join(META_DIR);
    std::fs::create_dir_all(&meta)?;
    write_json(&meta.join(RECORDS_FILE), file)
}

fn generate_memory_id(text: &str, now: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hasher.update(now.to_le_bytes());
    let d = hasher.finalize();
    format!(
        "m_{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        d[0], d[1], d[2], d[3], d[4], d[5]
    )
}

fn find_duplicate_id(index: &RecordsFile, req: &VaultSaveRequest, text: &str) -> Option<String> {
    let norm = text.trim().to_lowercase();
    index.records.values().find_map(|rec| {
        if rec.retired || rec.superseded_by.is_some() {
            return None;
        }
        if rec.scope != req.scope || rec.group_id != req.group_id {
            return None;
        }
        (rec.text.trim().to_lowercase() == norm).then(|| rec.id.clone())
    })
}

fn merge_tags(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in existing.iter().chain(incoming.iter()) {
        let tag = raw.trim().trim_start_matches('#');
        if tag.is_empty() {
            continue;
        }
        let lower = tag.to_lowercase();
        if seen.insert(lower) {
            out.push(tag.to_string());
        }
    }
    out
}

fn record_note_path(root: &Path, rec: &VaultMemoryRecord) -> PathBuf {
    match rec.scope {
        MemoryScope::Global => root.join("items").join(format!("{}.md", rec.id)),
        MemoryScope::Project => root.join("Team").join("items").join(format!("{}.md", rec.id)),
        MemoryScope::Room | MemoryScope::Agent => {
            let folder = rec
                .group_id
                .as_deref()
                .map(|id| safe_slug(id, "group"))
                .unwrap_or_else(|| "default".to_string());
            root.join("Groups")
                .join(folder)
                .join("items")
                .join(format!("{}.md", rec.id))
        }
    }
}

fn write_record_markdown(
    root: &Path,
    rec: &VaultMemoryRecord,
    obsidian_mode: bool,
) -> Result<PathBuf> {
    let path = record_note_path(root, rec);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut doc = String::new();
    doc.push_str("---\n");
    doc.push_str(&format!("id: {}\n", rec.id));
    doc.push_str(&format!("kind: {}\n", rec.kind.as_str()));
    doc.push_str(&format!(
        "scope: {}\n",
        if rec.scope == MemoryScope::Project {
            "team"
        } else if rec.scope == MemoryScope::Room {
            "group"
        } else {
            rec.scope.as_str()
        }
    ));
    if let Some(gid) = &rec.group_id {
        doc.push_str(&format!("group_id: {}\n", yaml_escape(gid)));
    }
    if let Some(gname) = &rec.group_name {
        doc.push_str(&format!("group: {}\n", yaml_escape(gname)));
    }
    if let Some(author) = &rec.author {
        doc.push_str(&format!("author: {}\n", yaml_escape(author)));
    }
    if !rec.tags.is_empty() {
        let joined = rec
            .tags
            .iter()
            .map(|t| yaml_escape(t))
            .collect::<Vec<_>>()
            .join(", ");
        doc.push_str(&format!("tags: [{joined}]\n"));
    }
    if let Some(why) = &rec.why {
        doc.push_str(&format!("why: {}\n", yaml_escape(why)));
    }
    if let Some(sup) = &rec.supersedes {
        doc.push_str(&format!("supersedes: {}\n", yaml_escape(sup)));
    }
    if let Some(by) = &rec.superseded_by {
        doc.push_str(&format!("superseded_by: {}\n", yaml_escape(by)));
    }
    if rec.retired {
        doc.push_str("retired: true\n");
        if let Some(reason) = &rec.retired_reason {
            doc.push_str(&format!("retired_reason: {}\n", yaml_escape(reason)));
        }
    }
    doc.push_str(&format!("created: {}\n", ymd_from_ms(rec.created_at_ms)));
    doc.push_str(&format!("updated: {}\n", ymd_from_ms(rec.updated_at_ms)));
    doc.push_str("---\n\n");
    doc.push_str(rec.text.trim());
    doc.push('\n');

    if obsidian_mode {
        let mut wikilinks: Vec<String> = Vec::new();
        for tag in &rec.tags {
            if !tag.starts_with("group:") {
                wikilinks.push(format!("[[Topics/{}]]", safe_slug(tag, "topic")));
            }
        }
        for link in &rec.links {
            if link.starts_with("[[") {
                wikilinks.push(link.clone());
            } else {
                wikilinks.push(format!("[[{link}]]"));
            }
        }
        if !wikilinks.is_empty() {
            doc.push_str("\n## Links\n\n");
            for link in wikilinks {
                doc.push_str(&format!("- {link}\n"));
            }
        }
    }

    std::fs::write(&path, doc)?;
    Ok(path)
}

fn yaml_escape(raw: &str) -> String {
    let clean = raw.replace('\n', " ").replace('\r', "");
    if clean.contains([':', '#', '"', '[', ']', '{', '}', ',']) || clean.starts_with(' ') {
        format!("\"{}\"", clean.replace('"', "\\\""))
    } else {
        clean
    }
}

fn rebuild_vault_views(
    root: &Path,
    index: &RecordsFile,
    obsidian_mode: bool,
    is_global: bool,
) -> Result<()> {
    let active: Vec<&VaultMemoryRecord> = index
        .records
        .values()
        .filter(|r| !r.retired && r.superseded_by.is_none())
        .collect();

    if is_global {
        let mut md = String::from("# Rebon Global Memory\n\n");
        for rec in &active {
            md.push_str(&format_index_bullet(rec, "items", obsidian_mode));
        }
        std::fs::write(root.join("MEMORY.md"), md)?;
        return Ok(());
    }

    // Team/MEMORY.md
    let team: Vec<&VaultMemoryRecord> = active
        .iter()
        .copied()
        .filter(|r| r.scope == MemoryScope::Project)
        .collect();
    if !team.is_empty() || root.join("Team").exists() {
        std::fs::create_dir_all(root.join("Team"))?;
        let mut md = String::from("# Team Memory\n\n");
        for rec in &team {
            md.push_str(&format_index_bullet(rec, "Team/items", obsidian_mode));
        }
        std::fs::write(root.join("Team").join("MEMORY.md"), md)?;
    }

    // Groups/<group>/MEMORY.md
    let mut by_group: BTreeMap<String, (String, Vec<&VaultMemoryRecord>)> = BTreeMap::new();
    for rec in active.iter().copied().filter(|r| r.scope == MemoryScope::Room) {
        let gid = rec.group_id.clone().unwrap_or_else(|| "default".to_string());
        let gname = rec.group_name.clone().unwrap_or_else(|| gid.clone());
        by_group
            .entry(gid)
            .or_insert_with(|| (gname, Vec::new()))
            .1
            .push(rec);
    }
    for (gid, (gname, recs)) in &by_group {
        let slug = safe_slug(gid, "group");
        let dir = root.join("Groups").join(&slug);
        std::fs::create_dir_all(&dir)?;
        let mut md = format!("# Group Memory · {gname}\n\n");
        if obsidian_mode {
            md.push_str("Related: [[INDEX]] · [[Team/MEMORY]]\n\n");
        }
        for rec in recs {
            md.push_str(&format_index_bullet(
                rec,
                &format!("Groups/{slug}/items"),
                obsidian_mode,
            ));
        }
        std::fs::write(dir.join("MEMORY.md"), md)?;
    }

    // Topics/<topic>.md (only for non-group tags in obsidian_mode)
    let mut by_topic: BTreeMap<String, Vec<&VaultMemoryRecord>> = BTreeMap::new();
    if obsidian_mode {
        for rec in &active {
            // Keep Topics strictly free of cross-group leakage: only team memories or explicit topic index.
            if rec.scope != MemoryScope::Project {
                continue;
            }
            for tag in &rec.tags {
                if tag.starts_with("group:") {
                    continue;
                }
                by_topic
                    .entry(safe_slug(tag, "topic"))
                    .or_default()
                    .push(rec);
            }
        }
        if !by_topic.is_empty() {
            let topics_dir = root.join("Topics");
            std::fs::create_dir_all(&topics_dir)?;
            for (topic, recs) in &by_topic {
                let mut md = format!(
                    "---\ntopic: {topic}\ngenerated: rebon-topic-index\n---\n\n# {topic}\n\n"
                );
                for rec in recs {
                    md.push_str(&format!(
                        "- [[Team/items/{}|{}]] ({})\n",
                        rec.id,
                        one_line_preview(&rec.text, 120),
                        rec.kind.as_str()
                    ));
                }
                std::fs::write(topics_dir.join(format!("{topic}.md")), md)?;
            }
        }
    }

    // Root INDEX.md (Obsidian MOC)
    let daily_dates = list_daily_note_dates(root);
    let mut idx = String::from("# Rebon Project Memory Index\n\n");
    idx.push_str(&format!(
        "- Team memories: {} (`[[Team/MEMORY]]`)\n",
        team.len()
    ));
    idx.push_str(&format!("- Isolated groups: {}\n", by_group.len()));
    idx.push_str(&format!("- Daily digests: {}\n\n", daily_dates.len()));
    if !by_group.is_empty() {
        idx.push_str("## Groups\n\n");
        for (gid, (gname, recs)) in &by_group {
            let slug = safe_slug(gid, "group");
            idx.push_str(&format!(
                "- [[Groups/{slug}/MEMORY|{gname}]] ({} items)\n",
                recs.len()
            ));
        }
        idx.push('\n');
    }
    if !by_topic.is_empty() {
        idx.push_str("## Topics\n\n");
        for (topic, recs) in &by_topic {
            idx.push_str(&format!("- [[Topics/{topic}]] ({})\n", recs.len()));
        }
        idx.push('\n');
    }
    if !daily_dates.is_empty() {
        idx.push_str("## Recent Daily Memory\n\n");
        for date in daily_dates.iter().take(14) {
            idx.push_str(&format!("- [[Daily/{date}]]\n"));
        }
        idx.push('\n');
    }
    std::fs::write(root.join("INDEX.md"), idx)?;
    Ok(())
}

fn format_index_bullet(rec: &VaultMemoryRecord, rel_dir: &str, obsidian_mode: bool) -> String {
    let preview = one_line_preview(&rec.text, 160);
    if obsidian_mode {
        format!(
            "- **{}** [[{rel_dir}/{}|{}]] ({})\n",
            rec.kind.as_str(),
            rec.id,
            preview,
            ymd_from_ms(rec.updated_at_ms)
        )
    } else {
        format!("- [{}] `{}` {}\n", rec.kind.as_str(), rec.id, preview)
    }
}

fn one_line_preview(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn record_visible(rec: &VaultMemoryRecord, query: &VaultSearchQuery) -> bool {
    if !query.include_retired && (rec.retired || rec.superseded_by.is_some()) {
        return false;
    }
    if query.kind.is_some_and(|k| rec.kind != k) {
        return false;
    }
    if !matches_required_tags(&rec.tags, &query.tags) {
        return false;
    }
    if let Some(wanted_scope) = query.scope {
        if rec.scope != wanted_scope {
            return false;
        }
    }
    match rec.scope {
        MemoryScope::Room | MemoryScope::Agent => {
            // Strict per-group isolation!
            match (&query.group_id, &rec.group_id) {
                (Some(q_gid), Some(r_gid)) => q_gid == r_gid,
                _ => false,
            }
        }
        MemoryScope::Project => query.include_project || query.scope == Some(MemoryScope::Project),
        MemoryScope::Global => query.include_global || query.scope == Some(MemoryScope::Global),
    }
}

fn matches_required_tags(have: &[String], required: &[String]) -> bool {
    if required.is_empty() {
        return true;
    }
    required.iter().all(|req| {
        let needle = req.trim().trim_start_matches('#');
        have.iter().any(|t| t.eq_ignore_ascii_case(needle))
    })
}

fn collect_external_vault_notes(
    project_root: &Path,
    query: &VaultSearchQuery,
    tracked_paths: &HashSet<String>,
    out: &mut Vec<(VaultMemoryRecord, String)>,
) {
    let mut scan_dirs: Vec<(PathBuf, MemoryScope, &str, Option<String>)> = Vec::new();
    if let Some(gid) = query.group_id.as_deref() {
        if query.scope.is_none_or(|s| s == MemoryScope::Room) {
            scan_dirs.push((
                project_root.join("Groups").join(safe_slug(gid, "group")),
                MemoryScope::Room,
                "group",
                Some(gid.to_string()),
            ));
        }
    }
    if query.include_project && query.scope.is_none_or(|s| s == MemoryScope::Project) {
        scan_dirs.push((project_root.join("Team"), MemoryScope::Project, "team", None));
        scan_dirs.push((project_root.join("Topics"), MemoryScope::Project, "obsidian", None));
    }
    if query.include_daily && query.scope.is_none() {
        scan_dirs.push((project_root.join("Daily"), MemoryScope::Project, "daily", None));
    }

    for (dir, scope, layer, gid) in scan_dirs {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_md_recursive(&dir, 0, &mut files);
        for path in files {
            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if file_name.eq_ignore_ascii_case("MEMORY.md")
                || file_name.eq_ignore_ascii_case("INDEX.md")
            {
                continue;
            }
            if tracked_paths.contains(&normalize_project_key(&path.display().to_string())) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            if is_generated_index_note(&content) {
                continue;
            }
            let (kind, tags, body) = parse_obsidian_note(&content);
            if query.kind.is_some_and(|k| kind != k) {
                continue;
            }
            if !matches_required_tags(&tags, &query.tags) {
                continue;
            }
            let excerpt: String = body.trim().chars().take(1_200).collect();
            if excerpt.is_empty() {
                continue;
            }
            let mtime = path
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((
                VaultMemoryRecord {
                    id: format!("note:{rel}"),
                    scope,
                    kind,
                    text: excerpt,
                    tags,
                    group_id: gid.clone(),
                    updated_at_ms: mtime,
                    created_at_ms: mtime,
                    file_path: path.display().to_string(),
                    ..Default::default()
                },
                layer.to_string(),
            ));
        }
    }
}

fn collect_md_recursive(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 256 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 256 {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            collect_md_recursive(&path, depth + 1, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
}

fn is_generated_index_note(content: &str) -> bool {
    let trimmed = content.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return false;
    };
    let Some(end) = rest.find("\n---") else {
        return false;
    };
    rest[..end]
        .lines()
        .any(|line| line.trim().starts_with("generated:"))
}

fn parse_obsidian_note(content: &str) -> (MemoryKind, Vec<String>, &str) {
    let trimmed = content.trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    {
        if let Some(end) = rest.find("\n---") {
            let fm = &rest[..end];
            let body = rest[end + 4..]
                .trim_start_matches(['\r', '\n']);
            let mut kind = MemoryKind::Reference;
            let mut tags = Vec::new();
            for line in fm.lines() {
                let l = line.trim();
                if let Some(v) = l.strip_prefix("kind:") {
                    kind = MemoryKind::parse(v.trim().trim_matches('"'));
                } else if let Some(v) = l.strip_prefix("tags:") {
                    let cleaned = v.trim().trim_start_matches('[').trim_end_matches(']');
                    for t in cleaned.split(',') {
                        let t = t.trim().trim_matches('"').trim_matches('\'');
                        if !t.is_empty() {
                            tags.push(t.to_string());
                        }
                    }
                }
            }
            return (kind, tags, body);
        }
    }
    (MemoryKind::Reference, Vec::new(), trimmed)
}

/// Tokenizes mixed English/Chinese text into searchable terms (ASCII words +
/// CJK unigrams & bigrams) without any external NLP crate.
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            out.push(buf.to_ascii_lowercase());
        }
        buf.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        for &c in run.iter() {
            out.push(c.to_string());
        }
        for pair in run.windows(2) {
            let mut s = String::with_capacity(6);
            s.push(pair[0]);
            s.push(pair[1]);
            out.push(s);
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            if !cjk_run.is_empty() {
                flush_cjk(&mut cjk_run, &mut tokens);
            }
            ascii_buf.push(ch);
        } else if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            if !ascii_buf.is_empty() {
                flush_ascii(&mut ascii_buf, &mut tokens);
            }
            cjk_run.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                flush_ascii(&mut ascii_buf, &mut tokens);
            }
            if !cjk_run.is_empty() {
                flush_cjk(&mut cjk_run, &mut tokens);
            }
        }
    }
    if !ascii_buf.is_empty() {
        flush_ascii(&mut ascii_buf, &mut tokens);
    }
    if !cjk_run.is_empty() {
        flush_cjk(&mut cjk_run, &mut tokens);
    }
    let uniq: BTreeSet<String> = tokens.into_iter().collect();
    uniq.into_iter().collect()
}

fn score_record(
    rec: &VaultMemoryRecord,
    layer: &str,
    query_lower: Option<&str>,
    query_tokens: &[String],
    now_ms: u64,
) -> f64 {
    let scope_weight = match layer {
        "group" => 1.40,
        "team" => 1.15,
        "global" => 1.00,
        "obsidian" => 0.95,
        "daily" => 0.85,
        _ => 1.0,
    };

    // Recency bonus: gentle decay over 30 days.
    let age_days = now_ms.saturating_sub(rec.updated_at_ms) as f64 / 86_400_000.0;
    let recency_bonus = 1.0 / (1.0 + age_days / 30.0);
    let access_bonus = ((rec.access_count as f64) + 1.0).ln() * 0.15;

    let Some(q_lower) = query_lower else {
        return scope_weight * (1.0 + recency_bonus + access_bonus);
    };

    let text_lower = rec.text.to_lowercase();
    let why_lower = rec.why.as_deref().unwrap_or("").to_lowercase();
    let tags_lower: Vec<String> = rec.tags.iter().map(|t| t.to_lowercase()).collect();

    let mut raw = 0.0;
    if text_lower.contains(q_lower) {
        raw += 2.5;
    }
    if why_lower.contains(q_lower) {
        raw += 0.8;
    }
    if tags_lower.iter().any(|t| t == q_lower || t.contains(q_lower)) {
        raw += 3.0;
    }

    if !query_tokens.is_empty() {
        let doc_tokens: HashSet<String> = tokenize(&rec.text).into_iter().collect();
        let mut matched = 0usize;
        for tok in query_tokens {
            if doc_tokens.contains(tok) {
                matched += 1;
                raw += if tok.chars().count() >= 2 { 1.0 } else { 0.35 };
            } else if tags_lower.iter().any(|t| t.contains(tok.as_str())) {
                matched += 1;
                raw += 1.4;
            }
        }
        if matched == 0 && raw == 0.0 {
            return 0.0;
        }
        let coverage = matched as f64 / query_tokens.len() as f64;
        raw += coverage * 1.5;
    }

    if raw <= 0.0 {
        return 0.0;
    }
    raw * scope_weight * (1.0 + 0.25 * recency_bonus + access_bonus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_memories_are_strictly_isolated_while_team_memories_are_shared() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let project = dir.path().join("repo").to_string_lossy().into_owned();

        save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Room,
                kind: MemoryKind::Fact,
                text: "Auth group secret: JWT uses RS256".into(),
                tags: vec!["auth".into()],
                project: Some(project.clone()),
                group_id: Some("grp-auth".into()),
                group_name: Some("Auth Squad".into()),
                ..Default::default()
            },
        )
        .unwrap();

        save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Room,
                kind: MemoryKind::Fact,
                text: "Billing group secret: Stripe webhook v2".into(),
                tags: vec!["billing".into()],
                project: Some(project.clone()),
                group_id: Some("grp-billing".into()),
                group_name: Some("Billing Squad".into()),
                ..Default::default()
            },
        )
        .unwrap();

        save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Project,
                kind: MemoryKind::Rule,
                text: "Team rule: always run cargo test before merge".into(),
                tags: vec!["ci".into()],
                project: Some(project.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        // Auth group sees its own memory + team memory, NEVER Billing group's memory.
        let auth_hits = search_vault(
            &store,
            &VaultSearchQuery {
                project: Some(project.clone()),
                group_id: Some("grp-auth".into()),
                include_project: true,
                include_global: true,
                include_daily: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(auth_hits.iter().any(|h| h.record.text.contains("RS256")));
        assert!(auth_hits
            .iter()
            .any(|h| h.record.text.contains("cargo test")));
        assert!(!auth_hits.iter().any(|h| h.record.text.contains("Stripe")));

        // Outside any group: sees only team memory, never private group memories.
        let outside = search_vault(
            &store,
            &VaultSearchQuery {
                project: Some(project),
                group_id: None,
                include_project: true,
                include_global: true,
                include_daily: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(outside.len(), 1);
        assert!(outside[0].record.text.contains("cargo test"));
    }

    #[test]
    fn obsidian_vault_backend_writes_frontmatter_wikilinks_and_reads_hand_edited_notes() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let obsidian = dir.path().join("ObsidianVault");
        let project = dir.path().join("my-app").to_string_lossy().into_owned();

        let mut cfg = MemoryVaultConfig::default();
        cfg.project_overrides.insert(
            project.clone(),
            ProjectMemoryVaultConfig {
                vault_root: Some(obsidian.to_string_lossy().into_owned()),
                obsidian_mode: Some(true),
                ..Default::default()
            },
        );
        store.save_memory_vault_config(&cfg).unwrap();

        let saved = save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Project,
                kind: MemoryKind::Fact,
                text: "桌面端架构基于 GPUI + Rust".into(),
                tags: vec!["gpui".into(), "architecture".into()],
                project: Some(project.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        assert!(Path::new(&saved.file_path).starts_with(&obsidian));
        let md = std::fs::read_to_string(&saved.file_path).unwrap();
        assert!(md.contains("scope: team"));
        assert!(md.contains("[[Topics/gpui]]"));
        assert!(obsidian.join("INDEX.md").is_file());
        assert!(obsidian.join("Topics/gpui.md").is_file());

        // User manually drops a note in Obsidian under Team/
        std::fs::write(
            obsidian.join("Team/manual-note.md"),
            "---\nkind: preference\ntags: [ui]\n---\n\n坚持极简现代界面，避免过多渐变色。\n",
        )
        .unwrap();

        let hits = search_vault(
            &store,
            &VaultSearchQuery {
                query: Some("极简现代".into()),
                project: Some(project),
                include_project: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].record.text.contains("极简现代"));
    }

    #[test]
    fn supersedes_and_promotion_and_candidates_work_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let project = dir.path().join("p").to_string_lossy().into_owned();

        let first = save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Room,
                kind: MemoryKind::Fact,
                text: "API runs on port 3000".into(),
                project: Some(project.clone()),
                group_id: Some("g1".into()),
                group_name: Some("Core".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let second = save_vault_memory(
            &store,
            VaultSaveRequest {
                scope: MemoryScope::Room,
                kind: MemoryKind::Fact,
                text: "API runs on port 8080".into(),
                project: Some(project.clone()),
                group_id: Some("g1".into()),
                group_name: Some("Core".into()),
                supersedes: Some(first.id.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        let hits = search_vault(
            &store,
            &VaultSearchQuery {
                query: Some("port".into()),
                project: Some(project.clone()),
                group_id: Some("g1".into()),
                include_project: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record.id, second.id);

        // Promote to team memory.
        let promoted = promote_memory_to_team(&store, &project, &second.id).unwrap();
        assert_eq!(promoted.scope, MemoryScope::Project);

        // Candidate workflow.
        let added = add_candidates(
            &store,
            &project,
            vec![MemoryCandidate {
                id: "cand-1".into(),
                date: "2026-12-28".into(),
                kind: MemoryKind::Rule,
                text: "Always keep functions under 300 lines".into(),
                tags: vec!["rust".into()],
                why: Some("ratchet".into()),
                source_group: Some("Core".into()),
                created_at_ms: now_ms(),
            }],
        )
        .unwrap();
        assert_eq!(added, 1);
        let accepted = accept_candidate(&store, &project, "cand-1")
            .unwrap()
            .unwrap();
        assert_eq!(accepted.scope, MemoryScope::Project);
        assert!(list_candidates(&store, Some(&project)).unwrap().is_empty());
    }
}
