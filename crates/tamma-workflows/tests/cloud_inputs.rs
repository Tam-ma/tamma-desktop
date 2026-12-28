//! A Tamma AI issue cycle's steps run on this computer: each step's output is kept here (the
//! server has only its hash), and every later step gets what its role needs from it. One test
//! per role; each fails when the role ran without a needed input the run had.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::cloud_inputs::CloudStep;
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::Workflows;

const CANARY: &str = "CANARY_CLOUD_PLAN_TEXT_4471";

#[derive(Debug, Default)]
struct Cloud(Mutex<Option<WorkflowRow>>);

impl tamma_workflows::service::CloudPlanner for Cloud {
    fn enabled(&self) -> tamma_workflows::Result<bool> {
        Ok(true)
    }
    fn validate_request(&self, _request: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
    fn start(&self, workflow: &WorkflowRow, _playbook: &str) -> tamma_workflows::Result<String> {
        *self.0.lock().unwrap() = Some(workflow.clone());
        Ok("cell-run-1".into())
    }
    fn status(&self, _run_id: &str) -> tamma_workflows::Result<String> {
        // The steps below run against the row the stage started with.
        Ok("completed".into())
    }
    fn cancel(&self, _run_id: &str) -> tamma_workflows::Result<()> {
        Ok(())
    }
}

fn cycle() -> (Harness, Workflows, WorkflowRow) {
    cycle_with_context(Value::Null)
}

fn cycle_with_context(context: Value) -> (Harness, Workflows, WorkflowRow) {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let cloud = Arc::new(Cloud::default());
    wf.set_cloud_planner(cloud.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf.workflow_start(
        json!({
            "definition_id": "tamma-ai.issue-to-pr",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "brief": "Add a greeting.",
            "title": "Add greeting",
            "context": context,
        }),
        "local:test",
    )
    .unwrap();
    let row = cloud
        .0
        .lock()
        .unwrap()
        .clone()
        .expect("the cloud stage started");
    (h, wf, row)
}

fn step<'a>(role: &'a str, stage: &'a str, seq: u32) -> CloudStep<'a> {
    CloudStep {
        role,
        review: role == "reviewer",
        stage_id: stage,
        step_seq: seq,
        run_id: "cell-run-1",
        live_turn_id: None,
        diff: None,
        checks: None,
        reads_stages: &[],
        mutating: false,
        pinned: None,
    }
}

fn kinds_of(h: &Harness, role: &str) -> Vec<Vec<String>> {
    h.events_of(tamma_workflows::inputs::EVENT)
        .iter()
        .filter(|e| e["role"] == role)
        .map(|e| {
            e["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["kind"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

fn has(kinds: &[String], want: &[&str]) {
    for w in want {
        assert!(kinds.iter().any(|k| k == w), "missing {w}: {kinds:?}");
    }
}

#[test]
fn the_planner_gets_the_request() {
    let (h, wf, row) = cycle();
    let text = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    assert!(text.contains("Add a greeting."));
    has(&kinds_of(&h, "architect")[0], &["request"]);
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "planner"
    );
}

#[test]
fn the_tester_gets_the_plan_kept_from_the_planning_step() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "planner", "plan", 1, CANARY)
        .unwrap();
    let text = wf
        .cloud_turn_inputs(&row, &step("tester", "spec", 2))
        .unwrap();
    assert!(text.contains(CANARY));
    has(&kinds_of(&h, "tester")[0], &["request", "plan"]);
    // The clarify summary is not a plan.
    let (h2, wf2, row2) = cycle();
    wf2.keep_cloud_output(&row2, "run-1", "planner", "clarify", 1, "summary")
        .unwrap();
    wf2.cloud_turn_inputs(&row2, &step("tester", "spec", 2))
        .unwrap();
    assert!(!kinds_of(&h2, "tester")[0].iter().any(|k| k == "plan"));
}

#[test]
fn the_implementer_gets_the_plan_the_test_spec_and_the_review_it_answers() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "planner", "plan", 1, "the plan")
        .unwrap();
    wf.keep_cloud_output(&row, "run-1", "tester", "spec", 2, "the spec")
        .unwrap();
    wf.keep_cloud_output(&row, "run-1", "implementer", "build", 3, "built")
        .unwrap();
    wf.keep_cloud_output(
        &row,
        "run-1",
        "reviewer",
        "review",
        4,
        r#"{"verdict":"request_changes"}"#,
    )
    .unwrap();
    let text = wf
        .cloud_turn_inputs(&row, &step("implementer", "build", 5))
        .unwrap();
    assert!(
        text.contains("the plan") && text.contains("the spec") && text.contains("request_changes")
    );
    has(
        &kinds_of(&h, "developer")[0],
        &["request", "plan", "test_spec", "review_history"],
    );
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "implementer"
    );
}

#[test]
fn an_implementer_after_its_own_change_does_not_answer_an_older_review() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "reviewer", "review", 1, "old")
        .unwrap();
    wf.keep_cloud_output(&row, "run-1", "implementer", "build", 2, "fixed")
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("implementer", "build", 3))
        .unwrap();
    assert!(!kinds_of(&h, "developer")[0]
        .iter()
        .any(|k| k == "review_history"));
}

/// A `reviewer` step that only reports is not the review: the implementer and the re-review get the
/// real one's issues, also when the report is the newest.
#[test]
fn a_reviewer_steps_report_is_never_read_as_the_review() {
    use tamma_workflows::cloud_inputs::StepRow;
    let row_of = |stage: &str, step_seq| StepRow {
        stage_id: stage.into(),
        step_seq,
        role: "reviewer".into(),
    };
    for (role, stage) in [("implementer", "build"), ("reviewer", "review")] {
        let (h, wf, row) = cycle();
        wf.keep_cloud_output(&row, "run-1", "implementer", "build", 1, "built")
            .unwrap();
        wf.keep_cloud_step(
            &row,
            "run-1",
            &row_of("review", 2),
            Some(true),
            "issue A open",
        )
        .unwrap();
        wf.keep_cloud_step(
            &row,
            "run-1",
            &row_of("size_up", 3),
            Some(false),
            "REPORT-ONLY",
        )
        .unwrap();
        let text = wf.cloud_turn_inputs(&row, &step(role, stage, 4)).unwrap();
        assert!(text.contains("issue A open"), "{role}: {text}");
        assert!(!text.contains("REPORT-ONLY"), "{role}: {text}");
        let policy = if role == "implementer" {
            "developer"
        } else {
            role
        };
        assert!(kinds_of(&h, policy)[0]
            .iter()
            .any(|k| k == "review_history"));
    }

    // Only a report: there is no review to answer.
    let (h, wf, row) = cycle();
    wf.keep_cloud_step(
        &row,
        "run-1",
        &row_of("size_up", 1),
        Some(false),
        "REPORT-ONLY",
    )
    .unwrap();
    let text = wf
        .cloud_turn_inputs(&row, &step("implementer", "build", 2))
        .unwrap();
    assert!(!text.contains("REPORT-ONLY"), "{text}");
    assert!(!kinds_of(&h, "developer")[0]
        .iter()
        .any(|k| k == "review_history"));
}

/// The mark decides, whatever the role: a `tester` step that voted is the review a later change
/// answers and a later vote goes on from, and is neither a test specification nor a change. A
/// `reviewer` step that only reports is shown it as what it is, not as its own.
#[test]
fn a_review_of_any_role_is_the_review_and_a_report_is_not_told_it_is_its_own() {
    use tamma_workflows::cloud_inputs::StepRow;
    const OWN: &str = "Your previous review of this work.";
    let kept = |by: &str| {
        let (h, wf, row) = cycle();
        for (stage, step_seq, role, review, text) in [
            ("spec", 1, "tester", Some(false), "THE-SPEC"),
            ("build", 2, "implementer", Some(false), "built"),
            ("judge", 3, by, Some(true), "issue A open"),
        ] {
            let of = StepRow {
                stage_id: stage.into(),
                step_seq,
                role: role.into(),
            };
            wf.keep_cloud_step(&row, "run-1", &of, review, text)
                .unwrap();
        }
        (h, wf, row)
    };
    for by in [
        "tester",
        "pentester",
        "developer",
        "implementer",
        "reviewer",
    ] {
        let (h, wf, row) = kept(by);
        let text = wf
            .cloud_turn_inputs(&row, &step("implementer", "fix", 4))
            .unwrap();
        assert!(
            text.contains("The review this change answers") && text.contains("issue A open"),
            "{by}: {text}"
        );
        assert_eq!(text.matches("issue A open").count(), 1, "{by}: {text}");
        assert!(text.contains("THE-SPEC"), "{by}: {text}");
        assert!(kinds_of(&h, "developer")[0]
            .iter()
            .any(|k| k == "review_history"));

        // In a flow file the change is a `developer` step's. One that only reads answers nothing.
        let mut change = step("developer", "fix", 4);
        change.mutating = true;
        let text = wf.cloud_turn_inputs(&row, &change).unwrap();
        assert!(
            text.contains("The review this change answers") && text.contains("issue A open"),
            "{by}: {text}"
        );
        let text = wf
            .cloud_turn_inputs(&row, &step("developer", "explain", 4))
            .unwrap();
        assert!(!text.contains("issue A open"), "{by}: {text}");

        for role in ["tester", "pentester", "developer"] {
            let mut again = step(role, "judge", 5);
            again.review = true;
            let text = wf.cloud_turn_inputs(&row, &again).unwrap();
            assert!(
                text.contains(OWN) && text.contains("issue A open"),
                "{by}, then {role}: {text}"
            );
        }

        let mut report = step("reviewer", "size_up", 6);
        report.review = false;
        let text = wf.cloud_turn_inputs(&row, &report).unwrap();
        assert!(!text.contains(OWN), "{by}: {text}");
        assert!(
            text.contains("The latest review of this work") && text.contains("issue A open"),
            "{by}: {text}"
        );
    }
}

/// A row an older version wrote does not say what its step was: it counts as a review.
#[test]
fn a_reviewer_row_from_an_older_version_is_a_review() {
    use tamma_workflows::cloud_inputs::KeptStep;
    let old = json!({"run_id": "run-1", "role": "reviewer", "stage_id": "review",
                     "step_seq": 1, "text": "issue A open"});
    let old: KeptStep = serde_json::from_value(old).unwrap();
    assert_eq!(old.review, None);
    assert!(old.is_review());
    assert!(serde_json::to_value(&old).unwrap().get("review").is_none());
}

#[test]
fn the_repairer_gets_the_change_and_the_check_output() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "planner", "plan", 1, "the plan")
        .unwrap();
    let mut s = step("repairer", "repair", 2);
    s.diff = Some("diff --git a/x b/x\n+fn x() {}\n");
    s.checks = Some("test x ... FAILED");
    let text = wf.cloud_turn_inputs(&row, &s).unwrap();
    assert!(text.contains("+fn x() {}") && text.contains("test x ... FAILED"));
    has(
        &kinds_of(&h, "developer")[0],
        &["request", "plan", "diff", "checks"],
    );
    assert_eq!(
        h.events_of(tamma_workflows::inputs::EVENT)[0]["brainRole"],
        "repairer"
    );
}

#[test]
fn the_reviewer_gets_the_change_the_checks_and_its_previous_review() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "planner", "plan", 1, "the plan")
        .unwrap();
    wf.keep_cloud_output(&row, "run-1", "reviewer", "review", 2, "issue A open")
        .unwrap();
    let mut s = step("reviewer", "review", 3);
    s.diff = Some("diff --git a/x b/x\n");
    s.checks = Some("ok");
    let text = wf.cloud_turn_inputs(&row, &s).unwrap();
    assert!(text.contains("issue A open") && text.contains("Tamma ran the checks itself"));
    has(
        &kinds_of(&h, "reviewer")[0],
        &["request", "plan", "diff", "checks", "review_history"],
    );
}

#[test]
fn kept_outputs_and_their_text_never_reach_events() {
    let (h, wf, row) = cycle();
    wf.keep_cloud_output(&row, "run-1", "planner", "plan", 1, CANARY)
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("tester", "spec", 2))
        .unwrap();
    let events: Vec<Value> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| e.payload.clone())
        .collect();
    for e in events {
        let s = e.to_string();
        assert!(!s.contains(CANARY) && !s.contains("Add a greeting."), "{s}");
    }
}

#[test]
fn cloud_steps_get_local_supplied_context_and_read_updates_after_cloud_start() {
    let (h, wf, row) = cycle_with_context(json!({"summary": "Local context from start."}));
    assert_eq!(row.params["brief"], "Add a greeting.");
    let initial = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    assert!(initial.contains("<tamma-supplied-context untrusted=\"true\">"));
    assert!(initial.contains("Local context from start."));
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.supplied_context', json(?2)) WHERE workflow_id = ?1",
        rusqlite::params![row.workflow_id, json!({"summary":"Updated context on this computer."}).to_string()],
    ).unwrap();
    let updated = wf
        .cloud_turn_inputs(&row, &step("planner", "plan", 2))
        .unwrap();
    assert!(updated.contains("Updated context on this computer."));
    for kinds in kinds_of(&h, "architect") {
        has(&kinds, &["request", "supplied_context"]);
    }
}

#[test]
fn cloud_input_events_record_actual_stage_id_separately_from_policy_key_and_role() {
    let (h, wf, row) = cycle();
    wf.cloud_turn_inputs(&row, &step("planner", "plan", 1))
        .unwrap();
    wf.cloud_turn_inputs(&row, &step("reviewer", "review", 2))
        .unwrap();

    let events = h.events_of(tamma_workflows::inputs::EVENT);
    let plan = events
        .iter()
        .find(|e| e["stage_id"] == "plan")
        .unwrap_or_else(|| panic!("expected stage_id == \"plan\": {events:#?}"));
    assert_eq!(plan["stage_key"], "planner", "{plan}");
    assert_eq!(plan["role"], "architect", "{plan}");
    assert_eq!(plan["brainRole"], "planner", "{plan}");

    let review = events
        .iter()
        .find(|e| e["stage_id"] == "review")
        .unwrap_or_else(|| panic!("expected stage_id == \"review\": {events:#?}"));
    assert_eq!(review["stage_key"], "reviewer", "{review}");
    assert_eq!(review["role"], "reviewer", "{review}");
    assert_eq!(review["brainRole"], "reviewer", "{review}");
}

#[test]
fn reads_stages_forwards_researcher_output_to_devops_and_enforces_missing_and_truncated_rules() {
    let (h, wf, row) = cycle();
    let finding = "RESEARCHER_TARGET_PROFILE_CANARY_7742";
    wf.keep_cloud_output(&row, "cell-run-1", "researcher", "understand", 1, finding)
        .unwrap();

    // Without `reads_stages`, the legacy desktop-issue-cycle role table drops researcher output
    // for a devops step (reproducing the gap).
    let legacy = wf
        .cloud_turn_inputs(&row, &step("devops", "apply", 2))
        .unwrap();
    assert!(
        !legacy.contains(finding),
        "legacy role-based lookup must not forward researcher output to devops"
    );

    // With explicit `reads_stages: ["understand"]`, the devops step receives the exact output
    // in a fenced block and records `stage_result` on `WORKFLOW.INPUTS.RECORDED`.
    let reads = vec!["understand".to_owned()];
    let explicit = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &reads,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 2)
            },
        )
        .unwrap();
    assert!(explicit.contains(finding), "{explicit}");
    assert!(explicit.contains("<tamma-stage-output untrusted=\"true\">"));

    // Loop-back: a newer attempt of `understand` replaces the older one for downstream readers.
    let finding_v2 = "RESEARCHER_TARGET_PROFILE_ATTEMPT_2";
    wf.keep_cloud_output(
        &row,
        "cell-run-1",
        "researcher",
        "understand",
        3,
        finding_v2,
    )
    .unwrap();
    let looped = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &reads,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 4)
            },
        )
        .unwrap();
    assert!(looped.contains(finding_v2), "{looped}");
    assert!(!looped.contains(finding), "{looped}");

    // Missing stage: read-only step continues with an explicit note and records `missing_stages`.
    let missing_reads = vec!["never_ran".to_owned()];
    let ro_missing = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &missing_reads,
                mutating: false,
                pinned: None,
                ..step("devops", "check", 5)
            },
        )
        .unwrap();
    assert!(
        ro_missing.contains("never_ran") && ro_missing.contains("NOT AVAILABLE"),
        "{ro_missing}"
    );

    // Missing stage on a mutating step: stops closed with `STAGE_OUTPUT_MISSING` AND still
    // records `missing_stages` on `WORKFLOW.INPUTS.RECORDED`.
    let mut_missing = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &missing_reads,
                mutating: true,
                pinned: None,
                ..step("devops", "apply_missing", 6)
            },
        )
        .unwrap_err();
    assert_eq!(
        mut_missing.stable_code(),
        Some(tamma_workflows::inputs::STAGE_OUTPUT_MISSING)
    );

    // Truncated output (> 64 KiB): read-only continues with warning, mutating stops closed.
    let huge = "X".repeat(tamma_workflows::cloud_inputs::MAX_TEXT + 512);
    wf.keep_cloud_output(&row, "cell-run-1", "researcher", "big_scan", 7, &huge)
        .unwrap();
    let trunc_reads = vec!["big_scan".to_owned()];
    let ro_trunc = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &trunc_reads,
                mutating: false,
                pinned: None,
                ..step("devops", "review_big", 8)
            },
        )
        .unwrap();
    assert!(
        ro_trunc.contains("TRUNCATED") && ro_trunc.contains("big_scan"),
        "{ro_trunc}"
    );
    let mut_trunc = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                reads_stages: &trunc_reads,
                mutating: true,
                pinned: None,
                ..step("devops", "apply_big", 9)
            },
        )
        .unwrap_err();
    assert_eq!(
        mut_trunc.stable_code(),
        Some(tamma_workflows::inputs::STAGE_OUTPUT_TRUNCATED)
    );

    // Invalid `reads_stages` (self-ref, duplicate, > 8, invalid id chars) fails closed with
    // `INVALID_READS_STAGES` and records a blocked event.
    for bad in [
        vec!["apply".to_owned()],
        vec!["understand".to_owned(), "understand".to_owned()],
        (0..9).map(|i| format!("s{i}")).collect::<Vec<_>>(),
        vec!["bad stage/id".to_owned()],
        vec!["".to_owned()],
    ] {
        let err = wf
            .cloud_turn_inputs(
                &row,
                &CloudStep {
                    reads_stages: &bad,
                    mutating: false,
                    pinned: None,
                    ..step("devops", "apply", 10)
                },
            )
            .unwrap_err();
        assert_eq!(
            err.stable_code(),
            Some(tamma_workflows::inputs::INVALID_READS_STAGES),
            "{bad:?}"
        );
    }

    // Verify `WORKFLOW.INPUTS.RECORDED` captured `missing_stages`, `truncated_stages`,
    // `status: "blocked"` on stopped steps, and `invalid_reads_stages: true` without leaking text.
    let events = h.events_of(tamma_workflows::inputs::EVENT);
    assert!(events.iter().any(|e| e["stage_id"] == "apply_missing"
        && e["status"] == "blocked"
        && e["missing_stages"] == json!(["never_ran"])));
    assert!(events.iter().any(|e| e["stage_id"] == "apply_big"
        && e["status"] == "blocked"
        && e["truncated_stages"] == json!(["big_scan"])));
    assert!(events.iter().any(|e| e["stage_id"] == "apply"
        && e["status"] == "blocked"
        && e["invalid_reads_stages"] == json!(true)));
    for e in &events {
        let s = e.to_string();
        assert!(!s.contains(finding) && !s.contains(finding_v2), "{s}");
    }
}

#[test]
fn reads_stages_isolates_runs_evicts_superseded_first_and_handles_boundaries_and_order() {
    let (h, wf, row) = cycle();

    // B1: Output from run-1 must NOT satisfy `reads_stages` for continuation run-2 or child-1.
    wf.keep_cloud_output(&row, "run-1", "researcher", "understand", 1, "RUN1_SECRET")
        .unwrap();
    wf.keep_cloud_output(&row, "", "researcher", "legacy_stage", 1, "LEGACY_ROW")
        .unwrap();
    let reads_u = vec!["understand".to_owned()];
    let err_cont = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-2",
                reads_stages: &reads_u,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 2)
            },
        )
        .unwrap_err();
    assert_eq!(
        err_cont.stable_code(),
        Some(tamma_workflows::inputs::STAGE_OUTPUT_MISSING)
    );
    // Rows without a `run_id` count as missing for explicit `reads_stages`.
    let reads_legacy = vec!["legacy_stage".to_owned()];
    let err_legacy = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &reads_legacy,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 2)
            },
        )
        .unwrap_err();
    assert_eq!(
        err_legacy.stable_code(),
        Some(tamma_workflows::inputs::STAGE_OUTPUT_MISSING)
    );
    // Child run saving the same stage id must not overwrite or shadow parent's run-1 entry.
    wf.keep_cloud_output(
        &row,
        "child-1",
        "researcher",
        "understand",
        1,
        "CHILD1_DATA",
    )
    .unwrap();
    let parent_text = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &reads_u,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 2)
            },
        )
        .unwrap();
    assert!(parent_text.contains("RUN1_SECRET") && !parent_text.contains("CHILD1_DATA"));
    let child_text = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "child-1",
                reads_stages: &reads_u,
                mutating: true,
                pinned: None,
                ..step("devops", "apply", 2)
            },
        )
        .unwrap();
    assert!(child_text.contains("CHILD1_DATA") && !child_text.contains("RUN1_SECRET"));

    // Exact 64 KiB boundary is NOT truncated; multi-byte UTF-8 over 64 KiB is truncated safely
    // and never double-sliced at the start (N6).
    let exact = "A".repeat(tamma_workflows::cloud_inputs::MAX_TEXT);
    wf.keep_cloud_output(&row, "run-1", "researcher", "exact_64k", 3, &exact)
        .unwrap();
    let reads_exact = vec!["exact_64k".to_owned()];
    let exact_out = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &reads_exact,
                mutating: true,
                pinned: None,
                ..step("devops", "apply_exact", 4)
            },
        )
        .unwrap();
    assert!(!exact_out.contains("TRUNCATED"));

    let mut multibyte = String::from("START_MARKER:");
    while multibyte.len() <= tamma_workflows::cloud_inputs::MAX_TEXT + 16 {
        multibyte.push('€'); // 3-byte UTF-8 char straddling MAX_TEXT boundary
    }
    wf.keep_cloud_output(&row, "run-1", "researcher", "utf8_big", 5, &multibyte)
        .unwrap();
    let kept = wf.cloud_outputs(&row.workflow_id).unwrap();
    let kept_utf8 = kept
        .iter()
        .find(|s| s.stage_id == "utf8_big")
        .expect("utf8_big kept");
    assert!(kept_utf8.truncated);
    assert!(
        kept_utf8.text.len() <= tamma_workflows::cloud_inputs::MAX_TEXT,
        "cut() must stay within MAX_TEXT bytes including marker so fenced() does not trim leading bytes"
    );
    let reads_utf8 = vec!["utf8_big".to_owned()];
    let ro_utf8 = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &reads_utf8,
                mutating: false,
                pinned: None,
                ..step("devops", "read_utf8", 6)
            },
        )
        .unwrap();
    assert!(
        ro_utf8.contains("START_MARKER:") && ro_utf8.contains("TRUNCATED"),
        "leading bytes must survive fencing without double-cut"
    );

    // Multiple stages appear in declared order; dotted stage ids stay readable in missing_stages.
    wf.keep_cloud_output(&row, "run-1", "researcher", "stage.alpha", 7, "ALPHA_FIRST")
        .unwrap();
    wf.keep_cloud_output(&row, "run-1", "researcher", "stage.beta", 8, "BETA_SECOND")
        .unwrap();
    let ordered = vec![
        "stage.beta".to_owned(),
        "stage.alpha".to_owned(),
        "stage.missing".to_owned(),
    ];
    let ordered_out = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &ordered,
                mutating: false,
                pinned: None,
                ..step("devops", "read_order", 9)
            },
        )
        .unwrap();
    let pos_beta = ordered_out.find("BETA_SECOND").expect("beta present");
    let pos_alpha = ordered_out.find("ALPHA_FIRST").expect("alpha present");
    assert!(pos_beta < pos_alpha, "declared order must be preserved");
    let events = h.events_of(tamma_workflows::inputs::EVENT);
    assert!(events
        .iter()
        .any(|e| e["missing_stages"] == json!(["stage.missing"])));

    // N3: Empty output counts as missing for explicit `reads_stages`.
    wf.keep_cloud_output(&row, "run-1", "researcher", "empty_stage", 10, "   \n")
        .unwrap();
    let reads_empty = vec!["empty_stage".to_owned()];
    let err_empty = wf
        .cloud_turn_inputs(
            &row,
            &CloudStep {
                run_id: "run-1",
                reads_stages: &reads_empty,
                mutating: true,
                pinned: None,
                ..step("devops", "apply_empty", 11)
            },
        )
        .unwrap_err();
    assert_eq!(
        err_empty.stable_code(),
        Some(tamma_workflows::inputs::STAGE_OUTPUT_MISSING)
    );

    // N1: Eviction drops superseded attempts first so an early unique stage survives 32 retries
    // of a loop stage, and once > 32 unique stages evict an early stage, read-only notes say
    // "evicted" instead of "has not completed".
    let (_, wf2, row2) = cycle();
    wf2.keep_cloud_output(&row2, "run-ev", "researcher", "early_plan", 1, "EARLY_KEEP")
        .unwrap();
    for seq in 2..=40 {
        wf2.keep_cloud_output(
            &row2,
            "run-ev",
            "implementer",
            "retry_loop",
            seq,
            &format!("attempt-{seq}"),
        )
        .unwrap();
    }
    let reads_early = vec!["early_plan".to_owned()];
    let survived = wf2
        .cloud_turn_inputs(
            &row2,
            &CloudStep {
                run_id: "run-ev",
                reads_stages: &reads_early,
                mutating: true,
                pinned: None,
                ..step("devops", "apply_after_retries", 41)
            },
        )
        .unwrap();
    assert!(
        survived.contains("EARLY_KEEP"),
        "superseded attempts must be evicted before unique early stages"
    );

    // Now push > MAX_STEPS unique stages so `early_plan` truly gets evicted.
    for i in 0..tamma_workflows::cloud_inputs::MAX_STEPS {
        wf2.keep_cloud_output(
            &row2,
            "run-ev",
            "researcher",
            &format!("uniq_{i}"),
            50 + i as u32,
            &format!("uniq-body-{i}"),
        )
        .unwrap();
    }
    let ro_evicted = wf2
        .cloud_turn_inputs(
            &row2,
            &CloudStep {
                run_id: "run-ev",
                reads_stages: &reads_early,
                mutating: false,
                pinned: None,
                ..step("devops", "check_evicted", 99)
            },
        )
        .unwrap();
    assert!(
        ro_evicted.contains("evicted"),
        "evicted stage must be distinguished from never-ran: {ro_evicted}"
    );
}
