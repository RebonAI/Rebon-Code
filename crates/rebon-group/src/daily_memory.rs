//! Daily Auto-Memory engine (Obsidian Daily Notes + consolidation + team promotion).
//!
//! Incrementally collects each day's new activity across a project's groups
//! (log entries, handoff docs, newly saved group memories, and optional session
//! excerpts), builds a concise consolidation prompt for the user's configured
//! compaction/summary Provider, and materializes:
//!
//! 1. `<VaultRoot>/Daily/YYYY-MM-DD.md` — structured Obsidian-compatible daily
//!    note with YAML frontmatter and `[[wikilinks]]` to groups/topics/team.
//! 2. Pending team-memory promotion candidates in
//!    `<VaultRoot>/.rebon-memory/candidates.json` (or direct writes into
//!    `Team/` when `auto_promote_team` is enabled).
//! 3. Updated incremental cursor `<VaultRoot>/.rebon-memory/daily_cursor.json`
//!    so repeated runs only consume delta activity (zero API calls when idle).

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::adapters::{MemoryKind, MemoryScope};
use crate::memory_vault::{
    add_candidates, normalize_project_key, refresh_vault_index, resolve_vault_paths, safe_slug,
    save_vault_memory, ymd_from_ms, MemoryCandidate, VaultSaveRequest,
};
use crate::model::EntryKind;
use crate::store::{dir_is_within, now_ms, same_dir, write_json, GroupStore};

const META_DIR: &str = ".rebon-memory";
const DAILY_CURSOR_FILE: &str = "daily_cursor.json";
const DAILY_REQUESTS_DIR: &str = "daily_digest_requests";
const DAILY_LOCK: &str = "daily_digest.lock";
const MAX_PROMPT_CHARS: usize = 24_000;

static NEXT_DAILY_REQ_SEQ: AtomicU64 = AtomicU64::new(0);

/// Incremental cursor persisted per project vault so daily consolidation never
/// re-processes already-digested group entries.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyMemoryCursor {
    /// Highest group log `seq` already consolidated, keyed by `group_id`.
    #[serde(default)]
    pub group_last_seq: BTreeMap<String, u64>,
    /// Last date (`YYYY-MM-DD`) a daily note was generated/updated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_digest_date: Option<String>,
    /// Unix ms of last successful daily consolidation.
    #[serde(default)]
    pub last_run_at_ms: u64,
}

/// One group's new activity collected for a daily digest run.
#[derive(Clone, Debug, Default)]
pub struct GroupDailySlice {
    pub group_id: String,
    pub group_name: String,
    pub highest_seq: u64,
    pub entries: Vec<String>,
    pub new_memories: Vec<String>,
}

/// Incremental activity bundle collected across a project for `date`.
#[derive(Clone, Debug, Default)]
pub struct DailyActivityBundle {
    pub project_cwd: String,
    pub date: String,
    pub groups: Vec<GroupDailySlice>,
    pub extra_session_notes: Vec<String>,
    pub total_items: usize,
}

/// Structured candidate parsed from the Provider's daily consolidation response.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedTeamCandidate {
    #[serde(default)]
    pub kind: Option<String>,
    pub text: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub source_group: Option<String>,
}

/// Structured output produced by the daily consolidation LLM pass (with a clean
/// fallback when a model replies in raw Markdown instead of JSON).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyDigestPayload {
    pub summary_markdown: String,
    #[serde(default)]
    pub highlights: Vec<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub team_candidates: Vec<ParsedTeamCandidate>,
}

/// Outcome returned after applying a daily digest to disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyDigestOutcome {
    pub date: String,
    pub file_path: String,
    pub items_digested: usize,
    pub candidates_added: usize,
    pub auto_promoted: usize,
    pub provider: String,
    pub model: String,
}

/// On-disk trigger written by MCP tools (`memory_daily_digest`) so the desktop
/// app runs the Provider-backed daily consolidation immediately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyDigestTrigger {
    pub id: String,
    pub project_cwd: String,
    pub date: String,
    pub requested_at_ms: u64,
}

/// Loads the incremental daily cursor for `project_cwd`.
pub fn load_daily_cursor(store: &GroupStore, project_cwd: &str) -> DailyMemoryCursor {
    let cfg = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &cfg, Some(project_cwd));
    let path = resolved.project_root.join(META_DIR).join(DAILY_CURSOR_FILE);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Reads an existing `Daily/<date>.md` note if present.
pub fn read_daily_note(store: &GroupStore, project_cwd: &str, date: &str) -> Option<(PathBuf, String)> {
    let cfg = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &cfg, Some(project_cwd));
    let path = resolved.project_root.join("Daily").join(format!("{date}.md"));
    let text = std::fs::read_to_string(&path).ok()?;
    Some((path, text))
}

/// Collects all un-digested group entries and memories for `project_cwd` on
/// `date` (or since the last daily cursor).
pub fn collect_daily_activity(
    store: &GroupStore,
    project_cwd: &str,
    date: Option<&str>,
    extra_session_notes: Vec<String>,
) -> Result<DailyActivityBundle> {
    let target_date = date
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| ymd_from_ms(now_ms()));
    let cursor = load_daily_cursor(store, project_cwd);
    let all_groups = store.list().unwrap_or_default();
    let mut slices = Vec::new();
    let mut total_items = 0usize;

    for group in all_groups {
        if !same_dir(project_cwd, &group.cwd) && !dir_is_within(project_cwd, &group.cwd) {
            continue;
        }
        let after_seq = cursor.group_last_seq.get(&group.id).copied().unwrap_or(0);
        let entries = store.entries_after(&group.id, after_seq).unwrap_or_default();
        if entries.is_empty() {
            continue;
        }
        let highest_seq = entries.last().map_or(after_seq, |e| e.seq);
        let mut lines = Vec::new();
        let mut mems = Vec::new();
        for entry in &entries {
            match entry.kind {
                EntryKind::Join | EntryKind::Leave => continue,
                EntryKind::Memory => {
                    if !entry.is_retirement() {
                        mems.push(format!("#{} ({}): {}", entry.seq, entry.from, entry.text.trim()));
                        total_items += 1;
                    }
                }
                EntryKind::Request | EntryKind::Reply | EntryKind::Note => {
                    let snippet: String = entry.text.trim().chars().take(480).collect();
                    if !snippet.is_empty() {
                        lines.push(format!(
                            "[#{} {} {} -> {}] {}",
                            entry.seq,
                            entry.kind.as_str(),
                            entry.from,
                            entry.to.as_deref().unwrap_or("all"),
                            snippet
                        ));
                        total_items += 1;
                    }
                }
            }
        }
        if !lines.is_empty() || !mems.is_empty() {
            slices.push(GroupDailySlice {
                group_id: group.id,
                group_name: group.name,
                highest_seq,
                entries: lines,
                new_memories: mems,
            });
        }
    }

    total_items += extra_session_notes.len();
    Ok(DailyActivityBundle {
        project_cwd: project_cwd.to_string(),
        date: target_date,
        groups: slices,
        extra_session_notes,
        total_items,
    })
}

/// Builds `(system_prompt, user_prompt)` for the user's selected compaction
/// Provider to generate a structured daily memory note + team candidates.
pub fn build_daily_memory_prompt(
    bundle: &DailyActivityBundle,
    existing_daily_note: Option<&str>,
) -> (String, String) {
    let system = "You are Rebon's Daily Auto-Memory consolidator. Distill today's multi-agent group and session activity into a clean, concise Obsidian-friendly daily memory note and extract only genuinely durable project/team facts as promotion candidates. Output ONLY valid JSON matching:\n\
{\n\
  \"summaryMarkdown\": \"concise structured markdown sections (## 今日进展 / ## 关键决策 / ## 踩坑与教训 / ## 后续跟进)\",\n\
  \"highlights\": [\"1-line key takeaway\"],\n\
  \"topics\": [\"short-topic-tag\"],\n\
  \"teamCandidates\": [\n\
    { \"kind\": \"rule|fact|preference|reference|procedure|episode\", \"text\": \"self-contained durable team memory\", \"tags\": [\"tag\"], \"why\": \"why it lasts\", \"sourceGroup\": \"group name\" }\n\
  ]\n\
}\n\
Keep it factual, preserve exact file paths/commands/decisions, omit chatter, and never fabricate facts.".to_string();

    let mut user = String::new();
    user.push_str(&format!(
        "Project: {}\nDate: {}\n\n",
        bundle.project_cwd, bundle.date
    ));
    if let Some(prev) = existing_daily_note.filter(|s| !s.trim().is_empty()) {
        let clip: String = prev.chars().take(3_000).collect();
        user.push_str("## Existing Daily Note (merge new incremental updates cleanly)\n");
        user.push_str(&clip);
        user.push_str("\n\n");
    }
    for slice in &bundle.groups {
        user.push_str(&format!("## Group: {} ({})\n", slice.group_name, slice.group_id));
        if !slice.new_memories.is_empty() {
            user.push_str("### Group Memories Saved Today\n");
            for m in &slice.new_memories {
                user.push_str("- ");
                user.push_str(m);
                user.push('\n');
            }
        }
        if !slice.entries.is_empty() {
            user.push_str("### Activity Delta\n");
            for line in &slice.entries {
                user.push_str("- ");
                user.push_str(line);
                user.push('\n');
            }
        }
        user.push('\n');
    }
    if !bundle.extra_session_notes.is_empty() {
        user.push_str("## Direct / Resident Bot Session Notes\n");
        for note in &bundle.extra_session_notes {
            user.push_str("- ");
            user.push_str(note);
            user.push('\n');
        }
    }
    if user.chars().count() > MAX_PROMPT_CHARS {
        user = user.chars().take(MAX_PROMPT_CHARS).collect();
        user.push_str("\n...(truncated)\n");
    }
    (system, user)
}

/// Parses the Provider response into [`DailyDigestPayload`], tolerating fenced
/// JSON blocks or raw Markdown fallback.
pub fn parse_daily_digest_response(raw: &str) -> DailyDigestPayload {
    let trimmed = raw.trim();
    let json_slice = extract_json_object(trimmed).unwrap_or(trimmed);
    if let Ok(parsed) = serde_json::from_str::<DailyDigestPayload>(json_slice) {
        if !parsed.summary_markdown.trim().is_empty() {
            return parsed;
        }
    }
    DailyDigestPayload {
        summary_markdown: trimmed.to_string(),
        highlights: Vec::new(),
        topics: Vec::new(),
        team_candidates: Vec::new(),
    }
}

fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// Writes/merges `Daily/<date>.md`, processes team-memory promotion candidates,
/// advances the incremental cursor, and refreshes `INDEX.md`.
pub fn apply_daily_digest(
    store: &GroupStore,
    bundle: &DailyActivityBundle,
    payload: &DailyDigestPayload,
    provider: &str,
    model: &str,
) -> Result<DailyDigestOutcome> {
    let cfg = store.memory_vault_config().unwrap_or_default();
    let resolved = resolve_vault_paths(store, &cfg, Some(&bundle.project_cwd));
    let daily_dir = resolved.project_root.join("Daily");
    std::fs::create_dir_all(&daily_dir)?;
    let path = daily_dir.join(format!("{}.md", bundle.date));
    let now = now_ms();

    let mut group_links: Vec<String> = Vec::new();
    let mut group_names: Vec<String> = Vec::new();
    for g in &bundle.groups {
        group_names.push(g.group_name.clone());
        group_links.push(format!(
            "[[Groups/{}/MEMORY|{}]]",
            safe_slug(&g.group_id, "group"),
            g.group_name
        ));
    }
    let mut topic_tags: Vec<String> = payload
        .topics
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if !topic_tags.iter().any(|t| t == "daily-memory") {
        topic_tags.push("daily-memory".to_string());
    }

    let mut md = String::new();
    md.push_str("---\n");
    md.push_str(&format!("date: {}\n", bundle.date));
    md.push_str("type: daily-memory\n");
    md.push_str(&format!("project: \"{}\"\n", bundle.project_cwd.replace('"', "\\\"")));
    md.push_str(&format!("provider: {provider}\n"));
    md.push_str(&format!("model: {model}\n"));
    md.push_str(&format!("tags: [{}]\n", topic_tags.join(", ")));
    if !group_names.is_empty() {
        md.push_str(&format!("groups: [{}]\n", group_names.join(", ")));
    }
    md.push_str(&format!("updated_at_ms: {now}\n"));
    md.push_str("---\n\n");
    md.push_str(&format!("# Daily Memory · {}\n\n", bundle.date));

    if resolved.obsidian_mode {
        md.push_str("Index: [[INDEX]] · [[Team/MEMORY]]\n");
        if !group_links.is_empty() {
            md.push_str(&format!("Groups: {}\n", group_links.join(" · ")));
        }
        let topic_links: Vec<String> = payload
            .topics
            .iter()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("[[Topics/{}]]", safe_slug(t, "topic")))
            .collect();
        if !topic_links.is_empty() {
            md.push_str(&format!("Topics: {}\n", topic_links.join(" · ")));
        }
        md.push('\n');
    }

    if !payload.highlights.is_empty() {
        md.push_str("## Highlights\n\n");
        for item in &payload.highlights {
            let line = item.trim();
            if !line.is_empty() {
                md.push_str(&format!("- {line}\n"));
            }
        }
        md.push('\n');
    }

    md.push_str(payload.summary_markdown.trim());
    md.push('\n');

    std::fs::write(&path, md)?;

    // Process team-memory promotion candidates.
    let mut auto_promoted = 0usize;
    let mut queued_candidates: Vec<MemoryCandidate> = Vec::new();
    for (idx, cand) in payload.team_candidates.iter().enumerate() {
        let text = cand.text.trim();
        if text.is_empty() {
            continue;
        }
        let kind = cand
            .kind
            .as_deref()
            .map(MemoryKind::parse)
            .unwrap_or(MemoryKind::Fact);
        if resolved.auto_promote_team {
            if save_vault_memory(
                store,
                VaultSaveRequest {
                    id: None,
                    scope: MemoryScope::Project,
                    kind,
                    text: text.to_string(),
                    tags: cand.tags.clone(),
                    why: cand
                        .why
                        .clone()
                        .or_else(|| Some(format!("daily auto-memory {}", bundle.date))),
                    project: Some(bundle.project_cwd.clone()),
                    group_id: None,
                    group_name: None,
                    author: Some("daily-memory".to_string()),
                    agent: Some("rebon".to_string()),
                    supersedes: None,
                    links: vec![format!("Daily/{}", bundle.date)],
                    evidence: cand.source_group.clone(),
                },
            )
            .is_ok()
            {
                auto_promoted += 1;
            }
        } else {
            queued_candidates.push(MemoryCandidate {
                id: format!("cand-{}-{now:x}-{idx}", bundle.date),
                date: bundle.date.clone(),
                kind,
                text: text.to_string(),
                tags: cand.tags.clone(),
                why: cand.why.clone(),
                source_group: cand.source_group.clone(),
                created_at_ms: now,
            });
        }
    }
    let candidates_added = if queued_candidates.is_empty() {
        0
    } else {
        add_candidates(store, &bundle.project_cwd, queued_candidates)?
    };

    // Advance incremental cursor.
    let mut cursor = load_daily_cursor(store, &bundle.project_cwd);
    for slice in &bundle.groups {
        let entry = cursor
            .group_last_seq
            .entry(slice.group_id.clone())
            .or_insert(0);
        if slice.highest_seq > *entry {
            *entry = slice.highest_seq;
        }
    }
    cursor.last_digest_date = Some(bundle.date.clone());
    cursor.last_run_at_ms = now;
    let meta = resolved.project_root.join(META_DIR);
    std::fs::create_dir_all(&meta)?;
    write_json(&meta.join(DAILY_CURSOR_FILE), &cursor)?;

    let _ = refresh_vault_index(store, &bundle.project_cwd);

    Ok(DailyDigestOutcome {
        date: bundle.date.clone(),
        file_path: path.display().to_string(),
        items_digested: bundle.total_items,
        candidates_added,
        auto_promoted,
        provider: provider.to_string(),
        model: model.to_string(),
    })
}

/// Deterministic zero-LLM fallback digest (used when no Provider is configured
/// or in offline mode so daily notes still materialize cleanly).
pub fn build_offline_fallback_digest(bundle: &DailyActivityBundle) -> DailyDigestPayload {
    let mut md = String::new();
    let mut highlights = Vec::new();
    for slice in &bundle.groups {
        md.push_str(&format!("## {}\n\n", slice.group_name));
        for mem in &slice.new_memories {
            md.push_str(&format!("- [记忆] {mem}\n"));
            if highlights.len() < 5 {
                highlights.push(format!("{}: {mem}", slice.group_name));
            }
        }
        for line in slice.entries.iter().take(12) {
            md.push_str(&format!("- {line}\n"));
        }
        md.push('\n');
    }
    if !bundle.extra_session_notes.is_empty() {
        md.push_str("## Sessions\n\n");
        for note in &bundle.extra_session_notes {
            md.push_str(&format!("- {note}\n"));
        }
    }
    DailyDigestPayload {
        summary_markdown: md,
        highlights,
        topics: Vec::new(),
        team_candidates: Vec::new(),
    }
}

/// Queues an on-demand daily digest request for the desktop app to execute with
/// the user's configured Provider.
pub fn enqueue_daily_digest_trigger(
    store: &GroupStore,
    project_cwd: &str,
    date: Option<&str>,
) -> Result<DailyDigestTrigger> {
    let now = now_ms();
    let seq = NEXT_DAILY_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let trigger = DailyDigestTrigger {
        id: format!("daily-{now}-{seq}"),
        project_cwd: normalize_project_key(project_cwd),
        date: date
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| ymd_from_ms(now)),
        requested_at_ms: now,
    };
    with_daily_lock(store, || {
        let dir = store.root().join(DAILY_REQUESTS_DIR);
        std::fs::create_dir_all(&dir)?;
        write_json(&dir.join(format!("{}.json", trigger.id)), &trigger)?;
        Ok(trigger)
    })
}

/// Consumes and deletes all pending daily digest triggers.
pub fn drain_daily_digest_triggers(store: &GroupStore) -> Vec<DailyDigestTrigger> {
    let dir = store.root().join(DAILY_REQUESTS_DIR);
    if !dir.is_dir() {
        return Vec::new();
    }
    with_daily_lock(store, || {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(Vec::new());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(trigger) = serde_json::from_str::<DailyDigestTrigger>(&text) {
                    out.push(trigger);
                }
            }
            let _ = std::fs::remove_file(&path);
        }
        out.sort_by_key(|t| t.requested_at_ms);
        Ok(out)
    })
    .unwrap_or_default()
}

fn with_daily_lock<T>(store: &GroupStore, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(store.root())?;
    let lock_path = store.root().join(DAILY_LOCK);
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    lock.lock_exclusive()?;
    let res = f();
    let _ = lock.unlock();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_vault::list_candidates;
    use crate::model::{Delivery, Member};
    use crate::store::Draft;

    #[test]
    fn daily_memory_collects_delta_writes_obsidian_note_and_queues_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path().join("groups"));
        let project = dir.path().join("repo");
        std::fs::create_dir_all(&project).unwrap();
        let project_str = project.to_string_lossy().into_owned();

        let group = store.create("Auth Squad", &project_str).unwrap();
        let member = Member {
            agent: "codex".into(),
            session_id: "s1".into(),
            alias: "Coder".into(),
            role: None,
            delivery: Delivery::Auto,
            joined_at_ms: 0,
        };
        store.join(&group.id, member.clone()).unwrap();
        store
            .append(
                &group.id,
                &member.key(),
                Draft {
                    kind: EntryKind::Note,
                    to: Some("all".into()),
                    re: None,
                    supersedes: None,
                    text: "Migrated session cookies to HttpOnly + SameSite=Lax".into(),
                },
            )
            .unwrap();
        store
            .append(
                &group.id,
                &member.key(),
                Draft {
                    kind: EntryKind::Memory,
                    to: None,
                    re: None,
                    supersedes: None,
                    text: "Auth cookies must use SameSite=Lax".into(),
                },
            )
            .unwrap();

        let bundle = collect_daily_activity(&store, &project_str, Some("2026-12-28"), Vec::new())
            .unwrap();
        assert_eq!(bundle.total_items, 2);
        assert_eq!(bundle.groups.len(), 1);

        let payload = parse_daily_digest_response(
            r###"```json
            {
              "summaryMarkdown": "## 今日进展\n\n- 完成 Cookie 安全加固。",
              "highlights": ["Cookie 迁移至 HttpOnly + SameSite=Lax"],
              "topics": ["auth", "security"],
              "teamCandidates": [
                {
                  "kind": "rule",
                  "text": "All auth cookies must set HttpOnly and SameSite=Lax",
                  "tags": ["auth"],
                  "why": "Security baseline",
                  "sourceGroup": "Auth Squad"
                }
              ]
            }
            ```"###,
        );

        let outcome =
            apply_daily_digest(&store, &bundle, &payload, "openai", "gpt-5-mini").unwrap();
        assert_eq!(outcome.items_digested, 2);
        assert_eq!(outcome.candidates_added, 1);
        assert_eq!(outcome.auto_promoted, 0);

        let (_, md) = read_daily_note(&store, &project_str, "2026-12-28").unwrap();
        assert!(md.contains("date: 2026-12-28"));
        assert!(md.contains("[[Topics/auth]]"));
        assert!(md.contains("Cookie 安全加固"));

        let cands = list_candidates(&store, Some(&project_str)).unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].kind, MemoryKind::Rule);

        // Incremental cursor prevents re-processing the same entries.
        let second =
            collect_daily_activity(&store, &project_str, Some("2026-12-28"), Vec::new()).unwrap();
        assert_eq!(second.total_items, 0);
    }
}
