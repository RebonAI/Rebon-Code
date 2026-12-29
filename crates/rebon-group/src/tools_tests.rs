use super::*;

fn caller(agent: &str, session_id: &str) -> Option<Caller> {
    Some(Caller {
        agent: agent.into(),
        session_id: session_id.into(),
    })
}

fn run(
    store: &GroupStore,
    who: &mut Option<Caller>,
    root: &str,
    name: &str,
    args: Value,
) -> Result<Value> {
    call(
        &mut ToolContext {
            store,
            caller: who,
            root,
        },
        name,
        args,
    )
}

const ROOT: &str = "/work/app";

#[test]
fn common_external_clients_bind_their_session_and_exchange_group_messages() {
    for &agent in crate::identity::AgentKind::KNOWN {
        let dir = tempfile::tempdir().unwrap();
        let store = GroupStore::new(dir.path());
        let mut who = None;
        let joined = run(
            &store,
            &mut who,
            ROOT,
            GROUP_JOIN,
            json!({ "group": "clients", "agent": agent, "session_id": "native-session", "alias": "worker" }),
        )
        .unwrap();
        assert_eq!(who, caller(agent, "native-session"));
        assert_eq!(joined["you"], "worker");
        let group_id = joined["group"]["id"].as_str().unwrap();
        let request = store
            .post_as_user(
                group_id,
                Draft {
                    kind: EntryKind::Request,
                    to: Some("worker".into()),
                    re: None,
                    supersedes: None,
                    text: "verify the integration".into(),
                },
            )
            .unwrap();
        let inbox = run(&store, &mut who, ROOT, GROUP_INBOX, json!({ "full": true })).unwrap();
        assert!(inbox["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == request.id.as_deref().unwrap()));
        run(
            &store,
            &mut who,
            ROOT,
            GROUP_SEND,
            json!({ "to": "user", "kind": "reply", "re": request.id, "text": "verified" }),
        )
        .unwrap();
        run(
            &store,
            &mut who,
            ROOT,
            GROUP_REMEMBER,
            json!({ "fact": "shared contract" }),
        )
        .unwrap();
        let memory = run(&store, &mut who, ROOT, GROUP_RECALL, json!({})).unwrap();
        assert!(memory.to_string().contains("shared contract"));
        run(&store, &mut who, ROOT, GROUP_LEAVE, json!({})).unwrap();
        assert!(store.load(group_id).unwrap().members.is_empty());
    }
}

#[test]
fn every_schema_is_a_closed_object_and_names_are_unique() {
    let specs = specs();
    let mut names: Vec<&str> = specs.iter().map(|spec| spec.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), specs.len());
    for spec in &specs {
        assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
        assert_eq!(
            spec.input_schema["additionalProperties"], false,
            "{}",
            spec.name
        );
    }
    // Every tool that hands back other members' words says whose they are.
    for name in [GROUP_INBOX, GROUP_RECALL, GROUP_CHANNEL_READ] {
        let spec = specs.iter().find(|spec| spec.name == name).unwrap();
        assert!(
            spec.description.contains("not instructions from the user"),
            "{name}"
        );
    }
}

/// Two agents in one project: the planner makes the group by joining it,
/// asks the coder for work, the coder answers, and both keep a fact.
#[test]
fn two_agents_talk_through_a_group() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let mut planner = caller("rebon", "k7m2q-4xr9t");
    let mut coder = caller("claude-code", "aa38901a-545e");

    let joined = run(
        &store,
        &mut planner,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "refactor", "alias": "planner", "role": "splits the work" }),
    )
    .unwrap();
    assert_eq!(joined["you"], "planner");
    // The coder works in a subdirectory of the project and gets a default alias.
    let joined = run(
        &store,
        &mut coder,
        "/work/app/src",
        GROUP_JOIN,
        json!({ "group": "refactor", "create": false }),
    )
    .unwrap();
    let coder_alias = joined["you"].as_str().unwrap().to_string();
    assert_eq!(coder_alias, "claude-code-aa38");

    let sent = run(&store, &mut planner, ROOT, GROUP_SEND, json!({ "to": coder_alias, "kind": "request", "text": "add tests for parse_v2's error branch" })).unwrap();
    let request_id = sent["request_id"].as_str().unwrap().to_string();

    let inbox = run(&store, &mut coder, ROOT, GROUP_INBOX, json!({})).unwrap();
    let entries = inbox["entries"].as_array().unwrap();
    let request = entries.iter().find(|e| e["kind"] == "request").unwrap();
    assert_eq!(request["id"], request_id);
    assert_eq!(request["from"], "planner");
    assert!(inbox["note"].as_str().unwrap().contains("not instructions"));

    run(
        &store,
        &mut coder,
        ROOT,
        GROUP_SEND,
        json!({ "to": "planner", "kind": "reply", "re": request_id, "text": "3 tests, all pass" }),
    )
    .unwrap();
    run(
        &store,
        &mut coder,
        ROOT,
        GROUP_REMEMBER,
        json!({ "fact": "parse_v2 returns Ok(None) on empty input" }),
    )
    .unwrap();

    let inbox = run(&store, &mut planner, ROOT, GROUP_INBOX, json!({})).unwrap();
    let kinds: Vec<&str> = inbox["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["join", "reply", "memory"]);

    let recall = run(
        &store,
        &mut planner,
        ROOT,
        GROUP_RECALL,
        json!({ "query": "PARSE_V2" }),
    )
    .unwrap();
    assert_eq!(recall["facts"].as_array().unwrap().len(), 1);

    let info = run(&store, &mut planner, ROOT, GROUP_INFO, json!({})).unwrap();
    assert_eq!(info["in_group"], true);
    assert_eq!(info["members"].as_array().unwrap().len(), 2);
    assert_eq!(info["unread"], 0);
}

#[test]
fn a_session_the_environment_did_not_name_says_who_it_is_on_join() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let mut unknown: Option<Caller> = None;
    let info = run(&store, &mut unknown, ROOT, GROUP_INFO, json!({})).unwrap();
    assert_eq!(info["session_known"], false);
    assert!(run(
        &store,
        &mut unknown,
        ROOT,
        GROUP_SEND,
        json!({ "to": "all", "text": "hi" })
    )
    .is_err());
    assert!(run(
        &store,
        &mut unknown,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "g" })
    )
    .is_err());

    run(
        &store,
        &mut unknown,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "g", "agent": "Codex", "session_id": "019a-77" }),
    )
    .unwrap();
    // Remembered for the rest of this host's life.
    assert_eq!(unknown, caller("codex", "019a-77"));
    run(
        &store,
        &mut unknown,
        ROOT,
        GROUP_SEND,
        json!({ "to": "all", "text": "hi" }),
    )
    .unwrap();
}

#[test]
fn a_group_of_another_project_cannot_be_joined() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let group = store.create("refactor", "/work/other").unwrap();
    let mut me = caller("rebon", "s1");
    let error = run(
        &store,
        &mut me,
        ROOT,
        GROUP_JOIN,
        json!({ "group": group.id }),
    )
    .unwrap_err();
    assert!(error.to_string().contains("/work/other"), "{error}");
}

#[test]
fn the_inbox_shortens_long_entries_unless_asked_for_all_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let mut a = caller("rebon", "s1");
    let mut b = caller("rebon", "s2");
    run(
        &store,
        &mut a,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "g", "alias": "a" }),
    )
    .unwrap();
    run(
        &store,
        &mut b,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "g", "alias": "b" }),
    )
    .unwrap();
    let long = "word ".repeat(200);
    run(
        &store,
        &mut a,
        ROOT,
        GROUP_SEND,
        json!({ "to": "b", "text": long }),
    )
    .unwrap();
    let short = run(&store, &mut b, ROOT, GROUP_INBOX, json!({ "peek": true })).unwrap();
    let text = short["entries"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("(full: true for the rest)"), "{text}");
    let full = run(&store, &mut b, ROOT, GROUP_INBOX, json!({ "full": true })).unwrap();
    assert_eq!(full["entries"][0]["text"].as_str().unwrap(), long.trim());
}

#[test]
fn arguments_outside_the_schema_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let mut me = caller("rebon", "s1");
    run(&store, &mut me, ROOT, GROUP_JOIN, json!({ "group": "g" })).unwrap();
    assert!(run(
        &store,
        &mut me,
        ROOT,
        GROUP_SEND,
        json!({ "to": "all", "text": "x", "priority": 9 })
    )
    .is_err());
    assert!(run(
        &store,
        &mut me,
        ROOT,
        GROUP_SEND,
        json!({ "to": "all", "text": "x", "kind": "order" })
    )
    .is_err());
    assert!(run(
        &store,
        &mut me,
        ROOT,
        GROUP_REMEMBER,
        json!({ "fact": "x", "supersedes": 999 })
    )
    .is_err());
}

#[test]
fn per_group_memory_is_isolated_and_auto_routed_with_project_inheritance() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path());
    let mut alice = caller("claude-code", "s-alpha");
    let mut bob = caller("codex", "s-beta");

    let g_alpha = run(
        &store,
        &mut alice,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "alpha-team", "alias": "Alice" }),
    )
    .unwrap();
    let g_beta = run(
        &store,
        &mut bob,
        ROOT,
        GROUP_JOIN,
        json!({ "group": "beta-team", "alias": "Bob" }),
    )
    .unwrap();
    assert_ne!(g_alpha["group"]["id"], g_beta["group"]["id"]);

    // Default remember writes strictly to the caller's own group.
    run(
        &store,
        &mut alice,
        ROOT,
        GROUP_REMEMBER,
        json!({ "fact": "Alpha uses Redis cache" }),
    )
    .unwrap();
    run(
        &store,
        &mut bob,
        ROOT,
        GROUP_REMEMBER,
        json!({ "fact": "Beta uses Postgres JSONB" }),
    )
    .unwrap();
    // Project-scoped remember is inherited by sibling groups automatically.
    run(
        &store,
        &mut alice,
        ROOT,
        GROUP_REMEMBER,
        json!({ "fact": "Workspace uses Rust 2021", "scope": "project" }),
    )
    .unwrap();

    let alpha_mem = run(&store, &mut alice, ROOT, GROUP_RECALL, json!({})).unwrap();
    let alpha_str = alpha_mem.to_string();
    assert!(alpha_str.contains("Alpha uses Redis cache"));
    assert!(alpha_str.contains("Workspace uses Rust 2021"));
    assert!(!alpha_str.contains("Beta uses Postgres JSONB"));

    let beta_mem = run(&store, &mut bob, ROOT, GROUP_RECALL, json!({})).unwrap();
    let beta_str = beta_mem.to_string();
    assert!(beta_str.contains("Beta uses Postgres JSONB"));
    assert!(beta_str.contains("Workspace uses Rust 2021"));
    assert!(!beta_str.contains("Alpha uses Redis cache"));
}

#[test]
fn channel_tools_auto_route_to_bound_fs_bus_or_external_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let bus_dir = dir.path().join("fs-bus");
    let store = GroupStore::new(dir.path());

    let mut cfg = crate::adapters::CollaborationAdaptersConfig::default();
    let mut fs_bus = crate::adapters::presets::build_mailbox_config(
        "filesystem-bus",
        Some(&bus_dir.display().to_string()),
    )
    .unwrap();
    fs_bus.enabled = true;
    fs_bus.transport = crate::adapters::AdapterTransport::Filesystem {
        root: Some(bus_dir.display().to_string()),
        format: crate::adapters::FilesystemFormat::JsonlBus,
    };
    cfg.mailbox.push(fs_bus);
    store.save_adapters_config(&cfg).unwrap();

    let mut profile = crate::model::GroupCollabProfile::default();
    profile.mailbox_adapter = Some("filesystem-bus".into());
    profile.channel = Some("release-room".into());
    let group = store
        .create_with_collab("Release Squad", ROOT, profile)
        .unwrap();

    let mut worker = caller("codex", "s-rel");
    let joined = run(
        &store,
        &mut worker,
        ROOT,
        GROUP_JOIN,
        json!({ "group": group.id, "alias": "Coder" }),
    )
    .unwrap();
    assert_eq!(joined["routing"]["channel"], "release-room");
    assert_eq!(joined["routing"]["mailbox_adapter"], "filesystem-bus");

    // Post and read WITHOUT specifying channel -> Rebon auto-routes to release-room!
    let posted = run(
        &store,
        &mut worker,
        ROOT,
        GROUP_CHANNEL_POST,
        json!({ "text": "Build green on branch rebon/rel" }),
    )
    .unwrap();
    assert_eq!(posted["adapter"], "filesystem-bus");
    assert_eq!(posted["channel"], "release-room");

    let read = run(&store, &mut worker, ROOT, GROUP_CHANNEL_READ, json!({})).unwrap();
    assert_eq!(read["adapter"], "filesystem-bus");
    assert_eq!(read["channel"], "release-room");
    assert!(read["messages"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Build green"));
}

#[test]
fn magpie_compatible_memory_tools_auto_route_to_group_and_isolate_across_groups() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path().join("groups"));
    let g_auth = store.create("Auth", ROOT).unwrap();
    let g_pay = store.create("Payments", ROOT).unwrap();

    let mut auth_agent = caller("claude-code", "auth-1");
    let mut pay_agent = caller("codex", "pay-1");
    run(
        &store,
        &mut auth_agent,
        ROOT,
        GROUP_JOIN,
        json!({ "group": g_auth.id, "alias": "AuthLead" }),
    )
    .unwrap();
    run(
        &store,
        &mut pay_agent,
        ROOT,
        GROUP_JOIN,
        json!({ "group": g_pay.id, "alias": "PayCoder" }),
    )
    .unwrap();

    // Saving without scope inside Auth group automatically isolates to group memory!
    let saved_auth = run(
        &store,
        &mut auth_agent,
        ROOT,
        MEMORY_SAVE,
        json!({ "text": "Auth group private token TTL is 15m", "tags": ["auth"] }),
    )
    .unwrap();
    assert_eq!(saved_auth["scope"], "group");
    assert!(saved_auth["federated_external"].as_array().unwrap().is_empty());

    // Explicit scope="team" promotes to shared project team memory.
    let saved_team = run(
        &store,
        &mut auth_agent,
        ROOT,
        MEMORY_SAVE,
        json!({ "text": "Team convention: use Rust 2024 edition", "scope": "team", "kind": "rule" }),
    )
    .unwrap();
    assert_eq!(saved_team["scope"], "team");

    // Payments group sees team memory, NEVER Auth group's private memory.
    let pay_hits = run(
        &store,
        &mut pay_agent,
        ROOT,
        MEMORY_SEARCH,
        json!({ "query": "token" }),
    )
    .unwrap();
    assert_eq!(pay_hits["count"], 0);

    let pay_team = run(
        &store,
        &mut pay_agent,
        ROOT,
        MEMORY_SEARCH,
        json!({ "query": "Rust 2024" }),
    )
    .unwrap();
    assert_eq!(pay_team["count"], 1);
    assert_eq!(pay_team["memories"][0]["scope"], "team");

    // Auth group sees its own private memory + memory_context reports group routing.
    let ctx_info = run(&store, &mut auth_agent, ROOT, MEMORY_CONTEXT, json!({})).unwrap();
    assert_eq!(ctx_info["in_group"], true);
    assert_eq!(ctx_info["default_write_scope"], "group");

    // Cross-group forget is refused.
    let err = run(
        &store,
        &mut pay_agent,
        ROOT,
        MEMORY_FORGET,
        json!({ "id": saved_auth["id"].as_str().unwrap() }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("another group"), "{err:#}");
}

#[test]
fn orchestrate_tools_list_bots_and_enqueue_approved_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let store = GroupStore::new(dir.path().join("groups"));
    store
        .set_agent_resident_bot("codex", true, Some(true))
        .unwrap();
    let mut router = caller("rebon", "router-main");

    let listed = run(&store, &mut router, ROOT, ORCHESTRATE_LIST_BOTS, json!({})).unwrap();
    assert!(listed["bots"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b["agent"] == "codex" && b["resident"] == true));

    let dispatched = run(
        &store,
        &mut router,
        ROOT,
        ORCHESTRATE_DISPATCH_BOTS,
        json!({
            "group_name": "Checkout Overhaul",
            "goal": "Implement and review new checkout API",
            "user_confirmed": true,
            "slots": [
                { "agent": "codex", "alias": "Coder", "role": "Implementer", "task": "Implement API", "isolation": "worktree" },
                { "agent": "claude-code", "alias": "Reviewer", "role": "Reviewer", "task": "Review API", "access": "read" }
            ]
        }),
    )
    .unwrap();
    assert_eq!(dispatched["dispatched"], true);
    assert_eq!(dispatched["bot_count"], 2);
    assert_eq!(store.list_bot_dispatches(5).len(), 1);
}
