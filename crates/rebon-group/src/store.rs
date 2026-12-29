//! The group files and the lock every change is made under.
//!
//! One exclusive lock per group (`lock`, taken with `fs2` as the job store
//! does) covers `group.json`, `log.jsonl` and `cursors.json` together: a
//! join is a member and an entry, an append is an entry and a sequence
//! number, and neither may be half done when another process looks.
//! Readers take it too — it is held for a few file operations, and a reader
//! that skipped it could see a line being written.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::model::{
    open_requests_to, Entry, EntryKind, Group, GroupCollabProfile, Handoff, Member, MemberKey, Via,
    Warmth, ALL, USER,
};

const GROUP_FILE: &str = "group.json";
const LOG_FILE: &str = "log.jsonl";
const CURSORS_FILE: &str = "cursors.json";
const DELIVERIES_FILE: &str = "deliveries.jsonl";
const MEMORY_FILE: &str = "MEMORY.md";
const LOCK_FILE: &str = "lock";
/// The requests whose askers wait for the reply in the turn they are in
/// ([`GroupStore::append_awaited`]): request id → the asker's alias.
const AWAITS_FILE: &str = "awaits.json";

/// The groups under one root (`<config home>/groups`).
#[derive(Clone, Debug)]
pub struct GroupStore {
    root: PathBuf,
}

/// What a member has had of the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    /// The last entry pushed to it as an attachment.
    pub delivered: u64,
    /// The last entry it read from its inbox.
    pub read: u64,
    /// Whether its context has had the group's briefing: who is in it, how
    /// the memory is kept, and the memory as it stood. A new member has
    /// not; a hook that starts a fresh context asks for it again anyway.
    #[serde(default)]
    pub briefed: bool,
    /// The last memory fact its context was handed in full. Kept apart from
    /// `delivered`, which a channel that only names a request (the app
    /// typing into a terminal) moves past facts it never showed.
    #[serde(default)]
    pub memory: u64,
}

/// An entry before it has a place in the log.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub kind: EntryKind,
    pub to: Option<String>,
    pub re: Option<String>,
    pub supersedes: Option<u64>,
    pub text: String,
}

/// What a member's inbox held.
#[derive(Clone, Debug, PartialEq)]
pub struct Inbox {
    pub entries: Vec<Entry>,
    /// The log's last seq when it was read; the read cursor moves here.
    pub last_seq: u64,
}

/// A member's place handed to a new session ([`GroupStore::hand_over`]).
#[derive(Clone, Debug, PartialEq)]
pub struct HandOver {
    /// The group with the successor in the place.
    pub group: Group,
    /// The member as it was before: the session that left.
    pub previous: Member,
    /// The requests to the alias still waiting for an answer, oldest first.
    pub open: Vec<Entry>,
    /// Structured Markdown handover document written under `<group>/handoffs/`.
    pub handover_doc: Option<PathBuf>,
}

/// `group.json` plus the bookkeeping only the store reads.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GroupFile {
    #[serde(flatten)]
    group: Group,
    #[serde(default)]
    last_seq: u64,
}

impl GroupStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// The group's directory on disk (`<root>/<id>`), validated against traversal.
    pub fn group_dir(&self, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        Ok(self.dir(id))
    }

    /// The group's memory as a document, for agents that read files.
    pub fn memory_path(&self, id: &str) -> PathBuf {
        self.dir(id).join(MEMORY_FILE)
    }

    /// The group's live overview document (`GROUP.md`).
    pub fn group_doc_path(&self, id: &str) -> PathBuf {
        self.dir(id).join(crate::handoff_doc::GROUP_DOC_FILE)
    }

    /// Subdirectory holding structured Markdown handoff documents (`handoffs/`).
    pub fn handoffs_dir(&self, id: &str) -> PathBuf {
        self.dir(id).join(crate::handoff_doc::HANDOFFS_DIR)
    }

    /// Expected path for a request's handoff document (`handoffs/<id>.md`),
    /// returning `None` when `group_id` or `request_id` is invalid.
    pub fn handoff_doc_path(&self, group_id: &str, request_id: &str) -> Option<PathBuf> {
        if check_id(group_id).is_err() || !crate::handoff_doc::is_safe_doc_id(request_id) {
            return None;
        }
        Some(self.handoffs_dir(group_id).join(format!("{request_id}.md")))
    }

    /// Path to `handoffs/<request_id>.md` when that document exists on disk.
    pub fn existing_handoff_doc(&self, group_id: &str, request_id: &str) -> Option<PathBuf> {
        let path = self.handoff_doc_path(group_id, request_id)?;
        path.is_file().then_some(path)
    }

    /// Ensures `<group>/GROUP.md` exists on disk (migrating older group dirs on demand).
    pub fn ensure_group_doc(&self, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        let path = self.group_doc_path(id);
        if path.is_file() {
            return Ok(path);
        }
        self.refresh_group_doc(id)?;
        Ok(path)
    }

    /// Rebuilds `<group>/GROUP.md` under the group lock.
    pub(crate) fn refresh_group_doc(&self, id: &str) -> Result<()> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let file = read_group_file(&dir.join(GROUP_FILE))?;
            sync_group_doc_locked(&dir, &file.group)
        })
    }

    /// Writes or updates `<group>/handoffs/<id>.md` for a task / request with
    /// explicit runtime access and reply channel metadata.
    pub fn write_task_handoff(
        &self,
        group_id: &str,
        entry: &Entry,
        access: Option<crate::assign::Access>,
        reply_via: crate::render::AnswerBy,
        kind_label: &str,
    ) -> Result<PathBuf> {
        self.write_task_handoff_with_workspace(group_id, entry, access, reply_via, kind_label, None)
    }

    /// Writes or updates `<group>/handoffs/<id>.md` with optional isolated
    /// Git worktree and cross-agent review metadata.
    pub fn write_task_handoff_with_workspace(
        &self,
        group_id: &str,
        entry: &Entry,
        access: Option<crate::assign::Access>,
        reply_via: crate::render::AnswerBy,
        kind_label: &str,
        workspace: Option<&crate::handoff_doc::HandoffWorkspaceMeta>,
    ) -> Result<PathBuf> {
        check_id(group_id)?;
        if !entry
            .id
            .as_deref()
            .is_some_and(crate::handoff_doc::is_safe_doc_id)
        {
            bail!("entry has no valid request id for a handoff doc");
        }
        self.with_lock(group_id, || {
            let dir = self.dir(group_id);
            let file = read_group_file(&dir.join(GROUP_FILE))?;
            sync_group_doc_locked(&dir, &file.group)?;
            write_task_handoff_locked(
                &dir,
                &file.group,
                entry,
                access,
                reply_via,
                kind_label,
                workspace,
            )
        })
    }

    /// Reads optional worktree/review metadata from an existing handoff doc.
    pub fn read_handoff_workspace(
        &self,
        group_id: &str,
        request_id: &str,
    ) -> Option<crate::handoff_doc::HandoffWorkspaceMeta> {
        let path = self.existing_handoff_doc(group_id, request_id)?;
        let content = std::fs::read_to_string(path).ok()?;
        Some(crate::handoff_doc::parse_handoff_workspace(&content))
    }

    /// Marks an existing handoff document as `withdrawn` when the asker cancels.
    pub fn mark_handoff_withdrawn(&self, group_id: &str, request_id: &str) -> Result<()> {
        check_id(group_id)?;
        if !crate::handoff_doc::is_safe_doc_id(request_id) {
            return Ok(());
        }
        self.with_lock(group_id, || {
            let dir = self.dir(group_id);
            mark_handoff_status_locked(
                &dir,
                request_id,
                crate::handoff_doc::HandoffStatus::Withdrawn,
            )
        })
    }

    /// Starts a group named `name` for the project at `cwd`. A project has
    /// one group of a name.
    pub fn create(&self, name: &str, cwd: &str) -> Result<Group> {
        self.create_with_collab(name, cwd, GroupCollabProfile::default())
    }

    /// Starts a group named `name` for `cwd` with explicit memory & channel
    /// auto-routing bindings.
    pub fn create_with_collab(
        &self,
        name: &str,
        cwd: &str,
        collab: GroupCollabProfile,
    ) -> Result<Group> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a group needs a name");
        }
        if self.find(cwd, name)?.is_some() {
            bail!("this project already has a group named `{name}`");
        }
        let now = now_ms();
        let id = self.claim_dir(&format!("g{now:x}{:04x}", std::process::id() & 0xffff))?;
        let group = Group {
            id: id.clone(),
            name: name.to_string(),
            cwd: cwd.to_string(),
            created_at_ms: now,
            members: Vec::new(),
            warmth: Warmth::default(),
            collab,
        };
        self.with_lock(&id, || {
            let dir = self.dir(&id);
            write_json(
                &dir.join(GROUP_FILE),
                &GroupFile {
                    group: group.clone(),
                    last_seq: 0,
                },
            )?;
            sync_group_doc_locked(&dir, &group)?;
            Ok(())
        })?;
        Ok(group)
    }

    /// Updates the group's memory namespace and mailbox channel auto-routing
    /// bindings under the group lock.
    pub fn set_collab(&self, group_id: &str, collab: GroupCollabProfile) -> Result<Group> {
        check_id(group_id)?;
        self.with_lock(group_id, || {
            let dir = self.dir(group_id);
            let mut file = read_group_file(&dir.join(GROUP_FILE))?;
            file.group.collab = collab;
            write_json(&dir.join(GROUP_FILE), &file)?;
            sync_group_doc_locked(&dir, &file.group)?;
            Ok(file.group)
        })
    }

    /// Makes the directory of a new group and returns its id: `base`, or
    /// `base` with a count after it when that is taken. The id is the clock's
    /// millisecond and the process, so two groups made in the same
    /// millisecond by one process had the same one, and the second wrote over
    /// the first. Making the directory is the claim, so two cannot win it.
    fn claim_dir(&self, base: &str) -> Result<String> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("failed to create {}", self.root.display()))?;
        let mut id = base.to_string();
        for n in 1u32.. {
            match std::fs::create_dir(self.dir(&id)) {
                Ok(()) => return Ok(id),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && n < 4096 => {
                    id = format!("{base}-{n:x}");
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("failed to create {}", self.dir(&id).display()));
                }
            }
        }
        unreachable!("the loop returns")
    }

    /// Every group, oldest first. A directory without a readable
    /// `group.json` is skipped: it is being created, or it is not a group.
    pub fn list(&self) -> Result<Vec<Group>> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to list {}", self.root.display()));
            }
        };
        let mut groups: Vec<Group> = entries
            .flatten()
            .filter_map(|entry| read_group_file(&entry.path().join(GROUP_FILE)).ok())
            .map(|file| file.group)
            .collect();
        groups.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then(a.id.cmp(&b.id)));
        Ok(groups)
    }

    pub fn load(&self, id: &str) -> Result<Group> {
        check_id(id)?;
        Ok(read_group_file(&self.dir(id).join(GROUP_FILE))?.group)
    }

    /// The project's group called `name_or_id` (by name, case-insensitively,
    /// or by id).
    pub fn find(&self, cwd: &str, name_or_id: &str) -> Result<Option<Group>> {
        let wanted = name_or_id.trim();
        Ok(self.list()?.into_iter().find(|group| {
            group.id == wanted
                || (same_dir(&group.cwd, cwd) && group.name.eq_ignore_ascii_case(wanted))
        }))
    }

    /// Renames the group. A project still has one group of a name.
    pub fn rename(&self, id: &str, name: &str) -> Result<Group> {
        check_id(id)?;
        let name = name.trim();
        if name.is_empty() {
            bail!("a group needs a name");
        }
        let cwd = self.load(id)?.cwd;
        if let Some(other) = self.find(&cwd, name)? {
            if other.id != id {
                bail!("this project already has a group named `{name}`");
            }
        }
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            file.group.name = name.to_string();
            write_json(&path, &file)?;
            let memory = effective_memory(read_log(&dir)?);
            write_text(&dir.join(MEMORY_FILE), &render_memory(&file.group, &memory))?;
            sync_group_doc_locked(&dir, &file.group)?;
            Ok(file.group)
        })
    }

    /// Deletes the group: its members, log, cursors and memory. The sessions
    /// that were in it are untouched; they are simply in no group.
    ///
    /// `group.json` goes first, under the lock, so every reader stops seeing
    /// the group at once; the rest of the directory is removed after, and a
    /// file another process still holds open only delays that.
    pub fn delete(&self, id: &str) -> Result<()> {
        check_id(id)?;
        let dir = self.dir(id);
        self.with_lock(id, || {
            std::fs::remove_file(dir.join(GROUP_FILE))
                .with_context(|| format!("failed to remove {}", dir.join(GROUP_FILE).display()))
        })?;
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// The group `key` is in. A session is in at most one.
    pub fn group_of(&self, key: &MemberKey) -> Result<Option<Group>> {
        Ok(self
            .list()?
            .into_iter()
            .find(|group| group.member(key).is_some()))
    }

    /// Adds `member` to the group and logs it. Joining a group it is already
    /// in returns that membership unchanged; being in another group, asking
    /// for an alias someone else has, or being an agent program switched out
    /// of groups ([`crate::agents`]) is refused.
    pub fn join(&self, id: &str, member: Member) -> Result<(Group, Option<Entry>)> {
        check_id(id)?;
        if !self.agent_policy()?.allows(&member.agent) {
            bail!(
                "{} is switched out of agent groups (Rebon desktop: Settings > Groups)",
                member.agent
            );
        }
        let key = member.key();
        if let Some(other) = self.group_of(&key)? {
            if other.id == id {
                return Ok((other, None));
            }
            bail!(
                "this session is already in group `{}`; leave it first",
                other.name
            );
        }
        let alias = member.alias.trim().to_string();
        if alias.is_empty() || alias.eq_ignore_ascii_case(ALL) || alias.eq_ignore_ascii_case(USER) {
            bail!("`{alias}` cannot be an alias");
        }
        self.with_lock(id, || {
            let path = self.dir(id).join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            if file.group.member_by_alias(&alias).is_some() {
                bail!("`{alias}` is taken in this group; pick another alias");
            }
            let member = Member { alias, ..member };
            let text = format!("{} joined ({})", member.alias, member.agent);
            let from = member.alias.clone();
            file.group.members.push(member);
            let entry = self.append_locked(
                id,
                &mut file,
                &from,
                Draft {
                    kind: EntryKind::Join,
                    to: None,
                    re: None,
                    supersedes: None,
                    text,
                },
            )?;
            write_json(&path, &file)?;
            // Everything already said is history, not news: a new member
            // starts with nothing unread.
            let mut cursors = read_cursors(&self.dir(id))?;
            cursors.insert(
                key.as_string(),
                Cursor {
                    delivered: entry.seq,
                    read: entry.seq,
                    ..Cursor::default()
                },
            );
            write_json(&self.dir(id).join(CURSORS_FILE), &cursors)?;
            sync_group_doc_locked(&self.dir(id), &file.group)?;
            Ok((file.group, Some(entry)))
        })
    }

    /// Takes `key` out of the group and logs it. The requests to it that it
    /// never answered go too: no one is left to answer them, and a later
    /// member given the same alias must not inherit them. The leave entry
    /// names them, so whoever asked knows to ask again elsewhere.
    pub fn leave(&self, id: &str, key: &MemberKey) -> Result<Option<Entry>> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(index) = file.group.members.iter().position(|m| m.key() == *key) else {
                return Ok(None);
            };
            let member = file.group.members.remove(index);
            let log = read_log(&dir)?;
            let open: Vec<&Entry> = open_requests_to(&log, &member.alias);
            let mut text = format!("{} left", member.alias);
            if !open.is_empty() {
                let ids: Vec<&str> = open
                    .iter()
                    .filter_map(|entry| entry.id.as_deref())
                    .collect();
                text.push_str(&format!(
                    "; its unanswered requests were withdrawn: {}",
                    ids.join(", ")
                ));
                let seqs: Vec<u64> = open.iter().map(|entry| entry.seq).collect();
                drop_entries(&dir, &seqs)?;
            }
            let entry = self.append_locked(
                id,
                &mut file,
                &member.alias,
                Draft {
                    kind: EntryKind::Leave,
                    to: None,
                    re: None,
                    supersedes: None,
                    text,
                },
            )?;
            write_json(&path, &file)?;
            let mut cursors = read_cursors(&dir)?;
            cursors.remove(&key.as_string());
            write_json(&dir.join(CURSORS_FILE), &cursors)?;
            sync_group_doc_locked(&dir, &file.group)?;
            Ok(Some(entry))
        })
    }

    /// Puts the session `successor` in the place of member `key`: under its
    /// alias, role and delivery, so what was addressed to that alias —
    /// above all the requests it has not answered, which stay open — is
    /// now the successor's. Both the leaving and the joining are logged;
    /// the successor starts with nothing unread, like any new member, and
    /// is handed the open requests by whoever starts it (see
    /// [`crate::render::handover_prompt`]).
    pub fn hand_over(&self, id: &str, key: &MemberKey, successor: &MemberKey) -> Result<HandOver> {
        self.hand_over_with_summary(id, key, successor, None)
    }

    /// Same as [`Self::hand_over`], optionally embedding a provider-compacted
    /// handover summary into `handoffs/handover-<alias>-<seq>.md`.
    pub fn hand_over_with_summary(
        &self,
        id: &str,
        key: &MemberKey,
        successor: &MemberKey,
        summary: Option<&str>,
    ) -> Result<HandOver> {
        check_id(id)?;
        if !self.agent_policy()?.allows(&successor.agent) {
            bail!(
                "{} is switched out of agent groups (Rebon desktop: Settings > Groups)",
                successor.agent
            );
        }
        if let Some(other) = self.group_of(successor)? {
            bail!(
                "session {} is already in group `{}`",
                successor.session_id,
                other.name
            );
        }
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(slot) = file.group.members.iter_mut().find(|m| m.key() == *key) else {
                bail!("not a member of this group");
            };
            let previous = slot.clone();
            *slot = Member {
                agent: successor.agent.clone(),
                session_id: successor.session_id.clone(),
                joined_at_ms: now_ms(),
                ..previous.clone()
            };
            let alias = previous.alias.clone();
            self.append_locked(
                id,
                &mut file,
                &alias,
                Draft {
                    kind: EntryKind::Leave,
                    to: None,
                    re: None,
                    supersedes: None,
                    text: format!(
                        "{alias} left, handing its work to a new {} session",
                        successor.agent
                    ),
                },
            )?;
            let joined = self.append_locked(
                id,
                &mut file,
                &alias,
                Draft {
                    kind: EntryKind::Join,
                    to: None,
                    re: None,
                    supersedes: None,
                    text: format!("{alias} joined ({}), taking over", successor.agent),
                },
            )?;
            write_json(&path, &file)?;
            let mut cursors = read_cursors(&dir)?;
            cursors.remove(&key.as_string());
            cursors.insert(
                successor.as_string(),
                Cursor {
                    delivered: joined.seq,
                    read: joined.seq,
                    ..Cursor::default()
                },
            );
            write_json(&dir.join(CURSORS_FILE), &cursors)?;
            let log = read_log(&dir)?;
            let open: Vec<Entry> = open_requests_to(&log, &alias)
                .into_iter()
                .cloned()
                .collect();
            sync_group_doc_locked(&dir, &file.group)?;
            let mut open_doc_ids = std::collections::HashSet::new();
            for req in &open {
                if let Some(req_id) = req.id.as_deref() {
                    let path = dir
                        .join(crate::handoff_doc::HANDOFFS_DIR)
                        .join(format!("{req_id}.md"));
                    if path.is_file() {
                        open_doc_ids.insert(req_id.to_string());
                    } else if req.text.chars().count() > crate::handoff_doc::LONG_MESSAGE_CHARS {
                        let _ = write_task_handoff_locked(
                            &dir,
                            &file.group,
                            req,
                            None,
                            crate::render::AnswerBy::GroupSend,
                            "request",
                            None,
                        );
                        open_doc_ids.insert(req_id.to_string());
                    }
                }
            }
            let handover_dir = dir.join(crate::handoff_doc::HANDOFFS_DIR);
            std::fs::create_dir_all(&handover_dir)
                .with_context(|| format!("failed to create {}", handover_dir.display()))?;
            let handover_path =
                handover_dir.join(crate::handoff_doc::handover_file_name(&alias, joined.seq));
            let handover_md = crate::handoff_doc::render_handover_doc_with_summary(
                &crate::handoff_doc::HandoverDocSpec {
                    group: &file.group,
                    previous: &previous,
                    successor,
                    open: &open,
                    open_doc_ids: &open_doc_ids,
                    created_at_ms: joined.at_ms,
                },
                summary,
            );
            write_text(&handover_path, &handover_md)?;
            Ok(HandOver {
                group: file.group,
                previous,
                open,
                handover_doc: Some(handover_path),
            })
        })
    }

    /// Atomically persists `<group>/history_summary.json` and
    /// `<group>/HISTORY_SUMMARY.md`, refreshing `GROUP.md` under the lock.
    pub(crate) fn save_history_summary_locked(
        &self,
        id: &str,
        summary: crate::compaction::GroupHistorySummary,
    ) -> Result<PathBuf> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let file = read_group_file(&dir.join(GROUP_FILE))?;
            write_json(&dir.join(crate::compaction::HISTORY_SUMMARY_JSON), &summary)?;
            let md_path = dir.join(crate::compaction::HISTORY_SUMMARY_MD);
            let md = crate::compaction::render_history_summary_markdown(&file.group, &summary);
            write_text(&md_path, &md)?;
            sync_group_doc_locked(&dir, &file.group)?;
            Ok(md_path)
        })
    }

    /// Gives a member the session id it turned out to have: one the app
    /// brought in before its agent had named the session (Codex names a
    /// thread only once it has written it). Its alias, its place in the log
    /// and its cursors carry over.
    pub fn rekey_member(&self, id: &str, key: &MemberKey, session_id: &str) -> Result<Group> {
        check_id(id)?;
        let new_key = MemberKey {
            agent: key.agent.clone(),
            session_id: session_id.to_string(),
        };
        if let Some(other) = self.group_of(&new_key)? {
            bail!("session {session_id} is already in group `{}`", other.name);
        }
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(member) = file.group.members.iter_mut().find(|m| m.key() == *key) else {
                bail!("not a member of this group");
            };
            member.session_id = session_id.to_string();
            write_json(&path, &file)?;
            let mut cursors = read_cursors(&dir)?;
            if let Some(cursor) = cursors.remove(&key.as_string()) {
                cursors.insert(new_key.as_string(), cursor);
                write_json(&dir.join(CURSORS_FILE), &cursors)?;
            }
            // What it was handed under the old id was handed to it.
            let deliveries = dir.join(DELIVERIES_FILE);
            let mut handoffs: Vec<Handoff> = read_lines(&deliveries)?;
            let mut moved = false;
            for handoff in handoffs.iter_mut().filter(|handoff| {
                handoff.agent == key.agent && handoff.session_id == key.session_id
            }) {
                handoff.session_id = session_id.to_string();
                moved = true;
            }
            if moved {
                let mut text = String::new();
                for handoff in &handoffs {
                    text.push_str(&serde_json::to_string(handoff)?);
                    text.push('\n');
                }
                write_text(&deliveries, &text)?;
            }
            Ok(file.group)
        })
    }

    /// Changes one member's record in place — its role, how it is reached.
    /// Its key and alias stay what they are.
    pub fn update_member(
        &self,
        id: &str,
        key: &MemberKey,
        change: impl FnOnce(&mut Member),
    ) -> Result<Group> {
        check_id(id)?;
        self.with_lock(id, || {
            let path = self.dir(id).join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(member) = file.group.members.iter_mut().find(|m| m.key() == *key) else {
                bail!("not a member of this group");
            };
            let (agent, session_id, alias) = (
                member.agent.clone(),
                member.session_id.clone(),
                member.alias.clone(),
            );
            change(member);
            member.agent = agent;
            member.session_id = session_id;
            member.alias = alias;
            write_json(&path, &file)?;
            sync_group_doc_locked(&self.dir(id), &file.group)?;
            Ok(file.group)
        })
    }

    /// Writes `draft` to the log as `from`. The recipient, when there is
    /// one, must be a member; a reply must name a request.
    pub fn append(&self, id: &str, from: &MemberKey, draft: Draft) -> Result<Entry> {
        check_id(id)?;
        self.with_lock(id, || {
            let path = self.dir(id).join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(sender) = file.group.member(from).cloned() else {
                bail!(
                    "this session is not a member of group `{}`",
                    file.group.name
                );
            };
            check_recipient(&file.group, draft.to.as_deref(), true)?;
            if draft.kind == EntryKind::Reply && draft.re.is_none() {
                bail!("a reply names the request it answers (`re`)");
            }
            let entry = self.append_locked(id, &mut file, &sender.alias, draft)?;
            write_json(&path, &file)?;
            let dir = self.dir(id);
            if entry.kind == EntryKind::Memory {
                let memory = effective_memory(read_log(&dir)?);
                write_text(&dir.join(MEMORY_FILE), &render_memory(&file.group, &memory))?;
                sync_group_doc_locked(&dir, &file.group)?;
            } else if entry.kind == EntryKind::Request
                && entry.text.chars().count() > crate::handoff_doc::LONG_MESSAGE_CHARS
            {
                sync_group_doc_locked(&dir, &file.group)?;
                let _ = write_task_handoff_locked(
                    &dir,
                    &file.group,
                    &entry,
                    None,
                    crate::render::AnswerBy::GroupSend,
                    "request",
                    None,
                );
            } else if entry.kind == EntryKind::Reply {
                if let Some(re_id) = entry.re.as_deref() {
                    let _ = archive_reply_locked(&dir, re_id, &entry.from, &entry.text);
                }
            }
            Ok(entry)
        })
    }

    /// Writes a request from `from` to the member `to` whose reply `from`
    /// waits for in the turn it is in — a workflow step handed to `@Ada`,
    /// say ([`crate::assign`]). The reply reaches it through that wait, so
    /// [`crate::deliver::pending`] leaves it out of what any channel hands
    /// `from` again.
    pub fn append_awaited(
        &self,
        id: &str,
        from: &MemberKey,
        to: &str,
        text: &str,
    ) -> Result<Entry> {
        check_id(id)?;
        let to = to.trim();
        if text.trim().is_empty() {
            bail!("nothing to ask");
        }
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            let Some(sender) = file.group.member(from).cloned() else {
                bail!(
                    "this session is not a member of group `{}`",
                    file.group.name
                );
            };
            if to.eq_ignore_ascii_case(&sender.alias) {
                bail!("a member does not ask itself");
            }
            if file.group.member_by_alias(to).is_none() {
                bail!(
                    "no member called `{to}`; members are {}",
                    aliases(&file.group)
                );
            }
            let entry = self.append_locked(
                id,
                &mut file,
                &sender.alias,
                Draft {
                    kind: EntryKind::Request,
                    to: Some(to.to_string()),
                    re: None,
                    supersedes: None,
                    text: text.to_string(),
                },
            )?;
            write_json(&path, &file)?;
            let mut awaits = read_awaits(&dir)?;
            let request = entry.id.clone().expect("a request is given an id");
            awaits.insert(request, sender.alias);
            write_json(&dir.join(AWAITS_FILE), &awaits)?;
            sync_group_doc_locked(&dir, &file.group)?;
            let _ = write_task_handoff_locked(
                &dir,
                &file.group,
                &entry,
                None,
                crate::render::AnswerBy::GroupSend,
                "task",
                None,
            );
            Ok(entry)
        })
    }

    /// The requests whose askers wait for the reply in-turn: request id →
    /// the asker's alias.
    pub fn awaited(&self, id: &str) -> Result<BTreeMap<String, String>> {
        check_id(id)?;
        self.with_lock(id, || read_awaits(&self.dir(id)))
    }

    /// The asker of `request` has stopped waiting with no reply — it was
    /// cancelled, or gave up — so a reply that comes after is handed over as
    /// any other is. Not for a request whose reply it took: until its cursor
    /// passes that reply, it would be handed over again.
    pub fn stop_awaiting(&self, id: &str, request: &str) -> Result<()> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let mut awaits = read_awaits(&dir)?;
            if awaits.remove(request).is_some() {
                write_json(&dir.join(AWAITS_FILE), &awaits)?;
            }
            let _ = mark_handoff_status_locked(
                &dir,
                request,
                crate::handoff_doc::HandoffStatus::Withdrawn,
            );
            Ok(())
        })
    }

    /// Writes `draft` to the log as the user ([`USER`]): a note, a request
    /// a member's reply will name, or the answer to a member's question.
    /// Posted from the desktop app, so no member key stands behind it.
    pub fn post_as_user(&self, id: &str, draft: Draft) -> Result<Entry> {
        check_id(id)?;
        if !matches!(
            draft.kind,
            EntryKind::Note | EntryKind::Request | EntryKind::Reply
        ) {
            bail!("the user posts notes, requests and replies");
        }
        if draft.text.trim().is_empty() {
            bail!("nothing to post");
        }
        self.with_lock(id, || {
            let path = self.dir(id).join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            if draft.kind == EntryKind::Reply {
                let request_id = draft.re.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("a reply names the request it answers (`re`)")
                })?;
                let log = read_log(&self.dir(id))?;
                let request = log
                    .iter()
                    .find(|entry| {
                        entry.kind == EntryKind::Request
                            && entry.id.as_deref() == Some(request_id)
                            && !entry.is_from_user()
                            && entry
                                .to
                                .as_deref()
                                .is_some_and(|to| to.eq_ignore_ascii_case(USER))
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("no question to the user named `{request_id}`")
                    })?;
                if !draft
                    .to
                    .as_deref()
                    .is_some_and(|to| to.eq_ignore_ascii_case(&request.from))
                {
                    bail!("an answer must be addressed to the member who asked");
                }
                // 检查和落盘共用锁，两个窗口不能把同一个问题回答两次。
                if log.iter().any(|entry| {
                    entry.kind == EntryKind::Reply
                        && entry.is_from_user()
                        && entry.re.as_deref() == Some(request_id)
                }) {
                    bail!("question `{request_id}` has already been answered");
                }
                // 离群成员的问题仍可结案；其他发言继续要求当前成员地址。
            } else {
                check_recipient(&file.group, draft.to.as_deref(), false)?;
            }
            let entry = self.append_locked(id, &mut file, USER, draft)?;
            write_json(&path, &file)?;
            let dir = self.dir(id);
            if entry.kind == EntryKind::Request
                && entry.text.chars().count() > crate::handoff_doc::LONG_MESSAGE_CHARS
            {
                sync_group_doc_locked(&dir, &file.group)?;
                let _ = write_task_handoff_locked(
                    &dir,
                    &file.group,
                    &entry,
                    None,
                    crate::render::AnswerBy::GroupSend,
                    "request",
                    None,
                );
            } else if entry.kind == EntryKind::Reply {
                if let Some(re_id) = entry.re.as_deref() {
                    let _ = archive_reply_locked(&dir, re_id, &entry.from, &entry.text);
                }
            }
            Ok(entry)
        })
    }

    /// Records `text` in the group's memory as the user's ([`USER`]), from
    /// the desktop app: a new fact, or with `replaces` the new version of a
    /// fact the memory holds.
    pub fn remember_as_user(&self, id: &str, text: &str, replaces: Option<u64>) -> Result<Entry> {
        let text = text.trim();
        if text.is_empty() {
            bail!("nothing to remember");
        }
        self.user_memory_entry(id, text.to_string(), replaces)
    }

    /// Takes the fact `seq` out of the group's memory, as the user: the log
    /// keeps it and its retirement, and members are told it no longer holds
    /// ([`Entry::is_retirement`]).
    pub fn retire_as_user(&self, id: &str, seq: u64) -> Result<Entry> {
        self.user_memory_entry(id, String::new(), Some(seq))
    }

    fn user_memory_entry(&self, id: &str, text: String, replaces: Option<u64>) -> Result<Entry> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let path = dir.join(GROUP_FILE);
            let mut file = read_group_file(&path)?;
            if let Some(seq) = replaces {
                if !effective_memory(read_log(&dir)?)
                    .iter()
                    .any(|fact| fact.seq == seq)
                {
                    bail!("#{seq} is not a fact in this group's memory");
                }
            }
            let entry = self.append_locked(
                id,
                &mut file,
                USER,
                Draft {
                    kind: EntryKind::Memory,
                    to: None,
                    re: None,
                    supersedes: replaces,
                    text,
                },
            )?;
            write_json(&path, &file)?;
            let memory = effective_memory(read_log(&dir)?);
            write_text(&dir.join(MEMORY_FILE), &render_memory(&file.group, &memory))?;
            sync_group_doc_locked(&dir, &file.group)?;
            Ok(entry)
        })
    }

    /// The retirements after `seq`, oldest first: facts taken out of the
    /// memory since, which a member that had them should hear about.
    pub fn retirements_after(&self, id: &str, seq: u64) -> Result<Vec<Entry>> {
        check_id(id)?;
        self.with_lock(id, || {
            Ok(read_log(&self.dir(id))?
                .into_iter()
                .filter(|entry| entry.seq > seq && entry.is_retirement())
                .collect())
        })
    }

    /// Appends under a lock the caller holds, and bumps `last_seq` in the
    /// caller's copy of the group file, which the caller writes back.
    fn append_locked(
        &self,
        id: &str,
        file: &mut GroupFile,
        from: &str,
        draft: Draft,
    ) -> Result<Entry> {
        let seq = file.last_seq + 1;
        let entry = Entry {
            seq,
            at_ms: now_ms(),
            from: from.to_string(),
            kind: draft.kind,
            to: draft.to.map(|to| to.trim().to_string()),
            id: (draft.kind == EntryKind::Request).then(|| format!("r{seq}")),
            re: draft.re,
            supersedes: draft.supersedes,
            text: draft.text,
        };
        let path = self.dir(id).join(LOG_FILE);
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        // A write cut off by a crash leaves a line without its end; starting
        // a fresh one keeps this entry from being glued to it and lost too.
        let mut line = if ends_mid_line(&path)? {
            "\n".to_string()
        } else {
            String::new()
        };
        line.push_str(&serde_json::to_string(&entry)?);
        line.push('\n');
        log.write_all(line.as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
        file.last_seq = seq;
        Ok(entry)
    }

    /// Every entry after `seq`, in order.
    pub fn entries_after(&self, id: &str, seq: u64) -> Result<Vec<Entry>> {
        check_id(id)?;
        self.with_lock(id, || {
            Ok(read_log(&self.dir(id))?
                .into_iter()
                .filter(|entry| entry.seq > seq)
                .collect())
        })
    }

    pub fn cursor(&self, id: &str, key: &MemberKey) -> Result<Cursor> {
        check_id(id)?;
        self.with_lock(id, || {
            Ok(read_cursors(&self.dir(id))?
                .get(&key.as_string())
                .copied()
                .unwrap_or_default())
        })
    }

    /// What `key` has not read yet, and — with `advance` — marks it read.
    pub fn inbox(&self, id: &str, key: &MemberKey, advance: bool) -> Result<Inbox> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let file = read_group_file(&dir.join(GROUP_FILE))?;
            let Some(me) = file.group.member(key) else {
                bail!(
                    "this session is not a member of group `{}`",
                    file.group.name
                );
            };
            let mut cursors = read_cursors(&dir)?;
            let cursor = cursors.get(&key.as_string()).copied().unwrap_or_default();
            let entries: Vec<Entry> = read_log(&dir)?
                .into_iter()
                .filter(|entry| entry.seq > cursor.read && entry.is_for(&me.alias))
                .collect();
            if advance {
                // What nothing pushed first reached it here.
                let seqs: Vec<u64> = entries
                    .iter()
                    .map(|entry| entry.seq)
                    .filter(|seq| *seq > cursor.delivered)
                    .collect();
                append_handoff(&dir, key, &me.alias, Via::Inbox, seqs)?;
            }
            if advance && file.last_seq > cursor.read {
                cursors.insert(
                    key.as_string(),
                    Cursor {
                        read: file.last_seq,
                        delivered: cursor.delivered.max(file.last_seq),
                        ..cursor
                    },
                );
                write_json(&dir.join(CURSORS_FILE), &cursors)?;
            }
            Ok(Inbox {
                entries,
                last_seq: file.last_seq,
            })
        })
    }

    /// Records that everything up to `seq` has been pushed to `key`.
    pub fn mark_delivered(&self, id: &str, key: &MemberKey, seq: u64) -> Result<()> {
        self.mark_context(id, key, seq, false, 0)
    }

    // 消息与记忆游标必须同一事务更新，避免半次投递丢失上下文。
    pub(crate) fn mark_context(
        &self,
        id: &str,
        key: &MemberKey,
        through: u64,
        briefed: bool,
        memory: u64,
    ) -> Result<()> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let mut cursors = read_cursors(&dir)?;
            let cursor = cursors.entry(key.as_string()).or_default();
            let next = Cursor {
                delivered: cursor.delivered.max(through),
                briefed: cursor.briefed || briefed,
                memory: cursor.memory.max(memory),
                ..*cursor
            };
            if next == *cursor {
                return Ok(());
            }
            *cursor = next;
            write_json(&dir.join(CURSORS_FILE), &cursors)
        })
    }

    /// Records that `seqs` reached `key` by `via`. Nothing is written for an
    /// empty list, or for a session that is not a member.
    pub fn record_handoff(
        &self,
        id: &str,
        key: &MemberKey,
        via: Via,
        seqs: Vec<u64>,
    ) -> Result<()> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let file = read_group_file(&dir.join(GROUP_FILE))?;
            match file.group.member(key) {
                Some(me) => append_handoff(&dir, key, &me.alias, via, seqs),
                None => Ok(()),
            }
        })
    }

    /// Every handoff, oldest first.
    pub fn handoffs(&self, id: &str) -> Result<Vec<Handoff>> {
        check_id(id)?;
        self.with_lock(id, || read_lines(&self.dir(id).join(DELIVERIES_FILE)))
    }

    /// Every member's cursor, keyed as [`MemberKey::as_string`], and the
    /// user's under [`USER`] once they have looked (see
    /// [`Self::mark_user_seen`]). A member key always has a `:`, so the two
    /// never meet.
    pub fn cursors(&self, id: &str) -> Result<BTreeMap<String, Cursor>> {
        check_id(id)?;
        self.with_lock(id, || read_cursors(&self.dir(id)))
    }

    /// Records that the user has seen the log up to `seq`: the group view
    /// showed it to them. It only moves forward and never past the log's
    /// end, and nothing is written when it stands still.
    pub fn mark_user_seen(&self, id: &str, seq: u64) -> Result<()> {
        check_id(id)?;
        self.with_lock(id, || {
            let dir = self.dir(id);
            let last_seq = read_group_file(&dir.join(GROUP_FILE))?.last_seq;
            let mut cursors = read_cursors(&dir)?;
            let cursor = cursors.entry(USER.to_string()).or_default();
            let read = cursor.read.max(seq.min(last_seq));
            if read == cursor.read {
                return Ok(());
            }
            cursor.read = read;
            write_json(&dir.join(CURSORS_FILE), &cursors)
        })
    }

    /// The group's memory as it stands: memory entries, less the ones a
    /// later entry superseded, oldest first.
    pub fn memory(&self, id: &str) -> Result<Vec<Entry>> {
        check_id(id)?;
        self.with_lock(id, || Ok(effective_memory(read_log(&self.dir(id))?)))
    }

    fn with_lock<T>(&self, id: &str, body: impl FnOnce() -> Result<T>) -> Result<T> {
        let dir = self.dir(id);
        if !dir.is_dir() {
            bail!("no group `{id}`");
        }
        let path = dir.join(LOCK_FILE);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        FileExt::lock_exclusive(&lock)
            .with_context(|| format!("failed to lock {}", path.display()))?;
        let result = body();
        let _ = FileExt::unlock(&lock);
        result
    }
}

/// Memory entries that nothing later replaced or retired, without the
/// retirements themselves.
fn effective_memory(entries: Vec<Entry>) -> Vec<Entry> {
    let memory: Vec<Entry> = entries
        .into_iter()
        .filter(|entry| entry.kind == EntryKind::Memory)
        .collect();
    let superseded: Vec<u64> = memory.iter().filter_map(|entry| entry.supersedes).collect();
    memory
        .into_iter()
        .filter(|entry| !superseded.contains(&entry.seq) && !entry.is_retirement())
        .collect()
}

fn render_memory(group: &Group, memory: &[Entry]) -> String {
    let mut text = format!(
        "# {} — group memory\n\nKept by Rebon from the group's log. Do not edit: this file is \
         rebuilt on every change. Add or correct a fact with the group_remember tool.\n\n",
        group.name
    );
    if memory.is_empty() {
        text.push_str("_Nothing remembered yet._\n");
    }
    for entry in memory {
        text.push_str(&format!(
            "- {} _(#{} · {})_\n",
            entry.text.trim(),
            entry.seq,
            entry.from
        ));
    }
    text
}

/// A recipient is a member's alias, `all`, or — for what an agent sends —
/// the user.
fn check_recipient(group: &Group, to: Option<&str>, user_allowed: bool) -> Result<()> {
    let Some(to) = to else {
        return Ok(());
    };
    if to.eq_ignore_ascii_case(ALL)
        || (user_allowed && to.eq_ignore_ascii_case(USER))
        || group.member_by_alias(to).is_some()
    {
        return Ok(());
    }
    bail!("no member called `{to}`; members are {}", aliases(group))
}

fn aliases(group: &Group) -> String {
    let names: Vec<&str> = group.members.iter().map(|m| m.alias.as_str()).collect();
    if names.is_empty() {
        "none yet".to_string()
    } else {
        names.join(", ")
    }
}

/// Group ids are made here and handed back by tools; one that could climb
/// out of the root is not one of ours.
fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("`{id}` is not a group id");
    }
    Ok(())
}

/// Whether two directory strings name the same directory, as far as their
/// spelling can tell: separators and a trailing one do not matter, and on
/// Windows neither does case.
pub fn same_dir(a: &str, b: &str) -> bool {
    normalize_dir(a) == normalize_dir(b)
}

/// Whether `dir` is `root` or inside it, by spelling (as [`same_dir`]).
pub fn dir_is_within(dir: &str, root: &str) -> bool {
    let (dir, root) = (normalize_dir(dir), normalize_dir(root));
    dir == root || dir.starts_with(&format!("{root}/"))
}

fn normalize_dir(dir: &str) -> String {
    let dir = dir.trim().replace('\\', "/");
    let dir = dir.trim_start_matches("//?/");
    let dir = dir.trim_end_matches('/');
    if cfg!(windows) {
        dir.to_lowercase()
    } else {
        dir.to_string()
    }
}

fn read_group_file(path: &Path) -> Result<GroupFile> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

fn read_awaits(dir: &Path) -> Result<BTreeMap<String, String>> {
    let path = dir.join(AWAITS_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn read_cursors(dir: &Path) -> Result<BTreeMap<String, Cursor>> {
    let path = dir.join(CURSORS_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn append_handoff(
    dir: &Path,
    key: &MemberKey,
    alias: &str,
    via: Via,
    seqs: Vec<u64>,
) -> Result<()> {
    if seqs.is_empty() {
        return Ok(());
    }
    let handoff = Handoff {
        at_ms: now_ms(),
        agent: key.agent.clone(),
        session_id: key.session_id.clone(),
        alias: alias.to_string(),
        via,
        seqs,
    };
    let path = dir.join(DELIVERIES_FILE);
    let mut line = serde_json::to_string(&handoff)?;
    line.push('\n');
    if path.exists() && ends_mid_line(&path)? {
        line.insert(0, '\n');
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("failed to append to {}", path.display()))
}

/// The log, in order.
fn read_log(dir: &Path) -> Result<Vec<Entry>> {
    read_lines(&dir.join(LOG_FILE))
}

/// Takes the entries numbered `seqs` out of the log. Line by line, so a
/// line this build cannot read — a kind a newer one writes — stays as it
/// is; the seqs are never handed out again, since `last_seq` lives in
/// `group.json`.
fn drop_entries(dir: &Path, seqs: &[u64]) -> Result<()> {
    #[derive(Deserialize)]
    struct Seq {
        seq: u64,
    }
    let path = dir.join(LOG_FILE);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let mut kept = String::with_capacity(text.len());
    for line in text.lines() {
        let dropped =
            serde_json::from_str::<Seq>(line).is_ok_and(|entry| seqs.contains(&entry.seq));
        if !dropped && !line.trim().is_empty() {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    write_text(&path, &kept)
}

/// A JSON-lines file, in order. A line that does not parse — the tail of a
/// write cut off by a crash — is skipped rather than failing every reader
/// after it.
fn read_lines<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to open {}", path.display()));
        }
    };
    let mut entries = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.with_context(|| format!("failed to read {}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<T>(&line) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Whether the file's last byte is something other than a newline.
fn ends_mid_line(path: &Path) -> Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file =
        File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Writes through a temporary file and a rename, so a reader never sees
/// half a file.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_text(path, &serde_json::to_string_pretty(value)?)
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))
}

fn sync_group_doc_locked(dir: &Path, group: &Group) -> Result<()> {
    let memory_count = effective_memory(read_log(dir)?).len();
    let main = std::fs::read(dir.join("main.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<MemberKey>(&bytes).ok())
        .filter(|key| group.member(key).is_some());
    let summary = crate::compaction::read_history_summary_in_dir(dir);
    let md = crate::handoff_doc::render_group_doc_with_summary(
        group,
        memory_count,
        main.as_ref(),
        summary.as_ref(),
    );
    write_text(&dir.join(crate::handoff_doc::GROUP_DOC_FILE), &md)
}

fn write_task_handoff_locked(
    dir: &Path,
    group: &Group,
    entry: &Entry,
    access: Option<crate::assign::Access>,
    reply_via: crate::render::AnswerBy,
    kind_label: &str,
    workspace: Option<&crate::handoff_doc::HandoffWorkspaceMeta>,
) -> Result<PathBuf> {
    let Some(id) = entry
        .id
        .as_deref()
        .filter(|id| crate::handoff_doc::is_safe_doc_id(id))
    else {
        bail!("cannot write handoff doc without a valid request id");
    };
    let handoffs = dir.join(crate::handoff_doc::HANDOFFS_DIR);
    std::fs::create_dir_all(&handoffs)
        .with_context(|| format!("failed to create {}", handoffs.display()))?;
    let path = handoffs.join(format!("{id}.md"));
    let md = crate::handoff_doc::render_task_handoff(&crate::handoff_doc::TaskHandoffSpec {
        group,
        entry,
        access,
        reply_via,
        kind_label,
        workspace,
    });
    write_text(&path, &md)?;
    Ok(path)
}

fn archive_reply_locked(dir: &Path, request_id: &str, from: &str, reply_text: &str) -> Result<()> {
    if !crate::handoff_doc::is_safe_doc_id(request_id) {
        return Ok(());
    }
    let path = dir
        .join(crate::handoff_doc::HANDOFFS_DIR)
        .join(format!("{request_id}.md"));
    let Ok(existing) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let updated = crate::handoff_doc::archive_reply_into_doc(&existing, from, reply_text);
    write_text(&path, &updated)
}

fn mark_handoff_status_locked(
    dir: &Path,
    request_id: &str,
    status: crate::handoff_doc::HandoffStatus,
) -> Result<()> {
    if !crate::handoff_doc::is_safe_doc_id(request_id) {
        return Ok(());
    }
    let path = dir
        .join(crate::handoff_doc::HANDOFFS_DIR)
        .join(format!("{request_id}.md"));
    let Ok(existing) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let updated = crate::handoff_doc::update_handoff_status(&existing, status);
    write_text(&path, &updated)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
