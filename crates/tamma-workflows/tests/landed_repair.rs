//! A request arriving at the merge gate first affects verification on the landed commit.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use common::{pending_task, respond, status, Harness, LocalMergeForge};
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_workflows::ports::{ChatModel, ChatReply, ChatRequest, ImplementPhase, PortError};

#[derive(Debug)]
struct ConfirmDelivered;

impl ChatModel for ConfirmDelivered {
    fn reply(&self, request: &ChatRequest) -> Result<ChatReply, PortError> {
        let (_, raw) = request.prompt.split_once("Evidence:\n").unwrap();
        let evidence: Value = serde_json::from_str(raw).unwrap();
        let items = evidence["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| json!([{"text": "Requested change", "done": true}]))
            .collect::<Vec<_>>();
        let tasks = vec![true; evidence["plan_tasks"].as_array().unwrap().len()];
        Ok(ChatReply {
            text: json!({"landing_goal":"local_merge","sources":items,"tasks":tasks}).to_string(),
            tool_calls: vec![],
            models: Default::default(),
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// Runs `tests/ready.rs` against the checkout as cargo would: a test that compares
/// `app::status()` with "ready: yes" needs every character of it in `src/lib.rs`; one that
/// only checks it contains "ready" needs only that word. The scripted outcomes come first,
/// and each call is recorded on the harness runner.
#[derive(Debug)]
struct ReadyRunner(Arc<tamma_workflows::ports::ScriptedRunner>);

impl tamma_workflows::ports::CommandRunner for ReadyRunner {
    fn run(
        &self,
        cwd: &std::path::Path,
        argv: &[String],
        timeout: std::time::Duration,
    ) -> tamma_workflows::ports::CommandOutcome {
        let scripted = self.0.run(cwd, argv, timeout);
        let (Ok(test), true) = (
            std::fs::read_to_string(cwd.join("tests/ready.rs")),
            scripted.exit_code == Some(0),
        ) else {
            return scripted;
        };
        let code = std::fs::read_to_string(cwd.join("src/lib.rs")).unwrap_or_default();
        let wants = if test.contains(".contains(") {
            "ready"
        } else {
            "\"ready: yes\""
        };
        if !test.contains("status()") || code.contains(wants) {
            return scripted;
        }
        tamma_workflows::ports::CommandOutcome {
            exit_code: Some(101),
            output_tail: "test ac1_ready ... FAILED\n\ntest result: FAILED. 0 passed; 1 failed"
                .into(),
            ..scripted
        }
    }

    fn is_confined(&self) -> bool {
        self.0.is_confined()
    }
}

fn readiness_project() -> (Harness, std::path::PathBuf) {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn ready() -> bool { false }\n",
    )
    .unwrap();
    common::git(&repo, &["add", "."]);
    common::git(&repo, &["commit", "-qm", "seed readiness project"]);
    (h, repo)
}

#[test]
fn landed_test_count_revision_reaches_the_implementer_and_verifies_its_change() {
    let (h, repo) = readiness_project();
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    cfg.ports.chat = Arc::new(ConfirmDelivered);
    let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
    wf.governance_dial_set(json!({"value":75}), "local:test")
        .unwrap();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command":["cargo","test"],"confirmed_commands":[["cargo","test"]]}))
    }));
    h.implementer.on(
        ImplementPhase::Green,
        &[("src/lib.rs", "pub fn ready() -> bool { true }\n")],
    );
    h.implementer.on(
        ImplementPhase::Fix,
        &[(
            "tests/ready.rs",
            "#[test]\nfn ready_after_start() { assert!(app::ready()); }\n",
        )],
    );
    h.runner.outcomes(&[false, true, true, true, true, true]);
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "project_id": "shop",
                "repo_path": repo, "brief": "Report readiness.", "test_command": ["cargo", "test"]
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let merge = pending_task(&wf, id);
    assert_eq!(merge["action_key"], "effect:git.merge.base");
    wf.record_turn_input(id, "extra-test", "Also add one test for readiness.")
        .unwrap();
    respond(&wf, &merge, "accept", json!({}));
    let task = pending_task(&wf, id);
    assert_eq!(task["subject"]["failed_checks"], json!(["test_count"]));
    wf.governance_dial_set(json!({"value":100}), "local:test")
        .unwrap();
    respond(
        &wf,
        &task,
        "request_revision",
        json!({"feedback":"Write the missing readiness test."}),
    );
    assert!(
        h.implementer
            .calls()
            .iter()
            .any(|call| call.phase == ImplementPhase::Fix),
        "the repair never reached the implementer"
    );
    assert!(repo.join("tests/ready.rs").is_file());
    assert_eq!(status(&wf, id)["completion_check"]["verdict"], "all_done");
}

/// Drive each pre-merge gate independently. The producer of the repair request
/// and the consumer of its diagnosis both see only the failing check.
#[test]
fn every_premerge_check_names_its_own_gap_in_the_fix_turn() {
    const OLD: &str =
        "#[test]\nfn baseline() { assert!(include_str!(\"../README.md\").contains(\"hello\")); }\n";
    const NEW: &str = "#[test]\nfn ac1_ready() { assert!(app::ready()); }\n";
    let gates = [
        "tests_on_head",
        "tests_kept",
        "test_count",
        "acceptance",
        "exact_strings",
        "run_command",
    ];
    for gate in gates {
        let (mut h, repo) = readiness_project();
        if gate == "exact_strings" {
            h.test_runner = Some(Arc::new(ReadyRunner(h.runner.clone())));
        }
        std::fs::create_dir(repo.join("tests")).unwrap();
        std::fs::write(repo.join("tests/old.rs"), OLD).unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"scripts":{"deploy:local":"node deploy.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("deploy.js"),
            "require('node:fs').accessSync('src/lib.rs');\n",
        )
        .unwrap();
        common::git(&repo, &["add", "."]);
        common::git(&repo, &["commit", "-qm", "seed checks"]);
        let mut cfg = h.config();
        cfg.ports.forge = Arc::new(LocalMergeForge);
        cfg.ports.chat = Arc::new(ConfirmDelivered);
        let wf = common::open_after_tutorial(cfg, tamma_workflows::null_sink()).unwrap();
        wf.set_project_config(Arc::new(|_| {
            Ok(json!({
                "test_command":["cargo","test"],
                "confirmed_commands":[["cargo","test"],["npm","run","deploy:local"]]
            }))
        }));
        let brief = match gate {
            "run_command" => "Report readiness. Check it with `deploy:local`.",
            "test_count" => "Report readiness and add one test.",
            _ => "Report readiness.",
        };
        let mut green = vec![(
            "src/lib.rs",
            if gate == "exact_strings" {
                "pub fn ready() -> bool { true }\npub fn status() -> String { \"ready: yes\".into() }\n"
            } else {
                "pub fn ready() -> bool { true }\n"
            },
        )];
        if gate == "tests_kept" {
            green.push(("tests/old.rs", "// removed\n"));
        }
        // The criterion's exact string, tested only for a part of it, so a change of its last
        // character goes unnoticed; the fix round compares it literally.
        const LOOSE: &str =
            "#[test]\nfn ac1_ready() { assert!(app::status().contains(\"ready\")); }\n";
        const EXACT: &str =
            "#[test]\nfn ac1_ready() { assert_eq!(app::status(), \"ready: yes\"); }\n";
        if gate == "exact_strings" {
            green.push(("tests/ready.rs", LOOSE));
        }
        h.implementer.on(ImplementPhase::Green, &green);
        h.implementer.on(
            ImplementPhase::Fix,
            &[
                (
                    "tests/ready.rs",
                    if gate == "exact_strings" { EXACT } else { NEW },
                ),
                ("tests/old.rs", OLD),
            ],
        );
        let outcomes: &[bool] = match gate {
            "tests_on_head" => &[false, true, false, true, true, true],
            "run_command" => &[false, true, true, false, true, true, true, true, true],
            _ => &[false, true, true, true, true, true],
        };
        h.runner.outcomes(outcomes);
        wf.governance_dial_set(json!({"value":0}), "local:test")
            .unwrap();
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "project_id": "shop",
                    "repo_path": repo, "brief": brief, "test_command": ["cargo", "test"]
                }),
                "local:test",
            )
            .unwrap();
        let id = started["workflow_id"].as_str().unwrap();
        if gate == "acceptance" || gate == "exact_strings" {
            let criterion = if gate == "acceptance" {
                "- AC-1: Reports readiness."
            } else {
                "- AC-1: Shows readiness as 'ready: yes'."
            };
            let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
            db.execute_batch("INSERT INTO requirements_runs
                (run_id, workflow_id, engine, project_id, thread_id, wire_thread_id, origin,
                 status, phase, stage, waiting_for, max_rounds, started_at_ms, updated_at_ms)
                VALUES ('req-fixture','adl.requirements','local','shop','thread','wire','chat','completed','done','approve','none',1,0,0);
            ").unwrap();
            db.execute(
                "INSERT INTO requirements_data (run_id,request,document) VALUES ('req-fixture','Report readiness',?1)",
                [format!("## Acceptance criteria\n{criterion}")],
            )
            .unwrap();
            let accepted = json!({"state":"accepted","engine":"local","run_id":"req-fixture"});
            db.execute(
                "UPDATE workflows SET params=json_set(params,'$.requirements',json(?1)) WHERE workflow_id=?2",
                rusqlite::params![accepted.to_string(), id],
            ).unwrap();
        }
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        respond(&wf, &pending_task(&wf, id), "accept", json!({}));
        let fixes: Vec<_> = h
            .implementer
            .calls()
            .into_iter()
            .filter(|c| c.phase == ImplementPhase::Fix)
            .collect();
        assert_eq!(fixes.len(), 1, "{gate}");
        let issues = fixes[0].diagnosis.as_ref().unwrap()["issues"]
            .as_array()
            .unwrap();
        assert_eq!(
            issues.iter().map(|i| &i["id"]).collect::<Vec<_>>(),
            [&json!(format!("check-{gate}"))],
            "{gate}"
        );
        let result = status(&wf, id);
        assert_eq!(
            result["completion_check"]["verdict"], "all_done",
            "{gate}: {}",
            result["escalation"]
        );
        // The completion report is the gate inventory exposed to callers. A new
        // verification check must acquire a repair scenario in this matrix.
        let measured: std::collections::BTreeSet<_> = result["completion_check"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|check| check["id"].as_str().unwrap())
            .filter_map(|id| match id {
                "tests_on_base" => Some("tests_on_head"),
                "end_state" | "nothing_waiting" | "review" | "visual_verify" | "landed"
                | "tasks" | "ask_completed" | "decision_gate" => None,
                check => Some(check),
            })
            .collect();
        assert_eq!(measured, gates.into_iter().collect());
        assert!(repo.join("tests/ready.rs").is_file(), "{gate}");
    }
}

#[test]
fn verified_standalone_work_still_needs_a_completion_decision_at_a_low_dial() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({"test_command":["node","check.js"],"confirmed_commands":[["node","check.js"]]}))
    }));
    for (dial, id, expected) in [(0, "low", "not_finished"), (100, "high", "all_done")] {
        wf.governance_dial_set(json!({"value":dial}), "local:test")
            .unwrap();
        h.runner.outcomes(&[true]);
        let report = wf
            .standalone_completion(id, "completed", Some(&repo))
            .unwrap()
            .unwrap();
        assert_eq!(report["verdict"], expected, "{report}");
        let failed: Vec<_> = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["ok"] == false)
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        if dial == 0 {
            assert_eq!(failed, ["decision_gate"]);
            assert_eq!(report["next_step"]["action"], "answer_decision");
        } else {
            assert!(failed.is_empty());
            assert!(report.get("next_step").is_none());
        }
        assert_eq!(wf.recorded_brain_completion(id).unwrap(), Some(report));
    }
}

#[test]
fn an_outstanding_bookmark_blocks_completion_even_after_the_plan_was_accepted() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value":40}), "local:test")
        .unwrap();
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","project_id":"shop","issue_id":"ISSUE-1"}),
            "local:test",
        )
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    let plan = pending_task(&wf, id);
    assert_eq!(plan["action_key"], "document-type:plan");
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute("INSERT INTO bookmarks(bookmark_id, workflow_id, generation, gate, subject_id, subject_revision, attempt, request, response_schema, opened_at)
                VALUES ('waiting-for-person',?1,0,'clarification','requirement','1',1,'{}','clarification','now')",[id]).unwrap();
    respond(&wf, &plan, "accept", json!({}));
    let report = status(&wf, id)["completion_check"].clone();
    assert_eq!(report["verdict"], "not_finished", "{report}");
    assert!(report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == "nothing_waiting" && c["ok"] == false));
    assert_eq!(report["next_step"]["action"], "answer_decision");
}
