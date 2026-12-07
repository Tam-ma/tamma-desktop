use super::{err_code, get, json, ok, outcome, root, Fx};

#[test]
fn replayed_commands_keep_the_original_children_across_reopen() {
    let fx = Fx::new();
    let service = fx.threads();
    let parent = root(&fx, &service, false);
    for (method, args, field, count) in [
        (
            "thread.delegate",
            json!({"role":"planner","task":"Sketch plan"}),
            "task",
            1,
        ),
        (
            "thread.panel",
            json!({"subject":"Review plan","members":2}),
            "subject",
            3,
        ),
    ] {
        let mut args = args;
        args["parent_thread_id"] = json!(parent);
        args["command_id"] = json!(format!("{method}-receipt"));
        let initial = ok(&service, method, args.clone());
        let reopened = fx.threads();
        let replay = ok(&reopened, method, args.clone());
        if method == "thread.delegate" {
            assert_eq!(
                replay["thread"]["thread_id"],
                initial["thread"]["thread_id"]
            );
            assert_eq!(replay["replayed"], true);
        } else {
            assert!(initial["panel_id"].is_string());
            assert_eq!(replay["panel_id"], initial["panel_id"]);
            assert_eq!(replay["members"], initial["members"]);
        }
        args[field] = json!("Changed request");
        assert_eq!(err_code(&reopened, method, args), "THREAD.COMMAND_ID_REUSE");
        assert_eq!(
            get(&reopened, &parent)["children"]
                .as_array()
                .unwrap()
                .len(),
            count
        );
    }
}

#[test]
fn settled_verdicts_reach_the_parent_context_and_survive_reopen() {
    let fx = Fx::new();
    let service = fx.threads();
    for (first, second, expected, final_state) in [
        (Some("approve"), Some("approve"), "approved", "approved"),
        (
            Some("request_changes"),
            Some("request_changes"),
            "changes_requested",
            "changes_requested",
        ),
        (
            Some("approve"),
            Some("request_changes"),
            "split",
            "escalated",
        ),
        (Some("approve"), None, "incomplete", "escalated"),
    ] {
        let parent = root(&fx, &service, false);
        for (account, verdict) in [("claude-work", first), ("codex-work", second)] {
            let review = json!({"verdict":verdict,"findings":[]});
            fx.factory
                .account(account)
                .next_turn(outcome(&review.to_string()));
        }
        let result = ok(
            &service,
            "thread.panel",
            json!({
                "parent_thread_id":parent, "subject":"Plan review", "members":2,
                "mode":"wait", "revision":"fixture-1"
            }),
        );
        let panel = &result["panel"];
        assert_eq!(panel["state"], final_state, "{panel}");
        assert_eq!(panel["result"]["outcome"], expected);
        assert_eq!(panel["result"]["independent_families"], 2);
        assert_eq!(
            panel["result"]["escalation"],
            json!((final_state == "escalated").then_some("human"))
        );
        let saved = get(&fx.threads(), &parent);
        let notices: Vec<_> = saved["context"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["kind"] == "panel_result")
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["payload"]["panel_id"], result["panel_id"]);
        assert_eq!(notices[0]["payload"]["result"], panel["result"]);
    }
}

#[test]
fn role_filters_and_admission_agree_on_aliases_and_unknown_roles() {
    let fx = Fx::new();
    let threads = fx.threads();
    let parent = root(&fx, &threads, false);
    for (name, expected) in [
        ("orc", Some("orchestrator")),
        ("developer", Some("implementer")),
        ("not-a-role", None),
    ] {
        let caps = ok(&threads, "thread.capabilities", json!({"role":name}));
        let ids: Vec<_> = caps["roles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected.into_iter().collect::<Vec<_>>());
    }
    for (method, args) in [
        (
            "thread.create",
            json!({"project_id":"sample","role":"not-a-role","title":"Plan"}),
        ),
        (
            "thread.delegate",
            json!({"parent_thread_id":parent,"task":"Plan","role":"not-a-role"}),
        ),
    ] {
        let err = threads.call(method, "test", args).unwrap_err();
        assert!(
            err.to_string().contains("not-a-role"),
            "{method}: names the unknown role"
        );
    }
    assert!(get(&threads, &parent)["children"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn paged_predecessor_history_resumes_before_the_last_returned_message() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let child = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id":parent,"title":"Review plans","task":"Review","role":"planner"}),
    );
    let child = &child["thread"];
    assert_eq!(child["title"], "Review plans");
    for text in ["first update", "second update"] {
        ok(&t, "thread.queue", json!({"thread_id":parent,"text":text}));
    }
    let history = |before| {
        t.thread_history(
            "payments",
            child["thread_id"].as_str(),
            None,
            true,
            before,
            1,
        )
        .unwrap()
    };
    let page = history(None);
    assert_eq!(page["thread"]["thread_id"], parent);
    assert_eq!(page["messages"][0]["body"], "second update");
    let cursor = page["next_before_ordinal"].as_i64().unwrap();
    assert_eq!(cursor, page["messages"][0]["ordinal"].as_i64().unwrap());
    let next = history(Some(cursor));
    assert_eq!(next["messages"][0]["body"], "first update");
    assert!(next["messages"][0]["ordinal"].as_i64().unwrap() < cursor);
    let origin = root(&fx, &t, false);
    ok(
        &t,
        "thread.queue",
        json!({"thread_id":origin,"text":"Original plan"}),
    );
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET fork_of=?1 WHERE thread_id=?2",
        rusqlite::params![origin, child["thread_id"].as_str().unwrap()],
    )
    .unwrap();
    let fork_history = history(None);
    assert_eq!(fork_history["thread"]["thread_id"], origin);
    assert_eq!(fork_history["messages"][0]["body"], "Original plan");
}

#[test]
fn waits_reject_a_cursor_from_another_thread_without_starting_a_waiter() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let other = root(&fx, &t, false);
    let queued = ok(
        &t,
        "thread.queue",
        json!({"thread_id":other,"text":"Plan review"}),
    );
    let message = queued["message_id"].as_str().unwrap();
    let error = t
        .call(
            "thread.wait",
            "test",
            json!({"thread_id":parent,"after_message_id":message,"timeout_ms":1000}),
        )
        .unwrap_err();
    assert_eq!(
        error.message,
        "after_message_id must belong to target thread"
    );
    assert_eq!(get(&t, &parent)["thread"]["work_state"], "idle");
}

#[test]
fn a_saved_worktree_link_prefers_its_owner_and_suppresses_empty_legacy_workflow_ids() {
    let fx = Fx::new();
    let t = fx.threads();
    let owner = root(&fx, &t, false);
    let fallback = root(&fx, &t, false);
    let conn = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    conn.execute(
        "UPDATE threads SET worktree_id='wt-plan', root_workflow_id='flow-plan' WHERE thread_id=?1",
        [&owner],
    )
    .unwrap();
    conn.execute(
        "UPDATE threads SET root_workflow_id='' WHERE thread_id=?1",
        [&fallback],
    )
    .unwrap();
    let reopened = fx.threads();
    let primary = reopened
        .worktree_link("wt-plan", &fallback)
        .unwrap()
        .unwrap();
    assert_eq!(primary.thread_id, owner);
    assert_eq!(primary.project_id.as_deref(), Some("payments"));
    assert_eq!(primary.root_workflow_id.as_deref(), Some("flow-plan"));
    let secondary = reopened
        .worktree_link("unlinked", &fallback)
        .unwrap()
        .unwrap();
    assert_eq!(secondary.thread_id, fallback);
    assert_eq!(secondary.root_workflow_id, None);
    assert!(reopened
        .worktree_link("unlinked", "missing")
        .unwrap()
        .is_none());
}

#[test]
fn rejecting_an_approval_by_id_queues_the_revision_once_across_a_restart() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = root(&fx, &t, false);
    let child = ok(&t, "thread.delegate", json!({"parent_thread_id":parent, "role":"architect", "task":"Draft a plan", "requires_approval":true}))["thread"]["thread_id"].as_str().unwrap().to_owned();
    ok(&t, "thread.drive", json!({"thread_id":child}));
    let approval = get(&t, &child)["approvals"][0]["approval_id"].clone();
    assert!(approval.is_string());
    // Restored work may be queued for settlement with its approval already present.
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET work_state='working' WHERE thread_id=?1",
        [&child],
    )
    .unwrap();
    fx.threads().drive(&child).unwrap();
    let restored = get(&t, &child);
    assert_eq!(restored["thread"]["work_state"], "waiting_for_approval");
    assert_eq!(restored["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(restored["approvals"][0]["approval_id"], approval);
    let params = json!({"approval_id":approval, "decision":"reject", "response":"Add estimates", "command_id":"edit-plan"});
    let result = ok(&t, "thread.respond", params.clone());
    assert_eq!(result["thread_id"], child);
    assert_eq!(result["work_state"], "working");
    let reopened = fx.threads();
    assert_eq!(ok(&reopened, "thread.respond", params), result);
    let saved = get(&reopened, &child);
    assert_eq!(saved["approvals"][0]["state"], "rejected");
    let transcript = ok(&reopened, "thread.messages", json!({"thread_id":child}));
    let revisions: Vec<_> = transcript["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["body"] == "Revision requested: Add estimates")
        .collect();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0]["state"], "queued");
}

#[test]
fn restored_projects_expose_the_saved_repository_and_default_damaged_thread_options() {
    let fx = Fx::new();
    let t = fx.threads();
    let id = root(&fx, &t, true);
    let conn = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    conn.execute("UPDATE threads SET options='{' WHERE thread_id=?1", [&id])
        .unwrap();
    let reopened = fx.threads();
    assert_eq!(get(&reopened, &id)["thread"]["options"], json!({}));
    let (title, repo) = reopened.project_repository("payments").unwrap().unwrap();
    assert_eq!(title, "Ship payments");
    assert_eq!(
        tamma_core::paths::canonicalize(repo).unwrap(),
        tamma_core::paths::canonicalize(&fx.repo).unwrap()
    );
    assert_eq!(reopened.project_repository("unregistered").unwrap(), None);
}

#[test]
fn incomplete_checkouts_and_terminal_parents_leave_no_merge_receipt() {
    let fx = Fx::new();
    let service = fx.threads();
    let parent = root(&fx, &service, false);
    let child = ok(
        &service,
        "thread.delegate",
        json!({
            "parent_thread_id": parent, "role": "planner", "task": "Draft an estimate"
        }),
    )["thread"]["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute("UPDATE threads SET workspace_mode='worktree', work_state='completed', worktree_id=NULL WHERE thread_id=?1", [&child]).unwrap();
    let mut cfg = fx.config();
    cfg.workspace = None;
    let detached = tamma_threads::Threads::open(cfg, fx.sink()).unwrap();
    let check = |t: &tamma_threads::Threads, message: &str| {
        let err = t
            .call("thread.merge_back", "test", json!({"thread_id": child}))
            .unwrap_err();
        assert_eq!(err.message, message);
        let transfers: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM thread_transfers WHERE source_thread_id=?1",
                [&child],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(transfers, 0);
        assert_eq!(super::state(t, &child), "completed");
    };
    check(&detached, "Workspace unavailable");
    check(&service, "Missing child checkout");
    db.execute(
        "UPDATE threads SET worktree_id='restored-checkout' WHERE thread_id=?1",
        [&child],
    )
    .unwrap();
    db.execute(
        "UPDATE threads SET worktree_path=NULL, repo_path=NULL WHERE thread_id=?1",
        [&parent],
    )
    .unwrap();
    check(&service, "Missing parent checkout");
    db.execute(
        "UPDATE threads SET work_state='completed' WHERE thread_id=?1",
        [&parent],
    )
    .unwrap();
    check(
        &service,
        "the parent thread no longer accepts merged context",
    );
}

#[test]
fn adding_a_missing_folder_names_the_input_and_creates_no_project() {
    let fx = Fx::new();
    let t = fx.threads();
    let before = t.project_folders().unwrap();
    let err = t
        .call(
            "project.add",
            "test",
            json!({"path":fx.repo.join("missing")}),
        )
        .unwrap_err();
    assert_eq!(err.message, "path does not exist");
    assert_eq!(t.project_folders().unwrap(), before);
}

#[test]
fn recovery_reattaches_the_registered_child_checkout_and_reuses_its_identity() {
    let fx = Fx::new();
    let t = fx.threads();
    let parent = ok(
        &t,
        "thread.create",
        json!({"title":"Plan", "project_id":"payments", "repo_path":fx.repo_str(), "workspace_mode":"shared"}),
    );
    let delegated = ok(
        &t,
        "thread.delegate",
        json!({"parent_thread_id":parent["thread_id"], "task":"Draft a plan", "role":"implementer", "isolation":"worktree"}),
    );
    let before = &delegated["thread"];
    let child = before["thread_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute("UPDATE threads SET workspace_state='pending', worktree_id=NULL, worktree_path=NULL, repo_path=NULL WHERE thread_id=?1", [child]).unwrap();
    let reopened = fx.threads();
    let recovered = reopened.recover().unwrap();
    assert_eq!(recovered["reconciled_checkouts"], 1);
    let after = get(&reopened, child);
    assert_eq!(after["thread"]["workspace_state"], "ready");
    for key in ["worktree_id", "worktree_path", "branch"] {
        assert!(before[key].is_string(), "{key}");
        assert_eq!(after["thread"][key], before[key], "{key}");
    }
    assert_eq!(reopened.recover().unwrap()["reconciled_checkouts"], 0);
}

#[test]
fn a_saved_thread_with_a_missing_checkout_retries_the_same_message_once_repaired() {
    let fx = Fx::new();
    let service = fx.threads();
    let created = ok(
        &service,
        "thread.create",
        json!({
            "project_id":"sample","role":"planner","title":"Plan","repo_path":fx.repo_str(),"workspace_mode":"worktree"
        }),
    );
    let id = created["thread_id"].as_str().unwrap();
    let checkout = created["worktree_path"].as_str().unwrap();
    let queued = ok(
        &service,
        "thread.queue",
        json!({"thread_id":id,"text":"Write the timeline"}),
    );
    let db = rusqlite::Connection::open(fx.home.join("threads/threads.sqlite")).unwrap();
    db.execute(
        "UPDATE threads SET worktree_path=NULL WHERE thread_id=?1",
        [id],
    )
    .unwrap();
    let error = service.drive(id).unwrap_err();
    assert_eq!(error.message, "Missing delegated worktree");
    let detail = get(&service, id);
    assert_eq!(detail["attempts"].as_array().unwrap().len(), 0);
    assert_eq!(detail["messages"][0]["message_id"], queued["message_id"]);
    assert_eq!(detail["messages"][0]["state"], "queued");
    db.execute(
        "UPDATE threads SET worktree_path=?1 WHERE thread_id=?2",
        [checkout, id],
    )
    .unwrap();
    let reopened = fx.threads();
    reopened.drive(id).unwrap();
    let after = get(&reopened, id);
    assert_eq!(after["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(after["attempts"][0]["state"], "completed");
    assert_eq!(after["messages"][0]["message_id"], queued["message_id"]);
}

#[test]
fn review_members_receive_the_subject_when_both_prompt_templates_need_an_unavailable_variable() {
    let fx = Fx::new();
    let prompts = fx.home.join("templates/prompts");
    for (folder, file) in [("review", "rubric.md"), ("tasks", "brief.md")] {
        std::fs::create_dir_all(prompts.join(folder)).unwrap();
        std::fs::write(prompts.join(folder).join(file), "Review {{edition}}").unwrap();
    }
    let service = fx.threads();
    let parent = root(&fx, &service, false);
    let panel = ok(
        &service,
        "thread.panel",
        json!({
            "parent_thread_id":parent,"subject":"Draft schedule","members":2
        }),
    );
    let members = panel["members"].as_array().unwrap();
    assert_eq!(members.len(), 2);
    for member in members {
        let id = member["thread_id"].as_str().unwrap();
        let queued = ok(&service, "thread.messages", json!({"thread_id":id}));
        assert_eq!(queued["messages"][0]["body"], "Review Draft schedule");
        service.drive(id).unwrap();
        let account = fx
            .factory
            .account(member["provider_instance_id"].as_str().unwrap());
        let requests = account.requests();
        assert!(requests
            .last()
            .unwrap()
            .input
            .contains("Review Draft schedule"));
        assert!(!requests.last().unwrap().input.contains("{{edition}}"));
    }
}

#[test]
fn a_custom_role_without_a_routing_override_asks_for_its_own_ranking() {
    let fx = Fx::new();
    let agents = fx.home.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("editor.toml"),
        r#"
display_name = "Editor"
description = "Edits plans."
prompt_template = "roles/reviewer"
default_workspace_mode = "scratch"
max_turns = 4
max_concurrent_instances = 3
"#,
    )
    .unwrap();
    let service = fx.threads();
    let parent = root(&fx, &service, false);
    for (method, input) in [
        (
            "thread.delegate",
            json!({"parent_thread_id":parent,"role":"editor","task":"Edit the draft"}),
        ),
        (
            "thread.panel",
            json!({"parent_thread_id":parent,"role":"editor","subject":"Draft","members":2}),
        ),
    ] {
        let error = service.call(method, "test", input).unwrap_err();
        assert_eq!(error.stable_code(), Some("ROLES.NEEDS_RANKING"), "{method}");
        assert_eq!(error.data.unwrap()["roles"], json!(["editor"]));
    }
    assert_eq!(get(&service, &parent)["children"], json!([]));
}
