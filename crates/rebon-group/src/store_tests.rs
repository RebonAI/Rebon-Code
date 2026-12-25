use super::*;
use crate::model::{Delivery, MemberKey};

fn member(agent: &str, session_id: &str, alias: &str) -> Member {
    Member {
        agent: agent.into(),
        session_id: session_id.into(),
        alias: alias.into(),
        role: None,
        delivery: Delivery::Auto,
        joined_at_ms: 1,
    }
}

fn key(agent: &str, session_id: &str) -> MemberKey {
    MemberKey {
        agent: agent.into(),
        session_id: session_id.into(),
    }
}

fn note(to: &str, text: &str) -> Draft {
    Draft {
        kind: EntryKind::Note,
        to: Some(to.into()),
        re: None,
        supersedes: None,
        text: text.into(),
    }
}

fn memory(text: &str, supersedes: Option<u64>) -> Draft {
    Draft {
        kind: EntryKind::Memory,
        to: None,
        re: None,
        supersedes,
        text: text.into(),
    }
}

/// A group of two in a fresh store: planner (rebon) and coder (claude-code).
fn pair() -> (tempfile::TempDir, GroupStore, Group) {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path().join("groups"));
    let group = store.create("refactor", "/work/app").unwrap();
    store
        .join(&group.id, member("rebon", "s1", "planner"))
        .unwrap();
    store
        .join(&group.id, member("claude-code", "c1", "coder"))
        .unwrap();
    (dir, store, group)
}

/// Groups made in the same millisecond by one process each keep their own
/// directory: the id's clock part alone no longer decides it.
#[test]
fn groups_made_together_do_not_share_an_id() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let groups: Vec<Group> = (0..40)
        .map(|n| store.create("g", &format!("/w/p{n}")).unwrap())
        .collect();
    let ids: std::collections::HashSet<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(ids.len(), groups.len());
    assert_eq!(store.list().unwrap().len(), groups.len());
    for group in &groups {
        assert_eq!(store.find(&group.cwd, "g").unwrap().unwrap().id, group.id);
    }
    // The clock cannot be made to repeat here, so the claim itself: an id
    // whose directory exists moves to the next one.
    assert_eq!(store.claim_dir("gtaken").unwrap(), "gtaken");
    assert_eq!(store.claim_dir("gtaken").unwrap(), "gtaken-1");
    assert_eq!(store.claim_dir("gtaken").unwrap(), "gtaken-2");
}

#[test]
fn a_project_has_one_group_of_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let group = store.create("Refactor", "C:\\work\\app").unwrap();
    assert!(store.create("refactor", "C:/work/app/").is_err());
    // Another project may use the name.
    store.create("refactor", "C:/work/other").unwrap();
    // Either separator, a trailing slash, and any case of the name find it.
    assert_eq!(
        store.find("C:/work/app/", "REFACTOR").unwrap().unwrap().id,
        group.id
    );
    // Only Windows folds the case of a path: elsewhere `c:` is another
    // directory.
    #[cfg(windows)]
    assert_eq!(
        store.find("c:/work/app", "REFACTOR").unwrap().unwrap().id,
        group.id
    );
    #[cfg(not(windows))]
    assert!(store.find("c:/work/app", "REFACTOR").unwrap().is_none());
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn a_member_reads_what_was_sent_to_it_or_to_all_but_not_its_own() {
    let (_dir, store, group) = pair();
    store
        .append(&group.id, &key("rebon", "s1"), note("coder", "take r1"))
        .unwrap();
    store
        .append(&group.id, &key("rebon", "s1"), note("all", "api is v2"))
        .unwrap();
    store
        .append(&group.id, &key("claude-code", "c1"), note("all", "on it"))
        .unwrap();

    let coder = store
        .inbox(&group.id, &key("claude-code", "c1"), true)
        .unwrap();
    let texts: Vec<&str> = coder.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, vec!["take r1", "api is v2"]);
    // Read once, gone.
    assert!(store
        .inbox(&group.id, &key("claude-code", "c1"), true)
        .unwrap()
        .entries
        .is_empty());

    // The planner saw the coder join before it and the coder's note after.
    let planner = store.inbox(&group.id, &key("rebon", "s1"), false).unwrap();
    let kinds: Vec<EntryKind> = planner.entries.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, vec![EntryKind::Join, EntryKind::Note]);
    // Peeking leaves them unread.
    assert_eq!(
        store
            .inbox(&group.id, &key("rebon", "s1"), false)
            .unwrap()
            .entries
            .len(),
        2
    );
}

#[test]
fn a_new_member_starts_with_nothing_unread() {
    let (_dir, store, group) = pair();
    store
        .append(&group.id, &key("rebon", "s1"), note("all", "old news"))
        .unwrap();
    store
        .join(&group.id, member("codex", "x1", "reviewer"))
        .unwrap();
    assert!(store
        .inbox(&group.id, &key("codex", "x1"), false)
        .unwrap()
        .entries
        .is_empty());
    assert_eq!(
        store.cursor(&group.id, &key("codex", "x1")).unwrap().read,
        store
            .inbox(&group.id, &key("codex", "x1"), false)
            .unwrap()
            .last_seq
    );
}

#[test]
fn a_session_is_in_one_group_and_aliases_are_unique() {
    let (_dir, store, group) = pair();
    // Joining again is the same membership.
    let (_, again) = store
        .join(&group.id, member("rebon", "s1", "someone-else"))
        .unwrap();
    assert!(again.is_none());
    // Another group is refused while in this one.
    let other = store.create("docs", "/work/app").unwrap();
    assert!(store
        .join(&other.id, member("rebon", "s1", "planner"))
        .is_err());
    // An alias taken in the group is refused, whatever its case.
    assert!(store
        .join(&group.id, member("codex", "x1", "CODER"))
        .is_err());
    assert!(store.join(&group.id, member("codex", "x1", "all")).is_err());
    // Leaving frees the session for another group.
    store.leave(&group.id, &key("rebon", "s1")).unwrap();
    store
        .join(&other.id, member("rebon", "s1", "planner"))
        .unwrap();
}

#[test]
fn only_members_write_and_only_to_members() {
    let (_dir, store, group) = pair();
    assert!(store
        .append(&group.id, &key("codex", "x1"), note("all", "hi"))
        .is_err());
    let error = store
        .append(&group.id, &key("rebon", "s1"), note("nobody", "hi"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("planner") && error.contains("coder"),
        "{error}"
    );
    let reply = Draft {
        kind: EntryKind::Reply,
        re: None,
        ..note("planner", "done")
    };
    assert!(store
        .append(&group.id, &key("claude-code", "c1"), reply)
        .is_err());
}

#[test]
fn a_request_gets_an_id_its_reply_names() {
    let (_dir, store, group) = pair();
    let request = store
        .append(
            &group.id,
            &key("rebon", "s1"),
            Draft {
                kind: EntryKind::Request,
                ..note("coder", "add the tests")
            },
        )
        .unwrap();
    let id = request.id.clone().unwrap();
    assert_eq!(id, format!("r{}", request.seq));
    let reply = store
        .append(
            &group.id,
            &key("claude-code", "c1"),
            Draft {
                kind: EntryKind::Reply,
                re: Some(id.clone()),
                ..note("planner", "3 tests, all pass")
            },
        )
        .unwrap();
    assert_eq!(reply.re.as_deref(), Some(id.as_str()));
    assert_eq!(reply.id, None);
}

#[test]
fn memory_drops_what_was_superseded_and_is_written_out() {
    let (_dir, store, group) = pair();
    let first = store
        .append(&group.id, &key("rebon", "s1"), memory("api is v1", None))
        .unwrap();
    store
        .append(
            &group.id,
            &key("claude-code", "c1"),
            memory("tabs, not spaces", None),
        )
        .unwrap();
    store
        .append(
            &group.id,
            &key("rebon", "s1"),
            memory("api is v2", Some(first.seq)),
        )
        .unwrap();
    let facts: Vec<String> = store
        .memory(&group.id)
        .unwrap()
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert_eq!(facts, vec!["tabs, not spaces", "api is v2"]);
    let document = std::fs::read_to_string(store.memory_path(&group.id)).unwrap();
    assert!(document.contains("api is v2") && !document.contains("api is v1"));
}

#[test]
fn the_user_adds_corrects_and_retires_facts() {
    let (_dir, store, group) = pair();
    let agents = store
        .append(
            &group.id,
            &key("rebon", "s1"),
            memory("deploys on friday", None),
        )
        .unwrap();
    let added = store
        .remember_as_user(&group.id, "  ask before force-pushing  ", None)
        .unwrap();
    assert!(added.is_from_user() && !added.is_retirement());
    assert_eq!(added.text, "ask before force-pushing");
    let corrected = store
        .remember_as_user(&group.id, "never force-push main", Some(added.seq))
        .unwrap();
    let retired = store.retire_as_user(&group.id, agents.seq).unwrap();
    assert!(retired.is_retirement() && retired.is_from_user());

    let facts: Vec<(u64, String)> = store
        .memory(&group.id)
        .unwrap()
        .into_iter()
        .map(|e| (e.seq, e.text))
        .collect();
    assert_eq!(
        facts,
        vec![(corrected.seq, "never force-push main".to_string())]
    );
    let retirements = store.retirements_after(&group.id, 0).unwrap();
    assert_eq!(retirements.len(), 1);
    assert_eq!(retirements[0].supersedes, Some(agents.seq));
    let document = std::fs::read_to_string(store.memory_path(&group.id)).unwrap();
    assert!(document.contains("never force-push main"), "{document}");
    assert!(!document.contains("deploys on friday"), "{document}");

    // Only a fact the memory holds can be corrected or retired, and a fact
    // needs words.
    for seq in [agents.seq, added.seq, retired.seq, 999] {
        assert!(store.retire_as_user(&group.id, seq).is_err(), "#{seq}");
        assert!(
            store.remember_as_user(&group.id, "x", Some(seq)).is_err(),
            "#{seq}"
        );
    }
    assert!(store.remember_as_user(&group.id, "   ", None).is_err());
}

#[test]
fn a_torn_last_line_does_not_stop_readers() {
    let (_dir, store, group) = pair();
    store
        .append(&group.id, &key("rebon", "s1"), note("all", "whole"))
        .unwrap();
    let log = store.root().join(&group.id).join(LOG_FILE);
    let mut file = OpenOptions::new().append(true).open(&log).unwrap();
    file.write_all(b"{\"seq\":99,\"atMs\":1,\"fro").unwrap();
    let texts: Vec<String> = store
        .entries_after(&group.id, 0)
        .unwrap()
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert!(texts.contains(&"whole".to_string()));
    // And the next append still lands on its own line after the torn one.
    store
        .append(&group.id, &key("rebon", "s1"), note("all", "after"))
        .unwrap();
    assert!(store
        .entries_after(&group.id, 0)
        .unwrap()
        .iter()
        .any(|e| e.text == "after"));
}

#[test]
fn delivered_only_moves_forward() {
    let (_dir, store, group) = pair();
    let coder = key("claude-code", "c1");
    let start = store.cursor(&group.id, &coder).unwrap().delivered;
    store.mark_delivered(&group.id, &coder, start + 5).unwrap();
    store.mark_delivered(&group.id, &coder, start + 1).unwrap();
    assert_eq!(
        store.cursor(&group.id, &coder).unwrap().delivered,
        start + 5
    );
}

#[test]
fn memory_and_delivery_cursors_advance_atomically_and_never_regress() {
    let (_dir, store, group) = pair();
    let coder = key("claude-code", "c1");
    let initial = store.cursor(&group.id, &coder).unwrap();
    store
        .mark_context(&group.id, &coder, initial.delivered + 10, true, 7)
        .unwrap();
    store
        .mark_context(&group.id, &coder, initial.delivered + 2, false, 3)
        .unwrap();
    let cursor = store.cursor(&group.id, &coder).unwrap();
    assert_eq!(cursor.delivered, initial.delivered + 10);
    assert_eq!(cursor.read, initial.read);
    assert!(cursor.briefed);
    assert_eq!(cursor.memory, 7);
    store
        .mark_delivered(&group.id, &coder, initial.delivered + 12)
        .unwrap();
    let terminal = store.cursor(&group.id, &coder).unwrap();
    assert_eq!(terminal.memory, 7);
    assert!(terminal.briefed);
}

#[test]
fn legacy_cursors_need_a_memory_briefing() {
    let cursor: Cursor = serde_json::from_str(r#"{"delivered":50,"read":40}"#).unwrap();
    assert!(!cursor.briefed);
    assert_eq!(cursor.memory, 0);
    assert_eq!(cursor.delivered, 50);
    assert_eq!(cursor.read, 40);
}

#[test]
fn handoffs_say_who_got_what_and_how() {
    let (_dir, store, group) = pair();
    let planner = key("rebon", "s1");
    let coder = key("claude-code", "c1");
    let first = store
        .append(&group.id, &planner, note("coder", "first"))
        .unwrap();
    let pending = crate::deliver::pending(&store, &coder).unwrap();
    assert!(crate::deliver::delivered(
        &store,
        &coder,
        &pending,
        Via::Hook
    ));
    let second = store
        .append(&group.id, &planner, note("coder", "second"))
        .unwrap();
    // Reading the inbox covers both, but only the second reached it there.
    store.inbox(&group.id, &coder, true).unwrap();

    let handoffs = store.handoffs(&group.id).unwrap();
    let seen: Vec<(Via, &str, Vec<u64>)> = handoffs
        .iter()
        .map(|handoff| (handoff.via, handoff.alias.as_str(), handoff.seqs.clone()))
        .collect();
    assert!(seen.contains(&(Via::Hook, "coder", pending_seqs(&pending))));
    assert!(pending_seqs(&pending).contains(&first.seq));
    assert_eq!(seen.last(), Some(&(Via::Inbox, "coder", vec![second.seq])));

    // A stranger's handoff is not recorded.
    store
        .record_handoff(&group.id, &key("codex", "x9"), Via::Terminal, vec![1])
        .unwrap();
    assert_eq!(store.handoffs(&group.id).unwrap().len(), handoffs.len());
}

#[test]
fn a_group_can_be_renamed_but_not_onto_a_sibling() {
    let (_dir, store, group) = pair();
    let other = store.create("docs", "/work/app").unwrap();
    assert!(
        store.rename(&group.id, "Docs").is_err(),
        "names are per project"
    );
    assert!(store.rename(&group.id, "  ").is_err());
    let renamed = store.rename(&group.id, "parser rewrite").unwrap();
    assert_eq!(renamed.name, "parser rewrite");
    assert_eq!(renamed.members.len(), 2, "members stay");
    assert_eq!(store.load(&group.id).unwrap().name, "parser rewrite");
    assert!(std::fs::read_to_string(store.memory_path(&group.id))
        .unwrap()
        .starts_with("# parser rewrite"));
    // Renaming to its own name, in another case, is fine.
    store.rename(&other.id, "DOCS").unwrap();
}

#[test]
fn a_deleted_group_is_gone_and_its_members_are_free() {
    let (_dir, store, group) = pair();
    let coder = key("claude-code", "c1");
    store.delete(&group.id).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(store.group_of(&coder).unwrap().is_none());
    assert!(crate::deliver::pending(&store, &coder).is_none());
    let next = store.create("refactor", "/work/app").unwrap();
    store
        .join(&next.id, member("claude-code", "c1", "coder"))
        .unwrap();
}

fn pending_seqs(pending: &crate::deliver::Pending) -> Vec<u64> {
    pending.entries.iter().map(|entry| entry.seq).collect()
}

#[test]
fn ids_that_could_leave_the_root_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    for id in ["", "..", "../x", "a/b", "a\\b"] {
        assert!(store.load(id).is_err(), "{id:?}");
    }
}

#[test]
fn directories_compare_by_spelling() {
    assert!(same_dir("C:\\work\\app\\", "C:/work/app"));
    assert!(dir_is_within("C:/work/app/src", "C:\\work\\app"));
    assert!(!dir_is_within("C:/work/application", "C:/work/app"));
    assert!(same_dir("\\\\?\\C:\\work", "C:/work"));
}

#[test]
fn the_user_posts_without_joining_and_members_answer_them() {
    let (_dir, store, group) = pair();
    // Nobody can pass as the user.
    assert!(store
        .join(&group.id, member("codex", "x1", "User"))
        .is_err());
    let request = Draft {
        kind: EntryKind::Request,
        to: Some("coder".into()),
        re: None,
        supersedes: None,
        text: "fix the login bug".into(),
    };
    let posted = store.post_as_user(&group.id, request).unwrap();
    assert!(posted.is_from_user());
    let rid = posted.id.clone().unwrap();
    assert_eq!(rid, format!("r{}", posted.seq));
    // The user writes to members, not to themselves, and only asks or tells.
    assert!(store
        .post_as_user(&group.id, note("user", "hi me"))
        .is_err());
    assert!(store
        .post_as_user(&group.id, memory("a fact", None))
        .is_err());
    assert!(store.post_as_user(&group.id, note("all", "  ")).is_err());

    let coder = store
        .inbox(&group.id, &key("claude-code", "c1"), true)
        .unwrap();
    assert_eq!(coder.entries.len(), 1);
    assert!(coder.entries[0].is_from_user());

    // A member answers the user; no member reads that answer.
    let reply = Draft {
        kind: EntryKind::Reply,
        to: Some("user".into()),
        re: Some(rid),
        supersedes: None,
        text: "fixed".into(),
    };
    store
        .append(&group.id, &key("claude-code", "c1"), reply)
        .unwrap();
    let planner = store.inbox(&group.id, &key("rebon", "s1"), true).unwrap();
    assert!(planner
        .entries
        .iter()
        .all(|entry| entry.to.as_deref() != Some("user")));
}

#[test]
fn the_users_seen_mark_moves_forward_within_the_log_and_apart_from_members() {
    let (dir, store, group) = pair();
    let user_read = || {
        store
            .cursors(&group.id)
            .unwrap()
            .get(USER)
            .map(|cursor| cursor.read)
    };
    // Nothing is written before the user has looked.
    assert_eq!(user_read(), None);
    let last = store
        .post_as_user(&group.id, note("all", "status?"))
        .unwrap()
        .seq;

    store.mark_user_seen(&group.id, last).unwrap();
    assert_eq!(user_read(), Some(last));
    // An older view's mark does not move it back.
    store.mark_user_seen(&group.id, 1).unwrap();
    assert_eq!(user_read(), Some(last));
    // A mark past the log's end stops at the end.
    store.mark_user_seen(&group.id, last + 50).unwrap();
    assert_eq!(user_read(), Some(last));

    // Standing still writes nothing: the file keeps a spelling the store
    // would not have written.
    let cursors = dir.path().join("groups").join(&group.id).join(CURSORS_FILE);
    let compact = serde_json::to_string(&store.cursors(&group.id).unwrap()).unwrap();
    std::fs::write(&cursors, &compact).unwrap();
    store.mark_user_seen(&group.id, last).unwrap();
    assert_eq!(std::fs::read_to_string(&cursors).unwrap(), compact);

    // The members' cursors are untouched, and the user is no member.
    let coder = store
        .inbox(&group.id, &key("claude-code", "c1"), false)
        .unwrap();
    assert_eq!(coder.entries.len(), 1);
    assert!(store.mark_user_seen("../escape", 1).is_err());
}

#[test]
fn a_member_brought_in_before_its_session_had_an_id_takes_the_id_later() {
    let (_dir, store, group) = pair();
    store
        .join(&group.id, member("codex", "starting-1", "tester"))
        .unwrap();
    store
        .append(&group.id, &key("rebon", "s1"), note("tester", "hi"))
        .unwrap();
    store
        .mark_delivered(&group.id, &key("codex", "starting-1"), 3)
        .unwrap();
    store
        .record_handoff(
            &group.id,
            &key("codex", "starting-1"),
            Via::Terminal,
            vec![3],
        )
        .unwrap();
    let renamed = store
        .rekey_member(&group.id, &key("codex", "starting-1"), "019c-thread")
        .unwrap();
    let member = renamed.member(&key("codex", "019c-thread")).unwrap();
    let handoffs = store.handoffs(&group.id).unwrap();
    assert!(handoffs
        .iter()
        .any(|handoff| handoff.session_id == "019c-thread" && handoff.seqs == vec![3]));
    assert!(!handoffs
        .iter()
        .any(|handoff| handoff.session_id == "starting-1"));
    assert_eq!(member.alias, "tester");
    assert!(renamed.member(&key("codex", "starting-1")).is_none());
    assert_eq!(
        store
            .cursor(&group.id, &key("codex", "019c-thread"))
            .unwrap()
            .delivered,
        3
    );
    // A session already in a group cannot be given to another member.
    assert!(store
        .rekey_member(&group.id, &key("claude-code", "c1"), "c1")
        .is_err());
}

fn request(to: &str, text: &str) -> Draft {
    Draft {
        kind: EntryKind::Request,
        to: Some(to.into()),
        re: None,
        supersedes: None,
        text: text.into(),
    }
}

fn reply(to: &str, re: &str) -> Draft {
    Draft {
        kind: EntryKind::Reply,
        to: Some(to.into()),
        re: Some(re.into()),
        supersedes: None,
        text: "done".into(),
    }
}

fn texts(store: &GroupStore, id: &str) -> Vec<String> {
    store
        .entries_after(id, 0)
        .unwrap()
        .into_iter()
        .map(|entry| entry.text)
        .collect()
}

#[test]
fn a_leaving_member_takes_its_unanswered_requests_with_it() {
    let (_dir, store, group) = pair();
    let planner = key("rebon", "s1");
    let coder = key("claude-code", "c1");
    let open = store
        .append(&group.id, &planner, request("Coder", "open one"))
        .unwrap();
    let answered = store
        .append(&group.id, &planner, request("coder", "answered one"))
        .unwrap();
    store
        .append(
            &group.id,
            &coder,
            reply("planner", answered.id.as_deref().unwrap()),
        )
        .unwrap();
    store
        .append(&group.id, &planner, note("coder", "a note to it"))
        .unwrap();
    store
        .append(&group.id, &coder, request("planner", "its own ask"))
        .unwrap();
    store
        .post_as_user(&group.id, request("coder", "the user's ask"))
        .unwrap();

    let left = store.leave(&group.id, &coder).unwrap().unwrap();

    let log = texts(&store, &group.id);
    assert!(!log
        .iter()
        .any(|text| text == "open one" || text == "the user's ask"));
    for kept in ["answered one", "done", "a note to it", "its own ask"] {
        assert!(
            log.iter().any(|text| text == kept),
            "{kept} was dropped: {log:?}"
        );
    }
    assert!(left.text.starts_with("coder left"), "{}", left.text);
    assert!(
        left.text.contains(open.id.as_deref().unwrap()),
        "{}",
        left.text
    );
    assert!(
        !left.text.contains(answered.id.as_deref().unwrap()),
        "{}",
        left.text
    );
    // Seqs taken out are not handed out again.
    let next = store
        .append(&group.id, &planner, note("all", "after"))
        .unwrap();
    assert_eq!(next.seq, left.seq + 1);
    // A later member under the same alias starts with none of them.
    store
        .join(&group.id, member("codex", "x1", "coder"))
        .unwrap();
    let entries = store.entries_after(&group.id, 0).unwrap();
    assert!(crate::model::open_requests_to(&entries, "coder").is_empty());
}

#[test]
fn a_member_with_nothing_open_just_leaves() {
    let (_dir, store, group) = pair();
    store
        .append(&group.id, &key("rebon", "s1"), note("coder", "hi"))
        .unwrap();
    let before = texts(&store, &group.id);
    let left = store
        .leave(&group.id, &key("claude-code", "c1"))
        .unwrap()
        .unwrap();
    assert_eq!(left.text, "coder left");
    assert_eq!(texts(&store, &group.id)[..before.len()], before[..]);
    // Leaving twice is nothing.
    assert!(store
        .leave(&group.id, &key("claude-code", "c1"))
        .unwrap()
        .is_none());
}

#[test]
fn withdrawing_requests_keeps_log_lines_this_build_cannot_read() {
    let (dir, store, group) = pair();
    store
        .append(&group.id, &key("rebon", "s1"), request("coder", "open"))
        .unwrap();
    let log = dir.path().join("groups").join(&group.id).join(LOG_FILE);
    let foreign = r#"{"seq":99,"atMs":1,"from":"x","kind":"poll","text":"from a newer build"}"#;
    let mut text = std::fs::read_to_string(&log).unwrap();
    text.push_str(foreign);
    text.push('\n');
    std::fs::write(&log, text).unwrap();

    store.leave(&group.id, &key("claude-code", "c1")).unwrap();

    let after = std::fs::read_to_string(&log).unwrap();
    assert!(after.contains(foreign));
    assert!(!after.contains("\"open\""));
}

#[test]
fn a_successor_takes_the_members_place_and_its_open_requests() {
    let (_dir, store, group) = pair();
    let planner = key("rebon", "s1");
    let coder = key("claude-code", "c1");
    store
        .update_member(&group.id, &coder, |member| {
            member.role = Some("writes the parser".into());
            member.delivery = Delivery::PullOnly;
        })
        .unwrap();
    let open = store
        .append(&group.id, &planner, request("coder", "fix it"))
        .unwrap();
    let done = store
        .append(&group.id, &planner, request("coder", "done already"))
        .unwrap();
    store
        .append(
            &group.id,
            &coder,
            reply("planner", done.id.as_deref().unwrap()),
        )
        .unwrap();
    let successor = key("claude-code", "c2");

    let handed = store.hand_over(&group.id, &coder, &successor).unwrap();

    assert_eq!(handed.previous.key(), coder);
    assert_eq!(handed.open, vec![open.clone()]);
    let now = store.load(&group.id).unwrap();
    assert!(now.member(&coder).is_none());
    let taken = now.member(&successor).unwrap();
    assert_eq!(taken.alias, "coder");
    assert_eq!(taken.role.as_deref(), Some("writes the parser"));
    assert_eq!(taken.delivery, Delivery::PullOnly);
    assert_eq!(now.members.len(), 2);
    assert_eq!(handed.group, now);
    // Logged as a leave and a join, the open request left where it was.
    let log = store.entries_after(&group.id, 0).unwrap();
    let tail: Vec<EntryKind> = log.iter().rev().take(2).rev().map(|e| e.kind).collect();
    assert_eq!(tail, vec![EntryKind::Leave, EntryKind::Join]);
    assert!(log.contains(&open));
    // It starts with nothing unread; the old session's cursor is gone.
    let cursors = store.cursors(&group.id).unwrap();
    assert!(!cursors.contains_key(&coder.as_string()));
    let cursor = cursors[&successor.as_string()];
    assert_eq!(
        (cursor.read, cursor.delivered),
        (log.last().unwrap().seq, log.last().unwrap().seq)
    );
    assert!(!cursor.briefed);
    // It answers as coder, and the request is closed.
    store
        .append(
            &group.id,
            &successor,
            reply("planner", open.id.as_deref().unwrap()),
        )
        .unwrap();
    let log = store.entries_after(&group.id, 0).unwrap();
    assert!(crate::model::open_requests_to(&log, "coder").is_empty());
    // The old session can no longer write.
    assert!(store
        .append(&group.id, &coder, note("all", "still here"))
        .is_err());
}

#[test]
fn a_hand_over_is_refused_when_it_cannot_be_made_whole() {
    let (_dir, store, group) = pair();
    let coder = key("claude-code", "c1");
    let before = texts(&store, &group.id);
    // Not a member.
    assert!(store
        .hand_over(&group.id, &key("codex", "nobody"), &key("codex", "x1"))
        .is_err());
    // A successor already in a group.
    assert!(store
        .hand_over(&group.id, &coder, &key("rebon", "s1"))
        .is_err());
    // A program switched out of groups.
    store.set_agent_allowed("codex", false).unwrap();
    assert!(store
        .hand_over(&group.id, &coder, &key("codex", "x1"))
        .is_err());
    // Nothing changed.
    assert_eq!(texts(&store, &group.id), before);
    assert!(store.load(&group.id).unwrap().member(&coder).is_some());
}

#[test]
fn handoff_docs_are_generated_archived_and_preserved_across_lifecycle() {
    let (_dir, store, group) = pair();
    let planner = key("rebon", "s1");
    let coder = key("claude-code", "c1");

    // GROUP.md is created and reflects members and shared memory.
    let group_doc = std::fs::read_to_string(store.group_doc_path(&group.id)).unwrap();
    assert!(group_doc.contains("# Group: refactor"), "{group_doc}");
    assert!(group_doc.contains("| planner | rebon |"), "{group_doc}");
    assert!(group_doc.contains("| coder | claude-code |"), "{group_doc}");

    // Short regular request (<= 800 chars) stays inline without a handoff doc.
    let short_req = store
        .post_as_user(&group.id, request("coder", "quick status check?"))
        .unwrap();
    let short_id = short_req.id.as_deref().unwrap();
    assert!(store.existing_handoff_doc(&group.id, short_id).is_none());

    // Long regular request (> 800 chars) automatically gets a handoff doc.
    let long_body = "detailed requirement ".repeat(50).trim().to_string();
    assert!(long_body.chars().count() > crate::handoff_doc::LONG_MESSAGE_CHARS);
    let long_req = store
        .post_as_user(&group.id, request("coder", &long_body))
        .unwrap();
    let long_id = long_req.id.as_deref().unwrap();
    let long_doc_path = store
        .existing_handoff_doc(&group.id, long_id)
        .expect("long request should materialize a handoff doc");
    let long_doc = std::fs::read_to_string(&long_doc_path).unwrap();
    assert!(long_doc.contains("status: open"), "{long_doc}");
    assert!(long_doc.contains(&long_body), "{long_doc}");

    // Awaited task always gets a handoff doc regardless of length.
    let task = store
        .append_awaited(&group.id, &planner, "coder", "review auth.rs")
        .unwrap();
    let task_id = task.id.as_deref().unwrap();
    let task_doc_path = store
        .existing_handoff_doc(&group.id, task_id)
        .expect("awaited task should always have a handoff doc");
    assert!(std::fs::read_to_string(&task_doc_path)
        .unwrap()
        .contains("review auth.rs"));

    // Replying automatically archives the response into ## Result and sets status: done.
    store
        .append(
            &group.id,
            &coder,
            Draft {
                kind: EntryKind::Reply,
                to: Some("planner".into()),
                re: Some(task_id.to_string()),
                supersedes: None,
                text: "Found 2 issues in refresh()".into(),
            },
        )
        .unwrap();
    let archived = std::fs::read_to_string(&task_doc_path).unwrap();
    assert!(archived.contains("status: done"), "{archived}");
    assert!(
        archived.contains("Found 2 issues in refresh()"),
        "{archived}"
    );

    // If a member already wrote ## Result directly into the handoff file,
    // replying must preserve that section rather than overwriting it.
    let manual = long_doc.replace(
        crate::handoff_doc::RESULT_PLACEHOLDER,
        "Full manual audit report written directly by coder.",
    );
    std::fs::write(&long_doc_path, manual).unwrap();
    store
        .append(
            &group.id,
            &coder,
            Draft {
                kind: EntryKind::Reply,
                to: Some("user".into()),
                re: Some(long_id.to_string()),
                supersedes: None,
                text: "Blocked: waiting on schema approval".into(),
            },
        )
        .unwrap();
    let preserved = std::fs::read_to_string(&long_doc_path).unwrap();
    assert!(preserved.contains("status: blocked"), "{preserved}");
    assert!(
        preserved.contains("Full manual audit report written directly by coder."),
        "{preserved}"
    );
    assert!(
        preserved.contains("### Reply Note (@coder)"),
        "reply note should be appended without overwriting authored ## Result: {preserved}"
    );

    // Withdrawing an awaited task marks its handoff doc as withdrawn.
    let cancelled = store
        .append_awaited(&group.id, &planner, "coder", "do something later")
        .unwrap();
    let cancelled_id = cancelled.id.as_deref().unwrap();
    let cancelled_doc = store.existing_handoff_doc(&group.id, cancelled_id).unwrap();
    store.stop_awaiting(&group.id, cancelled_id).unwrap();
    assert!(std::fs::read_to_string(&cancelled_doc)
        .unwrap()
        .contains("status: withdrawn"));

    // Handing over a member creates a handover document and returns its path.
    let _open_for_handover = store
        .append(&group.id, &planner, request("coder", "finish migration"))
        .unwrap();
    let successor = key("claude-code", "c2");
    let handed = store.hand_over(&group.id, &coder, &successor).unwrap();
    let handover_path = handed
        .handover_doc
        .expect("hand_over should materialize a handover doc");
    let handover_text = std::fs::read_to_string(&handover_path).unwrap();
    assert!(handover_text.contains("kind: handover"), "{handover_text}");
    assert!(
        handover_text.contains("finish migration"),
        "{handover_text}"
    );
}
