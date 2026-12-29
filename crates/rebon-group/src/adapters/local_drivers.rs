//! Pure-Rust zero-dependency drivers for Native and Filesystem adapters:
//! - Rebon Native Global/Project/Room memory store (`_global_memory.jsonl` + group memory)
//! - Local Markdown / Obsidian Vault full-text search & note writer
//! - Project instruction file aggregator (`REBON.md`, `AGENTS.md`, `CLAUDE.md`, `MEMORY.md`)
//! - Shared-directory JSONL channel bus (`fs2`-locked, cross-process / WSL / NAS)

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use super::{
    expand_user_path, AdapterTransport, FilesystemFormat, MailboxAdapterConfig, MailboxChannel,
    MailboxMessage, MailboxPost, MemoryAdapterConfig, MemoryItem, MemoryKind, MemoryQuery,
    MemoryScope, MemoryWrite,
};
use crate::handoff_doc::LONG_MESSAGE_CHARS;
use crate::store::{now_ms, GroupStore};

const GLOBAL_MEMORY_FILE: &str = "_global_memory.jsonl";
const GLOBAL_MEMORY_LOCK: &str = "_global_memory.lock";
const BUS_LOCK_FILE: &str = "bus.lock";
const MAX_VAULT_FILES: usize = 512;
const MAX_VAULT_DEPTH: usize = 6;
const INSTRUCTION_FILES: &[&str] = &["REBON.md", "AGENTS.md", "CLAUDE.md", "MEMORY.md"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GlobalMemoryRecord {
    id: String,
    scope: MemoryScope,
    kind: MemoryKind,
    text: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    updated_at_ms: u64,
    #[serde(default)]
    deleted: bool,
}

/// Runs a local (Native or Filesystem) MemoryAdapter search synchronously.
pub fn search_local_memory(
    store: &GroupStore,
    config: &MemoryAdapterConfig,
    query: &MemoryQuery,
) -> Result<Vec<MemoryItem>> {
    match &config.transport {
        AdapterTransport::Native => search_native_memory(store, config, query),
        AdapterTransport::Filesystem { root, format } => match format {
            FilesystemFormat::MarkdownVault => {
                let project = query.project.as_deref().map(Path::new);
                let dir = root
                    .as_deref()
                    .map(|raw| expand_user_path(raw, project))
                    .or_else(|| project.map(|p| p.join(".plans")))
                    .unwrap_or_else(|| store.root().join("vault"));
                search_markdown_vault(&dir, config, query)
            }
            FilesystemFormat::ProjectInstructions => {
                let Some(project) = root
                    .as_deref()
                    .map(|raw| expand_user_path(raw, query.project.as_deref().map(Path::new)))
                    .or_else(|| query.project.as_deref().map(PathBuf::from))
                else {
                    return Ok(Vec::new());
                };
                read_project_instructions(&project, config, query)
            }
            FilesystemFormat::JsonlBus => Ok(Vec::new()),
        },
        AdapterTransport::Mcp { .. } | AdapterTransport::LegacyUnsupported => Ok(Vec::new()),
    }
}

/// Saves a memory item into a local (Native or MarkdownVault) MemoryAdapter.
pub fn save_local_memory(
    store: &GroupStore,
    config: &MemoryAdapterConfig,
    write: &MemoryWrite,
) -> Result<MemoryItem> {
    if config.read_only {
        bail!("memory adapter `{}` is read-only", config.id);
    }
    let text = write.text.trim();
    if text.is_empty() {
        bail!("memory text cannot be empty");
    }
    match &config.transport {
        AdapterTransport::Native => save_native_memory(store, config, write),
        AdapterTransport::Filesystem {
            root,
            format: FilesystemFormat::MarkdownVault,
        } => {
            let project = write.project.as_deref().map(Path::new);
            let dir = root
                .as_deref()
                .map(|raw| expand_user_path(raw, project))
                .or_else(|| project.map(|p| p.join(".plans")))
                .unwrap_or_else(|| store.root().join("vault"));
            save_markdown_vault_note(&dir, config, write)
        }
        _ => bail!("adapter `{}` does not support local writes", config.id),
    }
}

/// Deletes/retires a memory item from a local Native or MarkdownVault adapter.
pub fn forget_local_memory(
    store: &GroupStore,
    config: &MemoryAdapterConfig,
    id: &str,
    project: Option<&str>,
) -> Result<bool> {
    if config.read_only {
        bail!("memory adapter `{}` is read-only", config.id);
    }
    match &config.transport {
        AdapterTransport::Native => forget_native_memory(store, id),
        AdapterTransport::Filesystem {
            root,
            format: FilesystemFormat::MarkdownVault,
        } => {
            let base = root
                .as_deref()
                .map(|raw| expand_user_path(raw, project.map(Path::new)))
                .or_else(|| project.map(|p| Path::new(p).join(".plans")))
                .unwrap_or_else(|| store.root().join("vault"));
            let path = base.join(id);
            if path.starts_with(&base) && path.is_file() {
                std::fs::remove_file(&path)?;
                return Ok(true);
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn search_native_memory(
    store: &GroupStore,
    config: &MemoryAdapterConfig,
    query: &MemoryQuery,
) -> Result<Vec<MemoryItem>> {
    let mut items = Vec::new();
    let global_records = load_global_records(store)?;
    for record in global_records.into_values() {
        if record.deleted {
            continue;
        }
        if let Some(scope) = query.scope {
            if record.scope != scope {
                continue;
            }
        }
        if record.scope == MemoryScope::Project {
            if let (Some(req_proj), Some(rec_proj)) = (&query.project, &record.project) {
                if !rec_proj.eq_ignore_ascii_case(req_proj) {
                    continue;
                }
            }
        }
        let item = MemoryItem {
            id: record.id,
            adapter_id: config.id.clone(),
            scope: record.scope,
            kind: record.kind,
            text: record.text,
            tags: record.tags,
            why: record.why,
            author: record.author,
            project: record.project,
            source_path: Some(store.root().join(GLOBAL_MEMORY_FILE).display().to_string()),
            updated_at_ms: record.updated_at_ms,
            read_only: config.read_only,
        };
        if matches_memory_query(&item, query) {
            items.push(item);
        }
    }
    if let Some(group_id) = query.group_id.as_deref() {
        if query.scope.is_none_or(|scope| scope == MemoryScope::Room) {
            if let Ok(entries) = store.memory(group_id) {
                for entry in entries {
                    let item = MemoryItem {
                        id: format!("group:{group_id}:{}", entry.seq),
                        adapter_id: config.id.clone(),
                        scope: MemoryScope::Room,
                        kind: MemoryKind::Fact,
                        text: entry.text,
                        author: Some(entry.from),
                        source_path: Some(store.memory_path(group_id).display().to_string()),
                        updated_at_ms: entry.at_ms,
                        read_only: config.read_only,
                        ..Default::default()
                    };
                    if matches_memory_query(&item, query) {
                        items.push(item);
                    }
                }
            }
        }
    }
    items.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    let limit = if query.limit == 0 { 50 } else { query.limit };
    items.truncate(limit);
    Ok(items)
}

fn save_native_memory(
    store: &GroupStore,
    config: &MemoryAdapterConfig,
    write: &MemoryWrite,
) -> Result<MemoryItem> {
    if write.scope == MemoryScope::Room {
        if let Some(group_id) = write.group_id.as_deref() {
            let entry = store.remember_as_user(group_id, &write.text, None)?;
            return Ok(MemoryItem {
                id: format!("group:{group_id}:{}", entry.seq),
                adapter_id: config.id.clone(),
                scope: MemoryScope::Room,
                kind: write.kind,
                text: entry.text,
                tags: write.tags.clone(),
                why: write.why.clone(),
                author: Some(entry.from),
                source_path: Some(store.memory_path(group_id).display().to_string()),
                updated_at_ms: entry.at_ms,
                read_only: false,
                project: write.project.clone(),
            });
        }
    }
    std::fs::create_dir_all(store.root())?;
    let now = now_ms();
    let id = write
        .id
        .clone()
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("m_{now:x}"));
    let record = GlobalMemoryRecord {
        id: id.clone(),
        scope: write.scope,
        kind: write.kind,
        text: write.text.trim().to_string(),
        tags: write.tags.clone(),
        why: write.why.clone(),
        author: write.author.clone(),
        project: write.project.clone(),
        updated_at_ms: now,
        deleted: false,
    };
    append_global_record(store, &record)?;
    Ok(MemoryItem {
        id,
        adapter_id: config.id.clone(),
        scope: record.scope,
        kind: record.kind,
        text: record.text,
        tags: record.tags,
        why: record.why,
        author: record.author,
        project: record.project,
        source_path: Some(store.root().join(GLOBAL_MEMORY_FILE).display().to_string()),
        updated_at_ms: now,
        read_only: false,
    })
}

fn forget_native_memory(store: &GroupStore, id: &str) -> Result<bool> {
    let records = load_global_records(store)?;
    let Some(existing) = records.get(id) else {
        return Ok(false);
    };
    if existing.deleted {
        return Ok(false);
    }
    let mut tomb = existing.clone();
    tomb.deleted = true;
    tomb.updated_at_ms = now_ms();
    append_global_record(store, &tomb)?;
    Ok(true)
}

fn load_global_records(store: &GroupStore) -> Result<BTreeMap<String, GlobalMemoryRecord>> {
    let path = store.root().join(GLOBAL_MEMORY_FILE);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let file = File::open(&path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut out = BTreeMap::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<GlobalMemoryRecord>(&line) {
            out.insert(record.id.clone(), record);
        }
    }
    Ok(out)
}

fn append_global_record(store: &GroupStore, record: &GlobalMemoryRecord) -> Result<()> {
    let lock_path = store.root().join(GLOBAL_MEMORY_LOCK);
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock.lock_exclusive()?;
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(store.root().join(GLOBAL_MEMORY_FILE))?;
        serde_json::to_writer(&mut file, record)?;
        file.write_all(b"\n")?;
        Ok(())
    })();
    let _ = lock.unlock();
    result
}

fn search_markdown_vault(
    root: &Path,
    config: &MemoryAdapterConfig,
    query: &MemoryQuery,
) -> Result<Vec<MemoryItem>> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    collect_markdown_files(root, 0, &mut files);
    let mut items = Vec::new();
    for path in files {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let (tags, body) = parse_frontmatter_tags(&content);
        let excerpt: String = body.trim().chars().take(600).collect();
        if excerpt.is_empty() {
            continue;
        }
        let mtime = path
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let item = MemoryItem {
            id: rel,
            adapter_id: config.id.clone(),
            scope: MemoryScope::Project,
            kind: MemoryKind::Reference,
            text: excerpt,
            tags,
            source_path: Some(path.display().to_string()),
            updated_at_ms: mtime,
            read_only: config.read_only,
            ..Default::default()
        };
        if matches_memory_query(&item, query) {
            items.push(item);
        }
    }
    items.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    let limit = if query.limit == 0 { 40 } else { query.limit };
    items.truncate(limit);
    Ok(items)
}

fn save_markdown_vault_note(
    root: &Path,
    config: &MemoryAdapterConfig,
    write: &MemoryWrite,
) -> Result<MemoryItem> {
    std::fs::create_dir_all(root)?;
    let now = now_ms();
    let slug: String = write
        .id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect()
        })
        .filter(|s: &String| !s.is_empty())
        .unwrap_or_else(|| format!("note-{now}.md"));
    let file_name = if slug.ends_with(".md") {
        slug
    } else {
        format!("{slug}.md")
    };
    let path = root.join(&file_name);
    let mut doc = String::new();
    doc.push_str("---\n");
    doc.push_str(&format!("kind: {}\n", write.kind.as_str()));
    doc.push_str(&format!("scope: {}\n", write.scope.as_str()));
    if !write.tags.is_empty() {
        doc.push_str(&format!("tags: [{}]\n", write.tags.join(", ")));
    }
    doc.push_str(&format!("updated_at_ms: {now}\n"));
    doc.push_str("---\n\n");
    doc.push_str(write.text.trim());
    doc.push('\n');
    std::fs::write(&path, doc)?;
    Ok(MemoryItem {
        id: file_name,
        adapter_id: config.id.clone(),
        scope: write.scope,
        kind: write.kind,
        text: write.text.trim().to_string(),
        tags: write.tags.clone(),
        why: write.why.clone(),
        source_path: Some(path.display().to_string()),
        updated_at_ms: now,
        read_only: false,
        ..Default::default()
    })
}

fn read_project_instructions(
    project: &Path,
    config: &MemoryAdapterConfig,
    query: &MemoryQuery,
) -> Result<Vec<MemoryItem>> {
    let mut items = Vec::new();
    for file_name in INSTRUCTION_FILES {
        let path = project.join(file_name);
        if !path.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let excerpt: String = content.trim().chars().take(800).collect();
        if excerpt.is_empty() {
            continue;
        }
        let item = MemoryItem {
            id: format!("doc:{file_name}"),
            adapter_id: config.id.clone(),
            scope: MemoryScope::Project,
            kind: MemoryKind::Rule,
            text: format!("[{file_name}] {excerpt}"),
            source_path: Some(path.display().to_string()),
            read_only: true,
            ..Default::default()
        };
        if matches_memory_query(&item, query) {
            items.push(item);
        }
    }
    Ok(items)
}

fn collect_markdown_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_VAULT_DEPTH || out.len() >= MAX_VAULT_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_VAULT_FILES {
            break;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || matches!(name.as_ref(), "node_modules" | "target" | ".git") {
            continue;
        }
        if path.is_dir() {
            collect_markdown_files(&path, depth + 1, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
}

fn parse_frontmatter_tags(content: &str) -> (Vec<String>, &str) {
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return (Vec::new(), content);
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), content);
    };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    let mut tags = Vec::new();
    for line in front.lines() {
        if let Some(raw) = line.trim().strip_prefix("tags:") {
            let cleaned = raw.trim().trim_start_matches('[').trim_end_matches(']');
            for token in cleaned.split([',', ' ']) {
                let tag = token.trim().trim_matches(['"', '\'', '#']);
                if !tag.is_empty() {
                    tags.push(tag.to_string());
                }
            }
        }
    }
    (tags, body)
}

fn matches_memory_query(item: &MemoryItem, query: &MemoryQuery) -> bool {
    if !query.tags.is_empty()
        && !query
            .tags
            .iter()
            .all(|need| item.tags.iter().any(|t| t.eq_ignore_ascii_case(need)))
    {
        return false;
    }
    let Some(needle) = query
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
    else {
        return true;
    };
    let needle = needle.to_lowercase();
    item.text.to_lowercase().contains(&needle)
        || item.id.to_lowercase().contains(&needle)
        || item
            .why
            .as_deref()
            .is_some_and(|why| why.to_lowercase().contains(&needle))
        || item
            .tags
            .iter()
            .any(|tag| tag.to_lowercase().contains(&needle))
}

// ---------------------------------------------------------------------------
// Shared-directory JSONL Mailbox Bus (`FilesystemFormat::JsonlBus`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BusRecord {
    seq: u64,
    at_ms: u64,
    from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff_path: Option<String>,
}

/// Lists channels stored in a `FilesystemFormat::JsonlBus` directory.
pub fn list_fs_bus_channels(
    config: &MailboxAdapterConfig,
    project_cwd: Option<&Path>,
) -> Result<Vec<MailboxChannel>> {
    let Some(root) = fs_bus_root(config, project_cwd) else {
        return Ok(Vec::new());
    };
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut channels = Vec::new();
    for entry in std::fs::read_dir(&root)?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !config.allows_channel(name) {
            continue;
        }
        let messages = read_fs_bus_records(&path)?;
        let last = messages.last();
        channels.push(MailboxChannel {
            adapter_id: config.id.clone(),
            name: name.to_string(),
            message_count: messages.len() as u64,
            last_seq: last.map(|m| m.seq),
            last_author: last.map(|m| m.from.clone()),
            last_agent: last.and_then(|m| m.agent.clone()),
            last_at_text: None,
            last_at_ms: last.map_or(0, |m| m.at_ms),
        });
    }
    channels.sort_by(|a, b| b.last_at_ms.cmp(&a.last_at_ms));
    Ok(channels)
}

/// Reads messages after `since_seq` from a `FilesystemFormat::JsonlBus` channel.
pub fn read_fs_bus_channel(
    config: &MailboxAdapterConfig,
    channel: &str,
    since_seq: u64,
    limit: usize,
    project_cwd: Option<&Path>,
) -> Result<Vec<MailboxMessage>> {
    validate_channel_name(channel)?;
    let Some(root) = fs_bus_root(config, project_cwd) else {
        return Ok(Vec::new());
    };
    let path = root.join(format!("{channel}.jsonl"));
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let records = read_fs_bus_records(&path)?;
    let mut out: Vec<MailboxMessage> = records
        .into_iter()
        .filter(|rec| rec.seq > since_seq)
        .map(|rec| MailboxMessage {
            id: rec.seq.to_string(),
            adapter_id: config.id.clone(),
            channel: channel.to_string(),
            seq: rec.seq,
            from: rec.from,
            agent: rec.agent,
            role: rec.role,
            reply_to: rec.reply_to,
            text: rec.text,
            handoff_path: rec.handoff_path,
            at_text: None,
            at_ms: rec.at_ms,
        })
        .collect();
    if limit > 0 && out.len() > limit {
        let start = out.len() - limit;
        out.drain(..start);
    }
    Ok(out)
}

/// Appends one message to a `FilesystemFormat::JsonlBus` channel under an
/// exclusive `fs2` lock, spilling oversized (>800 char) bodies into a handoff
/// markdown document automatically.
pub fn post_fs_bus_channel(
    config: &MailboxAdapterConfig,
    post: &MailboxPost,
    project_cwd: Option<&Path>,
) -> Result<MailboxMessage> {
    validate_channel_name(&post.channel)?;
    let Some(root) = fs_bus_root(config, project_cwd) else {
        bail!("mailbox adapter `{}` is not a filesystem bus", config.id);
    };
    std::fs::create_dir_all(&root)?;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(root.join(BUS_LOCK_FILE))?;
    lock.lock_exclusive()?;
    let outcome = (|| -> Result<MailboxMessage> {
        let path = root.join(format!("{}.jsonl", post.channel));
        let existing = if path.is_file() {
            read_fs_bus_records(&path)?
        } else {
            Vec::new()
        };
        let seq = existing.last().map_or(1, |r| r.seq + 1);
        let at_ms = now_ms();
        let (body, handoff_path) =
            if post.handoff_path.is_none() && post.text.chars().count() > LONG_MESSAGE_CHARS {
                let handoffs = root.join("handoffs");
                std::fs::create_dir_all(&handoffs)?;
                let doc_path = handoffs.join(format!("{}-{seq}.md", post.channel));
                std::fs::write(&doc_path, &post.text)?;
                let preview: String = post.text.chars().take(240).collect();
                (
                    format!("{}…\nHandoff: {}", preview.trim_end(), doc_path.display()),
                    Some(doc_path.display().to_string()),
                )
            } else {
                (post.text.clone(), post.handoff_path.clone())
            };
        let record = BusRecord {
            seq,
            at_ms,
            from: post.from.clone(),
            agent: post.agent.clone(),
            role: post.role.clone(),
            reply_to: post.reply_to.clone(),
            text: body.clone(),
            handoff_path: handoff_path.clone(),
        };
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        serde_json::to_writer(&mut file, &record)?;
        file.write_all(b"\n")?;
        Ok(MailboxMessage {
            id: seq.to_string(),
            adapter_id: config.id.clone(),
            channel: post.channel.clone(),
            seq,
            from: record.from,
            agent: record.agent,
            role: record.role,
            reply_to: record.reply_to,
            text: body,
            handoff_path,
            at_text: None,
            at_ms,
        })
    })();
    let _ = lock.unlock();
    outcome
}

fn fs_bus_root(config: &MailboxAdapterConfig, project_cwd: Option<&Path>) -> Option<PathBuf> {
    match &config.transport {
        AdapterTransport::Filesystem {
            root,
            format: FilesystemFormat::JsonlBus,
        } => Some(expand_user_path(
            root.as_deref().unwrap_or("~/.rebon/shared-bus"),
            project_cwd,
        )),
        _ => None,
    }
}

fn read_fs_bus_records(path: &Path) -> Result<Vec<BusRecord>> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut records = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<BusRecord>(&line) {
            records.push(rec);
        }
    }
    Ok(records)
}

fn validate_channel_name(channel: &str) -> Result<()> {
    let trimmed = channel.trim();
    if trimmed.is_empty()
        || trimmed.len() > 80
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("invalid channel name `{channel}`");
    }
    Ok(())
}
