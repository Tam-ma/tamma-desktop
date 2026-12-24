#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;

use tamma_workflows::documents::DocumentTypeKey;
use tamma_workflows::flow_store::{PromptRefusal, RefusedPrompt, Skipped, StoredPrompt};
use tamma_workflows::shared_flows::{Broken, FlowVersion, SharedFlow};

use super::*;

fn stored(key: &str, text: &str) -> StoredPrompt {
    let (role, action) = key.split_once('/').unwrap();
    StoredPrompt {
        key: key.into(),
        role: role.into(),
        action: action.into(),
        sha256: sha256_hex(text.as_bytes()),
        version: Some(1),
        variables: Vec::new(),
        raw: text.into(),
    }
}

/// A flow that loaded: what a store needs to have one flow for this version.
fn a_flow() -> SharedFlow {
    serde_json::from_value(json!({
        "id": "sample.smoke", "version": "1.0.0", "requires": {"engine": ">=1"},
        "title": "Sample", "description": "A made-up flow for a test.",
        "triggers": {"person-request": {}},
        "stages": [{"kind": "action", "stage_id": "find", "action": "repos.find",
                    "params": {"roots": ["."]}}],
    }))
    .unwrap()
}

/// A settled store of `prompts`, every one listed and loaded, and one flow.
fn store_of(prompts: &[(&str, &str)]) -> Chosen {
    let mut chosen = Chosen::default();
    chosen.prompts.seq = Some(7);
    chosen.prompts.listed = prompts.len();
    for (key, text) in prompts {
        chosen
            .prompts
            .prompts
            .insert((*key).into(), stored(key, text));
    }
    chosen.loaded.flows.push(a_flow());
    chosen
}

/// Every stage's own prompt, bug and feature, and each of their roles' `_system` prompt.
fn every_stage() -> Vec<(String, String)> {
    let mut keys: Vec<(String, String)> = STAGE_PROMPTS
        .iter()
        .flat_map(|s| {
            [
                (
                    format!("{}/_system", s.role),
                    format!("You are a {}.\n", s.role),
                ),
                (
                    format!("{}/{}", s.role, s.action),
                    format!("Do {}.\n", s.action),
                ),
            ]
        })
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// A settled store with every stage's prompts, and `extra`.
fn full_store(extra: &[(&str, &str)]) -> Chosen {
    let all = every_stage();
    let mut prompts: Vec<(&str, &str)> =
        all.iter().map(|(k, t)| (k.as_str(), t.as_str())).collect();
    prompts.extend_from_slice(extra);
    store_of(&prompts)
}

fn codes(failures: &[Failure]) -> Vec<&'static str> {
    failures.iter().map(|f| f.code).collect()
}

fn version(v: &str) -> FlowVersion {
    FlowVersion::try_from(v.to_owned()).unwrap()
}

/// A turn of `stage_id` given `role_prompt`.
fn turn(stage_id: &str, role_prompt: Option<&str>) -> AgentRequest {
    serde_json::from_value(json!({
        "stage_id": stage_id, "op_id": "op-1", "workflow_id": "wf-1", "project_id": "p-1",
        "issue_id": "SMOKE-1", "role": "architect", "action": "plan",
        "document_type": DocumentTypeKey::ALL[0], "brief": "", "inputs": [],
        "attempt": 1, "round": 1, "role_prompt": role_prompt,
    }))
    .unwrap()
}

#[test]
fn a_store_with_every_stages_prompt_and_a_flow_passes() {
    let chosen = full_store(&[("tester/_extra", "Extra.\n")]);
    assert_eq!(judge_store(&chosen), []);
    let c = counts(&chosen);
    let listed = every_stage().len() + 1;
    assert_eq!(
        (c.seq, c.prompts_listed, c.prompts_taken, c.prompts_refused),
        (Some(7), listed, listed, 0)
    );
}

/// A flow the store switched off is kept for runs already going, but no new run starts it: the
/// counts name it as off, not among the flows new runs start. One flow off while another
/// starts is the store's choice, not a defect of the release.
#[test]
fn a_flow_switched_off_is_counted_as_off_not_as_one_new_runs_start() {
    let mut chosen = full_store(&[]);
    let mut other = a_flow();
    other.id = "sample.other".into();
    chosen.loaded.flows.push(other);
    chosen.loaded.turned_off.insert("sample.smoke".into());
    assert_eq!(judge_store(&chosen), []);
    let c = counts(&chosen);
    assert_eq!(c.flows, ["sample.other@1.0.0"]);
    assert_eq!(c.turned_off, ["sample.smoke"]);
}

/// #1116 review: a store whose every loaded flow is switched off fails the release check with
/// its own code: the person could start no flow, though every flow loaded.
#[test]
fn a_store_whose_every_flow_is_switched_off_fails() {
    let mut chosen = full_store(&[]);
    chosen.loaded.turned_off.insert("sample.smoke".into());
    let failures = judge_store(&chosen);
    assert_eq!(codes(&failures), ["flows.none_startable"]);
    assert_eq!(
        failures[0].detail,
        "no loaded flow can start: sample.smoke flow_turned_off"
    );
    assert!(counts(&chosen).flows.is_empty());
    // Nested too deep (here two flows that start each other, which a load would refuse),
    // nothing off: each named by its code, never as "turned off []".
    let mut deep = full_store(&[]);
    deep.loaded.flows.clear();
    let range = tamma_workflows::shared_flows::FlowRange::try_from("^1.0".to_owned()).unwrap();
    for (id, child) in [("s.a", "s.b"), ("s.b", "s.a")] {
        let mut flow = a_flow();
        flow.id = id.into();
        flow.requires.flows.insert(child.into(), range);
        deep.loaded.flows.push(flow);
    }
    let failures = judge_store(&deep);
    assert_eq!(codes(&failures), ["flows.none_startable"]);
    assert_eq!(
        failures[0].detail,
        "no loaded flow can start: s.a flow_too_deep, s.b flow_too_deep"
    );
}

/// v0.1.70: the index came, and every prompt entry in it was refused. Each is named with its
/// code; none is "not loaded", since a refused entry is never downloaded, and a stage whose
/// own prompt was refused is not named twice.
#[test]
fn a_store_whose_prompts_were_refused_fails_and_names_each_one() {
    let keys = ["architect/_system", "architect/plan-system-design"];
    let mut chosen = full_store(&[]);
    for key in keys {
        chosen.prompts.prompts.remove(key);
    }
    chosen.prompts.refused = keys.map(str::to_owned).into();
    chosen.refused_prompts = keys
        .map(|key| RefusedPrompt {
            key: key.into(),
            reason: PromptRefusal::Path,
        })
        .to_vec();
    let failures = judge_store(&chosen);
    assert_eq!(codes(&failures), ["prompts.refused", "prompts.refused"]);
    assert_eq!(
        failures[0].detail,
        "architect/_system path_not_for_key_and_sha256"
    );
    assert_eq!(failures[0].refusal, Some("path_not_for_key_and_sha256"));
    assert_eq!(counts(&chosen).prompts_refused, 2);
}

#[test]
fn no_index_no_prompts_or_one_not_downloaded_fail() {
    let mut none = Chosen::default();
    none.prompts.no_index = true;
    none.loaded.no_index = true;
    assert_eq!(codes(&judge_store(&none)), ["store.no_index"]);

    let empty = judge_store(&store_of(&[]));
    assert_eq!(codes(&empty)[0], "prompts.none_listed");
    assert!(
        codes(&empty)[1..]
            .iter()
            .all(|c| *c == "role_prompt.not_in_store"),
        "{empty:?}"
    );

    // Still downloading when the wait ran out: named once, as not loaded.
    let mut short = full_store(&[]);
    short.prompts.prompts.remove("tester/write-tests");
    short
        .prompts
        .downloading
        .insert("tester/write-tests".into());
    let failures = judge_store(&short);
    assert_eq!(codes(&failures), ["prompts.not_loaded"]);
    let listed = every_stage().len();
    assert_eq!(
        failures[0].detail,
        format!(
            "{} of {listed} listed prompts loaded (0 refused, 1 downloading)",
            listed - 1
        )
    );
}

/// Every stage, the bug fix's `implement` included, must have its own prompt in the store.
#[test]
fn a_store_without_a_stages_own_prompt_fails_for_that_stage() {
    let mut chosen = full_store(&[]);
    chosen.prompts.prompts.remove("developer/implement-fix");
    chosen.prompts.listed -= 1;
    let failures = judge_store(&chosen);
    assert_eq!(codes(&failures), ["role_prompt.not_in_store"]);
    assert_eq!(failures[0].detail, "developer/implement-fix");
}

/// A version for a newer app is not this release's to run; any other one passed over, a flow
/// that is off, one still downloading, or no flow at all is.
#[test]
fn only_flows_for_a_newer_app_may_be_passed_over() {
    let skipped = |for_newer_app| Skipped {
        id: "project.repos.discover".into(),
        version: version("2.0.0"),
        sha256: "0".repeat(64),
        reason: "a reason".into(),
        for_newer_app,
    };
    let mut newer = full_store(&[]);
    newer.skipped.push(skipped(true));
    assert_eq!(judge_store(&newer), []);

    let mut ours = full_store(&[]);
    ours.skipped.push(skipped(false));
    let failures = judge_store(&ours);
    assert_eq!(codes(&failures), ["flows.skipped"]);
    assert_eq!(failures[0].detail, "project.repos.discover@2.0.0: a reason");

    let mut off = full_store(&[]);
    off.loaded.flows.clear();
    off.loaded.broken.push(Broken {
        id: "project.repos.discover".into(),
        version: Some("1.0.0".into()),
        reason: "this app can run none of its published versions".into(),
    });
    // With no flow left to run, the person would be told so as well.
    assert_eq!(
        codes(&judge_store(&off)),
        ["flows.unusable", "flows.broken"]
    );

    let mut coming = full_store(&[]);
    coming.loaded.flows.clear();
    coming
        .loaded
        .downloading
        .insert("project.repos.discover".into());
    assert_eq!(
        codes(&judge_store(&coming)),
        ["flows.missing", "flows.downloading"]
    );

    // Only versions for a newer app: nothing for this version to run.
    let mut only_newer = full_store(&[]);
    only_newer.loaded.flows.clear();
    only_newer.skipped.push(skipped(true));
    let failures = judge_store(&only_newer);
    assert_eq!(codes(&failures), ["flows.none_listed"]);
    assert_eq!(
        failures[0].detail,
        "the index lists no flow this version runs (1 versions for a newer app)"
    );
}

/// What the plan stage's turn must get: the role's `_system` text, then its own action's, both
/// rendered as the app renders them. A stage whose own prompt is not in the store fails, though
/// the app would fall back to `_system`.
#[test]
fn the_expected_role_prompt_is_the_apps_rendering_of_the_stages_own_store_text() {
    let stage = stage_prompt("plan", false).unwrap();
    let own = format!("{}/{}", stage.role, stage.action);
    let system = format!("{}/_system", stage.role);
    let chosen = store_of(&[
        (&system, "---\nversion: 2\n---\nYou plan systems.\n"),
        (&own, "---\nversion: 1\n---\nPlan the design.\n"),
    ]);
    let (rendered, key, sha) = expected_role_prompt(&chosen, stage).unwrap();
    assert_eq!(rendered, "You plan systems.\n\nPlan the design.");
    assert_eq!(key, own);
    assert_eq!(sha, chosen.prompts.prompts[&own].sha256);

    let only_system = store_of(&[(&system, "You plan systems.\n")]);
    let e = expected_role_prompt(&only_system, stage).unwrap_err();
    assert_eq!(
        (e.code, e.detail.as_str()),
        ("role_prompt.not_in_store", own.as_str())
    );
}

/// A stage whose own text renders to nothing gets only `_system`: not what the store meant.
#[test]
fn a_stage_whose_own_text_renders_empty_fails() {
    let stage = stage_prompt("plan", false).unwrap();
    let own = format!("{}/{}", stage.role, stage.action);
    let system = format!("{}/_system", stage.role);
    let chosen = store_of(&[
        (&system, "You plan systems.\n"),
        (&own, "---\nversion: 1\n---\n\n"),
    ]);
    let e = expected_role_prompt(&chosen, stage).unwrap_err();
    assert_eq!(
        (e.code, e.detail.as_str()),
        ("role_prompt.empty", own.as_str())
    );
}

/// The first prompted turn passes only with exactly the app's rendering of the store's text.
#[test]
fn a_turn_passes_only_with_the_apps_rendering_of_the_stores_text() {
    let chosen = full_store(&[]);
    let (expected, key, sha) =
        expected_role_prompt(&chosen, stage_prompt("plan", false).unwrap()).unwrap();

    let good = judge_turn(&turn("plan", Some(&expected)), &chosen, false)
        .unwrap()
        .unwrap();
    assert_eq!(
        good,
        Turn {
            stage: "plan".into(),
            prompt_key: key,
            prompt_sha256: sha,
            received_sha256: sha256_hex(expected.as_bytes()),
        }
    );

    let wrong = judge_turn(&turn("plan", Some("Another text.")), &chosen, false).unwrap();
    assert_eq!(wrong.unwrap_err().code, "role_prompt.mismatch");
    let none = judge_turn(&turn("plan", None), &chosen, false).unwrap();
    assert_eq!(none.unwrap_err().code, "role_prompt.mismatch");

    // Only the role's `_system` prompt in the store: the stage's own text is not there.
    let only_system = store_of(&[("architect/_system", "You plan systems.\n")]);
    let lacking = judge_turn(
        &turn("plan", Some("You plan systems.")),
        &only_system,
        false,
    );
    assert_eq!(
        lacking.unwrap().unwrap_err().code,
        "role_prompt.not_in_store"
    );

    // A bug's implement turn is judged by the fix prompt; a stage with no prompt not at all.
    let fix = judge_turn(&turn("implement", Some("x")), &chosen, true).unwrap();
    assert!(fix.unwrap_err().detail.contains("developer/implement-fix"));
    assert_eq!(
        judge_turn(&turn("research", Some("x")), &chosen, false),
        None
    );
}

/// Every failure is printed with its detail, then the result line; the home folder never.
#[test]
fn the_report_prints_each_failure_and_the_result_without_the_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let lines = Mutex::new(Vec::<String>::new());
    let say = |l: &str| lines.lock().unwrap().push(l.to_owned());
    let failures = vec![
        Failure::new(
            "daemon.start",
            format!("cannot bind {}", home.join("tammad.sock").display()),
        ),
        Failure::new("ipc.connect", "connection closed by daemon"),
        Failure {
            refusal: Some("path_not_for_key_and_sha256"),
            ..Failure::new(
                "prompts.refused",
                "architect/_system path_not_for_key_and_sha256",
            )
        },
    ];
    assert!(!report(&Err(failures), &home, &say));
    let lines = lines.into_inner().unwrap();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(
        lines[0].starts_with("FAIL daemon.start: cannot bind <home>"),
        "{lines:?}"
    );
    assert!(!lines[0].contains(&home.display().to_string()), "{lines:?}");
    assert_eq!(lines[1], "FAIL ipc.connect: connection closed by daemon");
    assert_eq!(
        lines[2],
        "FAIL prompts.refused: architect/_system path_not_for_key_and_sha256"
    );
    let result: Value = serde_json::from_str(&lines[3]).unwrap();
    assert_eq!(
        result,
        json!({"status": "failed",
               "failures": ["daemon.start", "ipc.connect", "prompts.refused"],
               "refusals": {"path_not_for_key_and_sha256": 1}})
    );
}

/// A passing run prints its result line alone, and the gate passes.
#[test]
fn the_report_of_a_pass_is_one_result_line() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Mutex::new(Vec::<String>::new());
    let say = |l: &str| lines.lock().unwrap().push(l.to_owned());
    let passed = Passed {
        store: StoreCounts {
            seq: Some(118),
            prompts_listed: 403,
            prompts_taken: 403,
            prompts_refused: 0,
            flows: vec!["project.repos.discover@1.0.0".into()],
            turned_off: vec!["adl.debug".into()],
        },
        turn: Turn {
            stage: "plan".into(),
            prompt_key: "architect/plan-system-design".into(),
            prompt_sha256: "0".repeat(64),
            received_sha256: "1".repeat(64),
        },
    };
    assert!(report(&Ok(passed), dir.path(), &say));
    let lines = lines.into_inner().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let result: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(
        result,
        json!({"status": "passed", "seq": 118, "prompts_listed": 403, "prompts_taken": 403,
               "flows": ["project.repos.discover@1.0.0"], "turned_off": ["adl.debug"],
               "stage": "plan",
               "prompt": "architect/plan-system-design",
               "prompt_sha256": "0".repeat(64), "received_sha256": "1".repeat(64)})
    );
}

#[test]
fn only_a_home_that_is_empty_or_not_there_is_fresh() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(check_fresh(dir.path()), Ok(()));
    assert_eq!(check_fresh(&dir.path().join("new")), Ok(()));
    std::fs::create_dir(dir.path().join("logs")).unwrap();
    assert_eq!(check_fresh(dir.path()).unwrap_err().code, "home.not_fresh");
}

#[test]
fn a_run_that_ended_or_waits_for_the_person_has_stopped() {
    assert!(!stopped(&json!({"status": "running", "pending_tasks": []})));
    assert!(!stopped(&json!({"status": "waiting", "pending_tasks": []})));
    assert!(stopped(
        &json!({"status": "waiting", "pending_tasks": ["t1"]})
    ));
    assert!(stopped(&json!({"status": "failed"})));
    let why = why_stopped(
        &json!({"status": "waiting", "escalation": {"code": "PROMPT.NOT_FOUND", "message": "no prompt"}}),
        &json!({"tasks": [{"kind": "escalation", "reason": "PROMPT.NOT_FOUND", "summary": "no prompt for role"}]}),
    );
    assert_eq!(
        why,
        "the run is waiting; escalation code: PROMPT.NOT_FOUND; escalation message: no prompt; open task escalation (PROMPT.NOT_FOUND): no prompt for role"
    );
}
