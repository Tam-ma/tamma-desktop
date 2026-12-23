//! The status answer's steps as primitives a shared flow calls (`status.*`). The flow here is
//! made up: the app ships no definition, and status questions still run the built-in
//! `status-answer`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::shared_flows::{load, load_for_engine, primitive, Loaded};
use tamma_workflows::status_answer::{GatherParams, DEFINITION_ID, SHARED_FLOW_ID};
use tamma_workflows::Workflows;

const SAMPLE_ID: &str = "sample.status.ask";
const SAMPLE: &str = include_str!("fixtures/sample-status-flow.json");
const PRIMITIVES: [&str; 5] = [
    "status.classify",
    "status.gather",
    "status.reconcile",
    "status.answer",
    "status.fix_stale",
];

/// The sample definition with `edit` applied, as text.
fn edited(edit: impl FnOnce(&mut Value)) -> String {
    let mut flow: Value = serde_json::from_str(SAMPLE).unwrap();
    edit(&mut flow);
    flow.to_string()
}

/// Why loading `text` was refused.
fn refused(text: &str) -> String {
    let loaded = load(&[(SAMPLE_ID, text)]);
    assert!(loaded.flows.is_empty(), "{:?}", loaded.flows);
    loaded.broken[0].reason.clone()
}

fn sample() -> Loaded {
    let loaded = load(&[(SAMPLE_ID, SAMPLE)]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    loaded
}

/// The workflows of `h` where project `p` is one the person has, in a folder of its own.
fn open(h: &Harness) -> Workflows {
    let wf = h.open();
    let folder = h.config().dir.join("p");
    std::fs::create_dir_all(&folder).unwrap();
    wf.set_registered_project_folder(std::sync::Arc::new(move |project| {
        Ok((project == "p").then(|| folder.clone()))
    }));
    wf
}

/// Asks the sample flow `question` and waits for its answer.
fn ask(wf: &Workflows, question: &str) -> Value {
    wf.shared_flow_run(
        json!({"flow_id": SAMPLE_ID, "project_id": "p", "trigger": "person-request",
               "issue_id": format!("chat-{}", question.len()),
               "input": {"question": question, "trigger": "project-added", "flow_version": "9.9.9"},
               "wait": true}),
        "local:test",
    )
    .unwrap()
}

#[test]
fn each_status_step_is_a_read_that_gives_no_outcome() {
    for id in PRIMITIVES {
        let p = primitive(id).unwrap();
        assert_eq!(p.action_key, "fs.read", "{id}");
        assert!(!p.mutating, "{id}");
        assert!(p.outcomes.is_empty(), "{id}");
    }
}

#[test]
fn a_status_step_before_the_one_it_reads_is_refused() {
    for (a, b, why) in [
        (
            0,
            1,
            "step read (status.gather) reads a status.classify step",
        ),
        (
            1,
            2,
            "step weigh (status.reconcile) reads a status.gather step",
        ),
        (
            2,
            3,
            "step reply (status.answer) reads a status.reconcile step",
        ),
        (
            3,
            4,
            "step tidy (status.fix_stale) reads a status.answer step",
        ),
    ] {
        let text = edited(|f| f["stages"].as_array_mut().unwrap().swap(a, b));
        let reason = refused(&text);
        assert!(reason.contains(why), "{reason}");
    }
}

#[test]
fn a_status_step_without_the_one_it_reads_is_refused() {
    for (missing, why) in [
        (0, "reads a status.classify step"),
        (1, "reads a status.gather step"),
        (2, "reads a status.reconcile step"),
        (3, "reads a status.answer step"),
    ] {
        let text = edited(|f| {
            f.as_object_mut().unwrap().remove("deliverable");
            f["stages"].as_array_mut().unwrap().remove(missing);
        });
        let reason = refused(&text);
        assert!(reason.contains(why), "{reason}");
    }
}

#[test]
fn every_limit_is_the_flows_to_give() {
    for (step, limits) in [
        (
            1,
            &[
                "task_rows",
                "run_rows",
                "event_rows",
                "note_rows",
                "link_rows",
            ][..],
        ),
        (
            3,
            &[
                "max_gather_loops",
                "max_claims_per_section",
                "max_claim_chars",
            ][..],
        ),
    ] {
        for limit in limits {
            let text = edited(|f| {
                f["stages"][step]["params"]
                    .as_object_mut()
                    .unwrap()
                    .remove(*limit);
            });
            let reason = refused(&text);
            assert!(reason.contains(limit), "{limit}: {reason}");
        }
    }
    // The steps with no parameters take none (and never echo a made-up key).
    for step in [0, 2, 4] {
        let reason = refused(&edited(|f| {
            f["stages"][step]["params"]["loud"] = json!(true);
        }));
        assert!(
            reason.ends_with(&format!("at /stages/{step}/params")) && !reason.contains("loud"),
            "{reason}"
        );
    }
}

/// #967 review, item 4, and the shepherd's floor ruling: a limit past its ceiling or under the
/// code's safety floor is refused when the flow loads, by name, never clamped. The floors are
/// safety only (at least 1 row a source, 1 claim, 1 character): answer quality is the flow's.
#[test]
fn a_limit_past_its_ceiling_or_under_its_floor_is_refused_by_name() {
    use tamma_workflows::status_answer::AnswerParams;
    let rows = GatherParams::CEILINGS;
    let answer = AnswerParams::CEILINGS;
    for (step, limit, bad, over_floor) in [
        (1, "task_rows", json!(0), None),
        (
            1,
            "task_rows",
            json!(rows.task_rows + 1),
            Some(rows.task_rows as u64),
        ),
        (1, "run_rows", json!(0), None),
        (
            1,
            "event_rows",
            json!(1_000_000),
            Some(rows.event_rows as u64),
        ),
        (1, "note_rows", json!(0), None),
        (
            1,
            "link_rows",
            json!(rows.link_rows + 1),
            Some(rows.link_rows as u64),
        ),
        (3, "max_claim_chars", json!(0), None),
        (
            3,
            "max_claim_chars",
            json!(answer.max_claim_chars + 1),
            Some(answer.max_claim_chars as u64),
        ),
        (3, "max_claims_per_section", json!(0), None),
        (
            3,
            "max_claims_per_section",
            json!(answer.max_claims_per_section + 1),
            Some(answer.max_claims_per_section as u64),
        ),
        (
            3,
            "max_gather_loops",
            json!(answer.max_gather_loops + 1),
            Some(u64::from(answer.max_gather_loops)),
        ),
    ] {
        let reason = refused(&edited(|f| {
            f["stages"][step]["params"][limit] = bad.clone()
        }));
        assert!(reason.contains(limit), "{limit}: {reason}");
        if let Some(ceiling) = over_floor {
            assert!(
                reason.contains(&format!("needs <={ceiling}")),
                "{limit} {bad}: {reason}"
            );
        }
    }
    // The floors and the ceilings themselves load.
    let at_bounds = edited(|f| {
        f["stages"][1]["params"] = json!({"task_rows": 1, "run_rows": rows.run_rows,
            "event_rows": 1, "note_rows": rows.note_rows, "link_rows": 1});
        f["stages"][3]["params"] = json!({"max_gather_loops": 0, "max_claims_per_section": 1,
            "max_claim_chars": 1});
    });
    assert!(load(&[(SAMPLE_ID, &at_bounds)]).broken.is_empty());
}

#[test]
fn an_older_engine_refuses_the_flow_by_name() {
    let loaded = load_for_engine(&[(SAMPLE_ID, SAMPLE)], 1);
    assert!(loaded.flows.is_empty());
    assert_eq!(
        loaded.broken[0].reason,
        "sample.status.ask 3.1.4 needs engine >=2; this engine is 1"
    );
}

#[test]
fn a_deliverable_is_any_step_the_definition_names() {
    let text = edited(|f| f["deliverable"] = json!("summary"));
    assert_eq!(
        refused(&text),
        "the deliverable is not a step, at /deliverable"
    );
    assert!(refused(&edited(|f| f["deliverable"] = json!(null))).ends_with("at /deliverable"));
    // No flow's id asks for one, `status.report` included: the definition decides.
    let text = edited(|f| {
        f["id"] = json!(SHARED_FLOW_ID);
        f.as_object_mut().unwrap().remove("deliverable");
    });
    let loaded = load(&[(SHARED_FLOW_ID, &text)]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    assert_eq!(loaded.flows[0].deliverable, None);
}

#[test]
fn a_trigger_that_runs_each_start_never_also_skips() {
    let text = edited(|f| {
        f["triggers"]["person-request"] = json!({
            "each_start_runs": true, "skip_if_completed_within_secs": 60, "outcomes": ["found"],
        });
    });
    assert!(
        refused(&text).ends_with("at /triggers"),
        "{}",
        refused(&text)
    );
}

#[test]
fn each_question_is_its_own_run_and_gives_back_its_own_answer() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(sample());
    let first = ask(&wf, "Is the login fix done?");
    let second = ask(&wf, "Is the billing page done?");
    assert_ne!(first["workflow_id"], second["workflow_id"]);
    for (out, subject) in [(&first, "login"), (&second, "billing")] {
        assert_eq!(out["skipped"], false, "{out}");
        assert_eq!(out["status"], "completed", "{out}");
        let id = out["workflow_id"].as_str().unwrap();
        let outputs = &common::status(&wf, id)["outputs"];
        // Each step found the one before it by what it does, not by its name.
        assert!(outputs["ask"].to_string().contains(subject), "{outputs}");
        assert!(outputs["read"]["sources_checked"].is_array(), "{outputs}");
        // The deliverable is the step the definition names; the reply gives no other step's.
        assert_eq!(out["deliverable"], outputs["reply"], "{out}");
        assert_eq!(out["deliverable"]["computed_check"]["ok"], true, "{out}");
        assert!(out.get("outputs").is_none(), "{out}");
        assert!(outputs["tidy"].is_object(), "{outputs}");
        let started = h
            .events_of("WORKFLOW.RUN.STARTED")
            .into_iter()
            .find(|e| e["workflow_id"] == id)
            .unwrap();
        // The trigger checked, never the one named in the input.
        assert_eq!(started["origin"], "direct", "{started}");
        let answered = h
            .events_of("STATUS.ANSWER.COMPLETED")
            .into_iter()
            .find(|e| e["workflowId"] == id)
            .unwrap();
        assert_eq!(answered["flowId"], SAMPLE_ID, "{answered}");
        assert_eq!(answered["flowVersion"], "3.1.4", "{answered}");
    }
}

/// A question asked while another one's run is going never gets that run's answer, also when
/// the flow was taken away meanwhile.
#[test]
fn a_question_is_never_answered_with_another_questions_run() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(sample());
    let start = || {
        wf.shared_flow_run(
            json!({"flow_id": SAMPLE_ID, "project_id": "p", "trigger": "person-request",
                   "input": {"question": "Is the login fix done?", "own_run": false},
                   "wait": false}),
            "local:test",
        )
        .unwrap()
    };
    let first = start();
    assert_eq!(first["status"], "running", "{first}");
    let second = start();
    assert_ne!(second["workflow_id"], first["workflow_id"]);
    wf.set_shared_flows(load(&[]));
    let gone = start();
    assert_eq!(gone["skipped"], true, "{gone}");
    assert_eq!(gone["reason"], "flow_unavailable", "{gone}");
}

/// #967 review, item 6: a project the person does not have starts no flow, whether or not the
/// flow reads its folder; a flow that does not read the folder is not given it.
#[test]
fn a_project_the_person_does_not_have_starts_no_flow() {
    for needs_folder in [false, true] {
        let h = Harness::new();
        let wf = open(&h);
        let text = edited(|f| f["needs_project_folder"] = json!(needs_folder));
        wf.set_shared_flows(load(&[(SAMPLE_ID, &text)]));
        let out = wf
            .shared_flow_run(
                json!({"flow_id": SAMPLE_ID, "project_id": "gone", "trigger": "person-request",
                       "input": {"question": "Is it done?"}, "wait": true}),
                "local:test",
            )
            .unwrap();
        assert_eq!(out["skipped"], true, "{needs_folder}: {out}");
        assert_eq!(out["reason"], "no_project", "{needs_folder}: {out}");
        assert!(h.events_of("WORKFLOW.RUN.STARTED").is_empty());
        // The person's project runs; its folder goes to the run only when the flow reads it.
        let out = ask(&wf, "Is it done?");
        assert_eq!(out["status"], "completed", "{needs_folder}: {out}");
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let folder: Option<String> = db
            .query_row(
                "SELECT json_extract(params, '$.repo_path') FROM workflows WHERE workflow_id = ?1",
                [out["workflow_id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(folder.is_some(), needs_folder, "{needs_folder}: {folder:?}");
    }
}

/// #967 review, item 5: a status primitive runs once a flow (as every primitive does); a second
/// one is refused by name.
#[test]
fn a_status_primitive_named_twice_is_refused() {
    let text = edited(|f| {
        let again = f["stages"][1].clone();
        let stages = f["stages"].as_array_mut().unwrap();
        stages.insert(2, again);
        stages[2]["stage_id"] = json!("read_again");
    });
    assert_eq!(
        refused(&text),
        "step read_again: status.gather is already a step of this flow"
    );
}

/// #967 review, item 5: a flow that answers a question (`status.classify`) runs each start on
/// its own, on every trigger: one person's question is never answered with another's run.
#[test]
fn a_question_flow_whose_trigger_does_not_run_each_start_is_refused() {
    let text = edited(|f| f["triggers"]["person-request"] = json!({}));
    assert_eq!(
        refused(&text),
        "trigger person-request must run on each start: the flow answers a question (status.classify)"
    );
}

/// `workflow.shared.run` gives back the deliverable and each step's counts, never the steps'
/// raw outputs: a secret-looking string in a thread note the run read stays in the run.
#[test]
fn a_secret_in_a_thread_note_never_reaches_the_reply() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(sample());
    let token = format!("ghp_{}", "x1".repeat(18));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO orc_messages(message_id,channel,direction,project_id,kind,body,state,created_at)
         VALUES('note-1','thread','inbound','p','note',?1,'recorded','2026-12-01T00:00:00Z')",
        [json!({"text": format!("The login fix is done; it used {token}"), "status": "completed"})
            .to_string()],
    )
    .unwrap();
    // "thread" makes the question read thread notes.
    let out = ask(&wf, "Is the login fix done in the thread?");
    assert_eq!(out["status"], "completed", "{out}");
    let id = out["workflow_id"].as_str().unwrap();
    // The run read the note, token and all: its stored outputs hold it, so the reply's
    // leaving it out is the reply's doing.
    let outputs = &common::status(&wf, id)["outputs"];
    assert!(outputs["read"].to_string().contains("note-1"), "{outputs}");
    assert!(outputs.to_string().contains(&token), "{outputs}");
    assert!(!out.to_string().contains(&token), "{out}");
    // Its steps are given by their counts.
    assert_eq!(out["steps"]["read"]["loop"], 1, "{out}");
    assert!(out["steps"]["reply"]["gather_loops"].is_u64(), "{out}");
}

/// #967 review, should-fix 3: a run checks each step's bounds again before the step runs, so
/// a stored step whose limits were changed after load fails its run and reads nothing.
#[test]
fn a_stored_step_past_its_ceiling_fails_its_run_and_reads_nothing() {
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(sample());
    let started = wf
        .shared_flow_run(
            json!({"flow_id": SAMPLE_ID, "project_id": "p", "trigger": "person-request",
                   "issue_id": "chat-bounds",
                   "input": {"question": "Is the login fix done?", "trigger": "project-added",
                             "flow_version": "9.9.9"},
                   "wait": false}),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let changed = db
        .execute(
            "UPDATE workflows SET graph = json_set(graph, '$[1].params.task_rows', 1000000)
             WHERE workflow_id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let said = match wf.drive(id) {
        Ok(_) => common::status(&wf, id).to_string(),
        Err(e) => e.to_string(),
    };
    let why = format!(
        "status.gather's task_rows is 1000000; it must be between 1 and {}",
        GatherParams::CEILINGS.task_rows
    );
    assert!(said.contains(&why), "{said}");
    let run = common::status(&wf, id);
    assert_ne!(run["status"], "completed", "{run}");
    assert!(run["outputs"].get("read").is_none(), "{run}");
}

#[test]
fn status_questions_still_run_the_built_in_flow_whatever_is_provided() {
    let h = Harness::new();
    let wf = h.open();
    let overview = || {
        let out = wf
            .workflow_status_answer(json!({"project_id": "p"}), "local:test")
            .unwrap();
        assert_eq!(out["computed_check_ok"], true, "{out}");
        common::status(&wf, out["workflow_id"].as_str().unwrap())
    };
    // With no definition provided, and with one.
    assert_eq!(overview()["definition_id"], DEFINITION_ID);
    let text = edited(|f| f["id"] = json!(SHARED_FLOW_ID));
    let provided = load(&[(SHARED_FLOW_ID, &text)]);
    assert!(provided.broken.is_empty(), "{:?}", provided.broken);
    wf.set_shared_flows(provided);
    let run = overview();
    assert_eq!(run["definition_id"], DEFINITION_ID, "{run}");
    assert_eq!(run["status"], "completed", "{run}");
}

/// A shared flow marks its runs as status checks with `status_check` (engine >=4): it loads,
/// each run's start says so, and an engine 3 definition may not use the key.
#[test]
fn a_shared_flow_with_status_check_loads_at_engine_4_and_its_runs_carry_the_mark() {
    let marked = edited(|f| {
        f["requires"]["engine"] = json!(">=4");
        f["status_check"] = json!(true);
    });
    let loaded = load(&[(SAMPLE_ID, &marked)]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    assert!(loaded.flow(SAMPLE_ID).unwrap().definition().status_check);
    // The key is engine 4's: a definition that says >=3 and uses it is refused.
    let too_low = edited(|f| {
        f["requires"]["engine"] = json!(">=3");
        f["status_check"] = json!(true);
    });
    assert!(refused(&too_low).contains(">=4"), "{}", refused(&too_low));

    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(loaded);
    ask(&wf, "What is waiting?");
    let unmarked = load(&[(SAMPLE_ID, SAMPLE)]);
    wf.set_shared_flows(unmarked);
    ask(&wf, "What is done now?");
    let starts: Vec<Value> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| {
            e.event_type == "WORKFLOW.RUN.STARTED" && e.payload["definition_id"] == SAMPLE_ID
        })
        .map(|e| e.payload.clone())
        .collect();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert_eq!(starts[0]["status_check"], true, "{}", starts[0]);
    assert_eq!(starts[1]["status_check"], false, "{}", starts[1]);
}

/// Every run event says whether the run is a status check, from the run's own params, so a
/// replay that starts after `WORKFLOW.RUN.STARTED` still knows.
#[test]
fn every_run_event_of_a_status_check_carries_the_mark() {
    let marked = edited(|f| {
        f["requires"]["engine"] = json!(">=4");
        f["status_check"] = json!(true);
    });
    let h = Harness::new();
    let wf = open(&h);
    wf.set_shared_flows(load(&[(SAMPLE_ID, &marked)]));
    ask(&wf, "What is waiting?");
    wf.set_shared_flows(sample());
    ask(&wf, "What is done now?");
    let later = [
        "WORKFLOW.STAGE.STARTED",
        "WORKFLOW.STAGE.COMPLETED",
        "WORKFLOW.RUN.COMPLETED",
    ];
    let events = h.events.lock().unwrap().clone();
    let runs: Vec<String> = events
        .iter()
        .filter(|e| {
            e.event_type == "WORKFLOW.RUN.STARTED" && e.payload["definition_id"] == SAMPLE_ID
        })
        .map(|e| e.payload["workflow_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    for (run, mark) in runs.iter().zip([true, false]) {
        let seen: Vec<&str> = events
            .iter()
            .filter(|e| {
                later.contains(&e.event_type.as_str()) && e.payload["workflow_id"] == run.as_str()
            })
            .map(|e| {
                assert_eq!(
                    e.payload["status_check"], mark,
                    "{} {}",
                    e.event_type, e.payload
                );
                e.event_type.as_str()
            })
            .collect();
        for ty in later {
            assert!(seen.contains(&ty), "{run}: no {ty} in {seen:?}");
        }
    }
}
