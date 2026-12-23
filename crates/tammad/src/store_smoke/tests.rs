#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_workflows::flow_store::{PromptRefusal, RefusedPrompt, Skipped, StoredPrompt};
use tamma_workflows::shared_flows::{Broken, FlowVersion};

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

/// A settled store of `prompts`, every one listed and loaded.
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
    chosen
}

fn codes(failures: &[Failure]) -> Vec<&'static str> {
    failures.iter().map(|f| f.code).collect()
}

fn version(v: &str) -> FlowVersion {
    FlowVersion::try_from(v.to_owned()).unwrap()
}

#[test]
fn a_store_whose_every_prompt_is_taken_and_matches_its_sha256_passes() {
    let chosen = store_of(&[
        ("architect/_system", "Be an architect.\n"),
        ("tester/write-tests", "Test.\n"),
    ]);
    assert_eq!(judge_store(&chosen), []);
    let c = counts(&chosen);
    assert_eq!(
        (c.seq, c.prompts_listed, c.prompts_taken, c.prompts_refused),
        (Some(7), 2, 2, 0)
    );
}

/// v0.1.70: the index came, and every prompt entry in it was refused. Each is named with its
/// code; none is "not loaded", since a refused entry is never downloaded.
#[test]
fn a_store_whose_prompts_were_refused_fails_and_names_each_one() {
    let mut chosen = store_of(&[]);
    chosen.prompts.listed = 2;
    let keys = ["architect/_system", "architect/plan-system-design"];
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
fn no_index_no_prompts_a_missing_prompt_or_wrong_text_fail() {
    let mut none = Chosen::default();
    none.prompts.no_index = true;
    none.loaded.no_index = true;
    assert_eq!(codes(&judge_store(&none)), ["store.no_index"]);

    assert_eq!(codes(&judge_store(&store_of(&[]))), ["prompts.none_listed"]);

    let mut short = store_of(&[("architect/_system", "Be an architect.\n")]);
    short.prompts.listed = 2;
    short
        .prompts
        .downloading
        .insert("tester/write-tests".into());
    let failures = judge_store(&short);
    assert_eq!(codes(&failures), ["prompts.not_loaded"]);
    assert_eq!(
        failures[0].detail,
        "1 of 2 listed prompts loaded (0 refused, 1 downloading)"
    );

    let mut changed = store_of(&[("architect/_system", "Be an architect.\n")]);
    let p = changed
        .prompts
        .prompts
        .get_mut("architect/_system")
        .unwrap();
    p.raw.push_str("And something else.\n");
    let failures = judge_store(&changed);
    assert_eq!(codes(&failures), ["prompts.sha256"]);
    assert_eq!(failures[0].detail, "architect/_system");
}

/// A version for a newer app is not this release's to run; any other one passed over, a flow
/// that is off, or one still downloading is.
#[test]
fn only_flows_for_a_newer_app_may_be_passed_over() {
    let skipped = |for_newer_app| Skipped {
        id: "project.repos.discover".into(),
        version: version("2.0.0"),
        sha256: "0".repeat(64),
        reason: "a reason".into(),
        for_newer_app,
    };
    let mut newer = store_of(&[("architect/_system", "Be an architect.\n")]);
    newer.skipped.push(skipped(true));
    assert_eq!(judge_store(&newer), []);

    let mut ours = store_of(&[("architect/_system", "Be an architect.\n")]);
    ours.skipped.push(skipped(false));
    let failures = judge_store(&ours);
    assert_eq!(codes(&failures), ["flows.skipped"]);
    assert_eq!(failures[0].detail, "project.repos.discover@2.0.0: a reason");

    let mut off = store_of(&[("architect/_system", "Be an architect.\n")]);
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

    let mut coming = store_of(&[("architect/_system", "Be an architect.\n")]);
    coming
        .loaded
        .downloading
        .insert("project.repos.discover".into());
    assert_eq!(
        codes(&judge_store(&coming)),
        ["flows.missing", "flows.downloading"]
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
