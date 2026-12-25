//! Exercise the persisted handoff between cloud verification, Git and delivery.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{git, status, Harness};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tamma_workflows::{engine::WorkflowRow, service::CloudPlanner, Result, Workflows};

#[derive(Default)]
struct Capture {
    row: Mutex<Option<WorkflowRow>>,
    stop_after_start: bool,
    expired: bool,
}

impl CloudPlanner for Capture {
    fn enabled(&self) -> Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn start(&self, row: &WorkflowRow, _: &str) -> Result<String> {
        *self.row.lock().unwrap() = Some(row.clone());
        Ok("remote-fixture".into())
    }
    fn status(&self, _: &str) -> Result<String> {
        if self.stop_after_start {
            return Err(tamma_workflows::WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                tamma_workflows::ports::DAEMON_STOPPING,
                "Stopped at the cloud checkpoint",
            ));
        }
        Ok(if self.expired { "expired" } else { "completed" }.into())
    }
    fn cancel(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn catalog(&self) -> Result<tamma_workflows::service::CloudCatalogResult> {
        use tamma_workflows::service::{CloudCatalogEntry, CloudCatalogResult};
        let entry = |id: &str, title: &str| CloudCatalogEntry {
            id: id.into(),
            title: title.into(),
            description: None,
            workflow_version: Some("2.0.0".into()),
            tier: "full".into(),
            delivers_changes: true,
            roles: vec!["developer".into()],
            available: true,
            unavailable_reason: None,
        };
        Ok(CloudCatalogResult::Loaded(vec![
            entry("bugfix-fast", "Bugfix fast"),
            entry("issue-to-pr", "Issue to pull request"),
            entry("parallel-feature", "Parallel feature"),
        ]))
    }
}

struct Run {
    h: Harness,
    repo: PathBuf,
    wf: Workflows,
    row: WorkflowRow,
    tree: PathBuf,
    change: Value,
}

impl Run {
    fn new(local: bool) -> Self {
        let (h, repo) = Harness::new().with_git();
        let mut cfg = h.config();
        if local {
            cfg.ports.forge = Arc::new(common::LocalMergeForge);
        }
        let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        let capture = Arc::new(Capture::default());
        wf.set_cloud_planner(capture.clone());
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.set_project_config(Arc::new(|_| {
            Ok(json!({"test_command":["cargo","test"], "confirmed_commands":[["cargo","test"]]}))
        }));
        wf.workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Update the greeting.","test_command":["cargo","test"]}),
            "local:test",
        )
        .unwrap();
        let row = capture.row.lock().unwrap().take().unwrap();
        let tree = wf.cloud_worktree(&row).unwrap();
        std::fs::write(tree.join("README.md"), "hello from the branch\n").unwrap();
        let change = wf.cloud_commit(&row, "greeting").unwrap();
        Self {
            h,
            repo,
            wf,
            row,
            tree,
            change,
        }
    }

    fn saved(&self) -> Value {
        status(&self.h.open(), &self.row.workflow_id)["outputs"].clone()
    }
}

#[test]
fn syncing_a_moving_base_replaces_the_reviewed_tree_only_after_a_clean_merge() {
    for conflict in [true, false] {
        let run = Run::new(true);
        let file = if conflict { "README.md" } else { "base.txt" };
        std::fs::write(run.repo.join(file), "landed on main\n").unwrap();
        git(&run.repo, &["add", file]);
        git(&run.repo, &["commit", "-qm", "advance base"]);
        let (outcome, updated) = run.wf.cloud_sync(&run.row, Some(&run.change)).unwrap();
        if conflict {
            assert!(matches!(
                outcome,
                tamma_git::BranchSyncOutcome::Conflict { .. }
            ));
            assert!(updated.is_none());
            // The sync put the change on the branch before it met the conflict.
            let mut on_branch = run.change.clone();
            on_branch["on_branch"] = serde_json::json!(true);
            assert_eq!(run.saved()["implement"], on_branch);
            assert!(run.wf.cloud_checkout_matches(&run.row, &run.change));
        } else {
            assert!(matches!(
                outcome,
                tamma_git::BranchSyncOutcome::Synced { changed: true, .. }
            ));
            let updated = updated.unwrap();
            assert_ne!(updated["head"], run.change["head"]);
            assert_eq!(run.saved()["implement"], updated);
            assert!(run.wf.cloud_checkout_matches(&run.row, &updated));
            assert!(!run.wf.cloud_checkout_matches(&run.row, &run.change));
            assert_eq!(
                std::fs::read_to_string(run.tree.join(file)).unwrap(),
                "landed on main\n"
            );
        }
    }
}

#[test]
fn failed_verification_holds_delivery_until_checks_on_the_same_tree_pass() {
    for local in [true, false] {
        let run = Run::new(local);
        run.h.runner.outcomes(&[false]);
        assert!(!run
            .wf
            .cloud_deliver(&run.row, &run.change, || false)
            .unwrap());
        let saved = run.saved();
        assert_eq!(saved["premerge_check"]["revision"], run.change["head"]);
        assert_eq!(saved["premerge_check"]["passed"], false);
        assert!(saved.get("push").is_none());
        run.h.runner.outcomes(&[true]);
        assert!(run
            .wf
            .cloud_deliver(&run.row, &run.change, || false)
            .unwrap());
        let saved = run.saved();
        assert_eq!(saved["premerge_check"]["passed"], true);
        assert!(saved["pr"].is_object());
        if local {
            assert_eq!(saved["merge"]["merged"], true);
            assert_eq!(
                std::fs::read_to_string(run.repo.join("README.md")).unwrap(),
                "hello from the branch\n"
            );
        } else {
            assert!(saved.get("merge").is_none());
            let effects = run.h.forge.performed();
            assert!(run
                .wf
                .cloud_deliver(&run.row, &run.change, || false)
                .unwrap());
            assert_eq!(run.h.forge.performed().len(), effects.len());
        }
    }
}

#[test]
fn a_cloud_operation_reads_the_answer_to_its_own_approval() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let capture = Arc::new(Capture {
        stop_after_start: true,
        ..Default::default()
    });
    wf.set_cloud_planner(capture.clone());
    let stopped = wf
        .workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr",
        "project_id":"shop","brief":"Refresh the greeting."}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(
        stopped.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    let row = capture.row.lock().unwrap().clone().unwrap();
    let action = "document-type:plan";
    wf.governance_dial_set(json!({"value":0}), "local:test")
        .unwrap();
    let mut previous = Value::Null;
    for (response, expected) in [("accept", true), ("reject", false)] {
        let handled = std::cell::Cell::new(false);
        let allowed = wf
            .authorize_cloud_action(Some(&row), action, "Approve this plan", || {
                let card = common::pending_task(&wf, &row.workflow_id);
                if !card.is_null() {
                    assert_eq!(card["action_key"], action);
                    assert_ne!(card["task_id"], previous);
                    common::respond(&wf, &card, response, json!({}));
                    assert!(!handled.replace(true));
                }
                false
            })
            .unwrap();
        assert!(handled.get());
        assert_eq!(allowed, expected);
        let inbox = wf
            .task_inbox(json!({"workflow_id":row.workflow_id,"state":"all"}))
            .unwrap();
        previous = inbox["tasks"][0]["task_id"].clone();
    }
    let mut stale = row.clone();
    stale.generation += 1;
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    assert!(!wf
        .authorize_cloud_action(Some(&stale), action, "Stale", || false)
        .unwrap());
    assert!(wf
        .authorize_cloud_action(Some(&row), action, "Current", || false)
        .unwrap());
    assert!(!wf
        .authorize_cloud_action(Some(&row), action, "Cancelled", || true)
        .unwrap());
}

#[test]
fn missing_worktree_inputs_preserve_the_reviewed_snapshot() {
    let run = Run::new(true);
    let mut cfg = run.h.config();
    cfg.ports.workspace = None;
    let no_workspace = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    let mut no_repo = run.row.clone();
    no_repo.params["repo_path"] = Value::Null;
    for (wf, row, expected) in [
        (&no_workspace, &run.row, tamma_core::ErrorCode::Conflict),
        (&run.wf, &no_repo, tamma_core::ErrorCode::InvalidParams),
    ] {
        for error in [
            wf.cloud_worktree(row).unwrap_err(),
            wf.cloud_commit(row, "next").unwrap_err(),
            wf.cloud_sync(row, Some(&run.change)).unwrap_err(),
        ] {
            assert_eq!(error.code, expected);
        }
        assert_eq!(run.saved()["implement"], run.change);
    }
    assert!(!no_workspace.cloud_checkout_matches(&run.row, &run.change));
    assert!(!run.wf.cloud_checkout_matches(&run.row, &json!({})));
    let replay = run.wf.cloud_commit(&run.row, "greeting").unwrap();
    assert_eq!(replay, run.change);
}

#[test]
fn recovery_rearms_a_cloud_backoff_then_resumes_the_same_stage_once() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.set_delayed_kicker(Arc::new(|_, _| {}));
    wf.set_cloud_planner(Arc::new(Capture {
        expired: true,
        ..Default::default()
    }));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    let run = wf.workflow_start(json!({
        "definition_id":"tamma-ai.issue-to-pr", "issue_id":"EXAMPLE-40", "project_id":"shop",
        "repo_path":repo, "brief":"Review the invoice total."
    }), "local:test").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(run["status"], "waiting");
    let checkpoint = &run["outputs"]["issue-to-pr"];
    assert_eq!(checkpoint["continuations"], 1);
    let delay = checkpoint["retry_after_ms"].as_i64().unwrap() - h.clock_now();
    assert!(delay > 1);
    drop(wf);

    h.clock.advance(1);
    let reopened = h.open();
    reopened.set_cloud_planner(Arc::new(Capture::default()));
    reopened.set_kicker(Arc::new(|_| {}));
    let timers = Arc::new(Mutex::new(Vec::new()));
    let sink = timers.clone();
    reopened.set_delayed_kicker(Arc::new(move |id, ms| sink.lock().unwrap().push((id, ms))));
    reopened.recover().unwrap();
    let deadlines = timers.lock().unwrap().clone();
    assert!(!deadlines.is_empty());
    let expected = (id.to_owned(), u64::try_from(delay - 1).unwrap());
    assert!(deadlines.iter().all(|deadline| deadline == &expected));
    assert!(!reopened.resume_backoff(id).unwrap());
    assert_eq!(status(&reopened, id)["outputs"]["issue-to-pr"], *checkpoint);
    h.clock.advance(delay - 1);
    assert!(reopened.resume_backoff(id).unwrap());
    assert!(!reopened.resume_backoff(id).unwrap());
    reopened.drive(id).unwrap();
    assert_eq!(status(&reopened, id)["stages"][0]["state"], "done");
}

#[test]
fn chat_selects_a_cloud_playbook_and_preserves_the_persons_request_for_the_planner() {
    use tamma_workflows::ports::{ChatReply, ToolCall};
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(Capture::default());
    wf.set_cloud_planner(cloud.clone());
    wf.set_project_folder(Arc::new(move |_| Ok(Some(repo.clone()))));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    wf.set_kicker(Arc::new(|_| {}));
    for (request, explicit, expected) in [
        (
            "Parallel work to fix invoice totals",
            None,
            "parallel-feature",
        ),
        ("Fix the invoice total", None, "bugfix-fast"),
        ("Fix invoice ordering", Some("issue-to-pr"), "issue-to-pr"),
    ] {
        let mut args = json!({"definition_id":"adl.plan","brief":"Draft wording from the model"});
        if let Some(playbook) = explicit {
            args["playbook"] = json!(playbook);
        }
        h.chat.push(ChatReply {
            models: Default::default(),
            text: "Starting work.".into(),
            tool_calls: vec![ToolCall {
                tool: "workflow.start".into(),
                args,
            }],
            provider_instance_id: Some("scripted".into()),
            output_tokens: 1,
        });
        let chat = wf
            .orc_chat(json!({"text":request,"project_id":"shop"}), "local:test")
            .unwrap();
        let started = &chat["tool_results"][0];
        assert_eq!(started["status"], "completed", "{started}");
        let id = started["result"]["workflow_id"].as_str().unwrap();
        wf.drive(id).unwrap();
        let row = cloud.row.lock().unwrap().clone().unwrap();
        assert_eq!(row.workflow_id, id);
        assert_eq!(row.definition_id, format!("tamma-ai.{expected}"));
        assert_eq!(row.params["brief"], request);
    }
}

#[test]
fn a_development_turn_reads_the_latest_plan_spec_and_unresolved_review_after_restart() {
    use tamma_workflows::devruns::{coding, stages::ScriptedDevAgent, DevStart, Kind};
    let run = Run::new(false);
    let id = &run.row.workflow_id;
    for (seq, role, stage, text) in [
        (1, "planner", "clarify", "Superseded clarification."),
        (2, "planner", "plan", "Support invoices in EUR."),
        (3, "tester", "spec", "Assert the invoice rounds down."),
        (4, "reviewer", "review", "Handle receipts with no VAT."),
    ] {
        run.wf
            .keep_cloud_output(&run.row, "run-1", role, stage, seq, text)
            .unwrap();
    }
    let db = rusqlite::Connection::open(run.h.config().dir.join("workflows.sqlite")).unwrap();
    let agent = ScriptedDevAgent::new();
    let mut cfg = run.h.config();
    cfg.ports.dev_agent = Some(agent.clone());
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.set_kicker(Arc::new(|_| {}));
    for (attempt, expected) in [
        (0, "Handle receipts with no VAT."),
        (1, "Show the tax currency."),
    ] {
        let state = if attempt == 0 {
            json!({})
        } else {
            json!({"previous_review":{"issues":[{"id":"TAX","description":expected}]}})
        };
        db.execute("UPDATE workflows SET status='running',outputs=json_set(outputs,'$.implement',json(?2)) WHERE workflow_id=?1",rusqlite::params![id,state.to_string()]).unwrap();
        let child = wf
            .devrun_start(&DevStart {
                kind: Kind::Coding,
                project_id: "shop".into(),
                thread_id: None,
                work_workflow_id: id.clone(),
                work_stage: format!("implement/{attempt}"),
                parent_run_id: None,
                request: "Update invoice totals.".into(),
                labels: vec![],
                worktree: run.tree.clone(),
                origin: "chat".into(),
                request_id: Some(format!("req-{attempt}")),
                test_command: None,
                lint_command: None,
                base_oid: None,
                single_session: false,
                direct_fix_reason: None,
            })
            .unwrap();
        agent.fail(
            Kind::Coding,
            coding::DESIGN,
            tamma_workflows::ports::PortError::waiting_for_limits(
                &json!({"accounts":[{"id":"fixture"}]}),
            ),
        );
        wf.devrun_drive(&child).unwrap();
        let call = agent.calls().pop().unwrap();
        for content in [
            "Support invoices in EUR.",
            "Assert the invoice rounds down.",
            expected,
        ] {
            assert!(call.prompt.contains(content), "{content}");
        }
        assert!(!call.prompt.contains("Superseded clarification."));
        if attempt == 1 {
            assert!(!call.prompt.contains("Handle receipts with no VAT."));
        }
    }
}

#[test]
fn a_missing_approved_requirements_record_never_yields_an_empty_planner_brief() {
    let run = Run::new(false);
    for gate in [
        json!({"state":"accepted"}),
        json!({"state":"accepted","run_id":"req-removed"}),
    ] {
        let mut row = run.row.clone();
        row.params["requirements"] = gate;
        let err = run.wf.requirements_brief(&row).unwrap_err();
        assert_eq!(err.code, tamma_core::ErrorCode::InvalidParams);
        assert!(err
            .message
            .contains("approved requirements document is missing"));
    }
}

/// A cloud step's command is gated at the level the rules gave that call
/// (`authorize_cloud_action_at_level`): it runs exactly when that level is within the dial, and
/// the routing and its decision record carry that level, not the action's catalog level
/// (`shell.run.local` is 40 in the catalog; a script the rules raised is gated at 85).
#[test]
fn a_cloud_command_is_gated_and_recorded_at_its_classified_level() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let capture = Arc::new(Capture {
        stop_after_start: true,
        ..Default::default()
    });
    wf.set_cloud_planner(capture.clone());
    let _ = wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr",
        "project_id":"shop","brief":"Refresh the greeting."}),
        "local:test",
    );
    let row = capture.row.lock().unwrap().clone().unwrap();
    let asked = |wf: &Workflows| !common::pending_task(wf, &row.workflow_id).is_null();

    // Exactly at the dial: runs, with no card (a card would end the wait unanswered).
    wf.governance_dial_set(json!({"value":85}), "local:test")
        .unwrap();
    assert!(wf
        .authorize_cloud_action_at_level(Some(&row), "shell.run.local", 85, "Run?", || asked(&wf))
        .unwrap());
    assert!(!asked(&wf));
    // One above the dial: a card for the person (the call stops waiting once it is open).
    assert!(!wf
        .authorize_cloud_action_at_level(Some(&row), "shell.run.local", 86, "Run?", || asked(&wf))
        .unwrap());
    assert!(asked(&wf));

    // Recorded at the gated level, never the catalog's 40: the 85 that ran within the dial,
    // and the 86 that went to the person.
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let routes: Vec<(String, i64)> = conn
        .prepare(
            "SELECT body FROM orc_messages WHERE channel = 'agent' AND kind = 'decision.route'",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|b| serde_json::from_str::<Value>(&b.unwrap()).unwrap())
        .filter(|b| b["action_key"] == "shell.run.local")
        .map(|b| {
            (
                b["decision"].as_str().unwrap().to_owned(),
                b["threshold"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        routes,
        [
            ("self_approve".to_owned(), 85),
            ("route_human".to_owned(), 86)
        ]
    );
    let levels: Vec<i64> = h
        .events_of(tamma_workflows::decision::DECISION_MADE_EVENT)
        .into_iter()
        .filter(|a| a["actionId"] == "shell.run.local")
        .map(|a| a["level"].as_i64().unwrap())
        .collect();
    assert!(levels.contains(&85), "{levels:?}");
    assert!(
        !levels.contains(&40),
        "the catalog level was recorded: {levels:?}"
    );
}

#[test]
fn stale_cached_premerge_check_is_rechecked_before_cloud_delivery() {
    let run = Run::new(true);
    let conn =
        rusqlite::Connection::open(run.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    // Inject a cached passing premerge_check created under an older guard (no guard_version).
    let stale = json!({
        "revision": run.change["head"],
        "passed": true,
        "failed_checks": [],
        "verification": {},
    });
    conn.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.premerge_check', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![run.row.workflow_id, stale.to_string()],
    )
    .unwrap();
    // If cloud_deliver trusts the stale record without rechecking, this failing outcome is never
    // consulted and delivery succeeds. With guard_version enforcement, it must recheck and fail.
    run.h.runner.outcomes(&[false]);
    assert!(
        !run.wf
            .cloud_deliver(&run.row, &run.change, || false)
            .unwrap(),
        "stale premerge_check without current guard_version must be rechecked before cloud delivery"
    );
    let saved = run.saved();
    assert_eq!(saved["premerge_check"]["passed"], false, "{saved}");
    assert!(saved.get("push").is_none(), "{saved}");
    assert!(saved.get("pr").is_none(), "{saved}");
    assert!(saved.get("merge").is_none(), "{saved}");
}

/// The daemon's `file_issue` step asks through an action card when the dial is below the
/// action's level (65). Only the person's answer there approves it: the Orchestrator, an agent
/// or a schedule answering that card is refused, and nothing is approved until the person is.
#[test]
fn only_the_person_approves_a_file_issue_card() {
    let h = Harness::new();
    let wf = h.open();
    wf.set_kicker(Arc::new(|_| {}));
    let capture = Arc::new(Capture {
        stop_after_start: true,
        ..Default::default()
    });
    wf.set_cloud_planner(capture.clone());
    wf.workflow_start(
        json!({"definition_id":"tamma-ai.issue-to-pr",
        "project_id":"shop","brief":"Refresh the greeting."}),
        "local:test",
    )
    .unwrap_err();
    let row = capture.row.lock().unwrap().clone().unwrap();
    wf.governance_dial_set(json!({"value":50}), "local:test")
        .unwrap();
    let handled = std::cell::Cell::new(false);
    let allowed = wf
        .authorize_cloud_action(Some(&row), "file_issue", "File the issue?", || {
            let card = common::pending_task(&wf, &row.workflow_id);
            if !card.is_null() && !handled.get() {
                assert_eq!(card["action_key"], "file_issue");
                for (i, who) in ["orc:shop:orc-1", "orchestrator", "agent:reviewer", "schedule:nightly"]
                    .iter()
                    .enumerate()
                {
                    let e = wf
                        .task_respond(
                            json!({"task_id": card["task_id"], "expected_revision": card["revision"],
                                   "command_id": format!("not-person-{i}"), "response": "accept"}),
                            who,
                        )
                        .unwrap_err();
                    assert_eq!(e.stable_code(), Some("FILE_ISSUE.PERSON_REQUIRED"), "{who}");
                }
                // Still waiting for the person: the refused answers changed nothing.
                assert_eq!(common::pending_task(&wf, &row.workflow_id)["task_id"], card["task_id"]);
                common::respond(&wf, &card, "accept", json!({}));
                handled.set(true);
            }
            false
        })
        .unwrap();
    assert!(handled.get());
    assert!(allowed);
}

/// #1267: a run on Tamma AI has no step yet that takes another reading back into the run. Its
/// delivery approval names what nobody decided, says what a "no" does before the person
/// chooses, and is only the person's. A "no" delivers nothing and loses nothing.
#[test]
fn a_cloud_delivery_with_undecided_behaviour_is_asked_and_a_no_keeps_the_change() {
    for (response, expected) in [("accept", true), ("reject", false)] {
        let (h, repo) = Harness::new().with_git();
        let wf = h.open();
        wf.set_kicker(Arc::new(|_| {}));
        let capture = Arc::new(Capture {
            stop_after_start: true,
            ..Default::default()
        });
        wf.set_cloud_planner(capture.clone());
        // The dial alone never delivers an open point.
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.workflow_start(
            json!({"definition_id":"tamma-ai.issue-to-pr","repo_path":repo,
            "project_id":"shop","brief":"Update the greeting.","test_command":["cargo","test"]}),
            "local:test",
        )
        .unwrap_err();
        let row = capture.row.lock().unwrap().clone().unwrap();
        let tree = wf.cloud_worktree(&row).unwrap();
        std::fs::write(tree.join("README.md"), "hello from the branch\n").unwrap();
        wf.cloud_commit(&row, "greeting").unwrap();
        assert!(wf.undecided_delivery(&row).unwrap().is_none());

        let point = |case: &str| {
            json!({"undecided": case, "built": "it is greeted", "other": "it is refused",
                "example": {"when": "greet nobody", "built": "hello", "other": "an error"}, "touches": []})
        };
        let reply =
            |points: Value| json!({"verdict":"approve","issues":[],"undecided":points}).to_string();
        // Both seats name it; one of several cannot drop it. An older reply names nothing.
        wf.undecided_cloud_reviewed(
            &row,
            "seat-0",
            &reply(json!([point("An empty name")])),
            false,
        )
        .unwrap();
        let dropped =
            json!([{"id":"p1","because":"unobservable","touches":[],"why":"nobody looks"}]);
        wf.undecided_cloud_reviewed(&row, "seat-1", &reply(dropped), false)
            .unwrap();
        wf.undecided_cloud_reviewed(
            &row,
            "seat-2",
            r#"{"verdict":"approve","issues":[]}"#,
            false,
        )
        .unwrap();
        assert!(wf
            .undecided_cloud_brief(&row)
            .unwrap()
            .contains("[p1] An empty name"));

        let open = wf.undecided_delivery(&row).unwrap().unwrap();
        assert_eq!(open.ids, ["p1"]);
        assert!(!open.shared.contains("An empty name"), "{}", open.shared);
        let folder = tree.file_name().unwrap().to_str().unwrap();
        for text in [
            "An empty name",
            "Built: it is greeted",
            "Other reading: it is refused",
            "greet nobody",
            "Reject to deliver nothing: this run then ends without a merge",
            folder,
        ] {
            assert!(open.local.contains(text), "{text}: {}", open.local);
        }

        let handled = std::cell::Cell::new(false);
        let delivered = wf
            .ask_undecided_delivery(&row, &open, || {
                let card = common::pending_task(&wf, &row.workflow_id);
                if card.is_null() || handled.get() {
                    return false;
                }
                assert!(!card.to_string().contains("An empty name"), "{card}");
                let local = wf
                    .task_inbox_local(json!({"workflow_id": row.workflow_id}))
                    .unwrap();
                assert_eq!(local["tasks"][0]["subject"]["local_summary"], open.local);
                let refused = wf
                    .task_respond(
                        json!({"task_id": card["task_id"], "expected_revision": card["revision"],
                            "command_id": "not-the-person", "response": response}),
                        "agent:reviewer",
                    )
                    .unwrap_err();
                assert_eq!(
                    refused.stable_code(),
                    Some(tamma_workflows::undecided::PERSON_ONLY)
                );
                common::respond(&wf, &card, response, json!({}));
                handled.set(true);
                false
            })
            .unwrap();
        assert!(handled.get());
        assert_eq!(delivered, expected);
        assert_eq!(wf.undecided_delivery(&row).unwrap().is_none(), expected);
        drop(wf);

        // The change and the point outlive a restart, and the run's own result says where the
        // change is and what the person can do with it.
        let wf = h.open();
        wf.set_kicker(Arc::new(|_| {}));
        let details = wf.undecided_details(&row.workflow_id).unwrap();
        assert_eq!(details[0]["state"], if expected { "kept" } else { "open" });
        assert_eq!(details[0]["question"], "An empty name");
        assert_eq!(
            std::fs::read_to_string(tree.join("README.md")).unwrap(),
            "hello from the branch\n"
        );
        if !expected {
            wf.set_cloud_planner(Arc::new(Capture::default()));
            wf.recover().unwrap();
            wf.drive(&row.workflow_id).unwrap();
            let check = status(&wf, &row.workflow_id)["completion_check"].to_string();
            for text in [
                "One behaviour is not decided, so the change was not merged.",
                "Reply with the behaviour you want",
            ] {
                assert!(check.contains(text), "{text}: {check}");
            }
        }
    }
}
