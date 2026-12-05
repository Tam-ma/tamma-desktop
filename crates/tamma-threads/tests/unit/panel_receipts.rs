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
        assert!(err.to_string().contains("not-a-role"), "{err}");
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
