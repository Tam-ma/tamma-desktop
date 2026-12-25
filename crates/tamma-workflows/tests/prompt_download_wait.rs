//! A request made while Tamma's prompts download (the first ~50 s after a first start, or
//! longer offline) waits for the prompts its stage needs, with no limit, and goes on by itself
//! when they come: never on another prompt, never failed. The chat says why in one line, once
//! the store answered, per project and state; nothing more is said when it goes on.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::{drive_kicked, prompt_lines, record_kicks, DownloadingStore, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::prompt_wait::PromptStoreLink;
use tamma_workflows::Workflows;

/// The architect's entries as the live index lists them (`architect/_system` is the recorded
/// entry of `flow_store.rs`'s `LIVE_*`), with others of the 403 still downloading beside them.
const PLAN_KEYS: [&str; 2] = ["architect/plan-system-design", "architect/_system"];
const OTHERS: [&str; 2] = ["developer/implement-feature", "tester/write-tests"];

fn plan(wf: &Workflows, repo: &std::path::Path) -> String {
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-8",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "title": "Plan a thing",
            }),
            "local:test",
        )
        .unwrap();
    started["workflow_id"].as_str().unwrap().to_owned()
}

fn status(wf: &Workflows, id: &str) -> Value {
    wf.workflow_status(json!({"workflow_id": id})).unwrap()["status"].clone()
}

fn plan_turns(h: &Harness) -> Vec<Option<String>> {
    h.agent
        .calls()
        .into_iter()
        .filter(|c| c.document_type == K::Plan)
        .map(|c| c.role_prompt)
        .collect()
}

type Kicks = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

fn keys(keys: &[&str]) -> BTreeSet<String> {
    keys.iter().map(|k| (*k).to_owned()).collect()
}

fn line(link: PromptStoreLink) -> (String, String) {
    (link.kind().to_owned(), link.text().to_owned())
}

/// A plan started while its prompts and others download: it waits, as it was, and the host was
/// asked once to check the store.
fn waiting_plan() -> (Harness, Workflows, DownloadingStore, String, Kicks) {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let checks = count_checks(&wf);
    let all: Vec<&str> = PLAN_KEYS.iter().chain(&OTHERS).copied().collect();
    let store = DownloadingStore::install(&wf, &all);
    let id = plan(&wf, &repo);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
    // Driven again, it waits as it was: the host is not asked again.
    wf.drive(&id).unwrap();
    assert_eq!(*checks.lock().unwrap(), 1);
    (h, wf, store, id, kicks)
}

/// The store checks the host was asked for.
fn count_checks(wf: &Workflows) -> std::sync::Arc<std::sync::Mutex<usize>> {
    let checks = std::sync::Arc::new(std::sync::Mutex::new(0));
    let count = checks.clone();
    wf.on_prompt_wait(std::sync::Arc::new(move || *count.lock().unwrap() += 1));
    checks
}

/// Run `id` waits for the plan's prompts: running, no plan turn, not failed. Its status says it
/// waits, with the code, not that it works.
fn assert_waits(h: &Harness, wf: &Workflows, id: &str) {
    assert_eq!(status(wf, id), "running");
    let run = wf.workflow_status(json!({"workflow_id": id})).unwrap();
    assert_eq!(run["waiting_for_prompts"], true, "{run}");
    assert_eq!(run["waiting_code"], "PROMPT.DOWNLOADING", "{run}");
    let tree = wf.workflow_tree(id).unwrap();
    assert_eq!(tree["root"]["work_state"], "waiting", "{tree}");
    assert_eq!(plan_turns(h), Vec::<Option<String>>::new());
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED"), Vec::<Value>::new());
    assert_eq!(wf.wanted_prompts(), keys(&PLAN_KEYS));
    assert!(wf.waits_for_prompts());
}

/// How a run of a plan ended, as two runs of it are compared: its status, its escalation's code
/// and its completion check's verdict.
fn how_it_ended(run: &Value) -> Value {
    json!({
        "status": run["status"],
        "escalation": run["escalation"]["code"],
        "verdict": run["completion_check"]["verdict"],
    })
}

/// How the same plan ends when its prompts are here from the start: how a plan that waited must
/// end too.
fn ended_with_prompts_here() -> Value {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    DownloadingStore::install(&wf, &OTHERS);
    let id = plan(&wf, &repo);
    drive_kicked(&wf, &kicks);
    assert_eq!(
        plan_turns(&h),
        [Some("ROLE PROMPT architect/plan-system-design".to_owned())]
    );
    let run = wf.workflow_status(json!({"workflow_id": id})).unwrap();
    common::assert_ended(&run);
    how_it_ended(&run)
}

/// Run `id` went on, once, on its own prompt, and ended as the same plan ends with its prompts
/// here from the start.
fn assert_went_on(h: &Harness, wf: &Workflows, id: &str) {
    assert_eq!(
        plan_turns(h),
        [Some("ROLE PROMPT architect/plan-system-design".to_owned())]
    );
    let run = wf.workflow_status(json!({"workflow_id": id})).unwrap();
    common::assert_ended(&run);
    assert_eq!(
        how_it_ended(&run),
        ended_with_prompts_here(),
        "status: {}",
        run["status"]
    );
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED"), Vec::<Value>::new());
    assert_eq!(wf.wanted_prompts(), BTreeSet::new());
    assert!(!wf.waits_for_prompts());
    assert_eq!(run["waiting_for_prompts"], false, "{run}");
}

#[test]
fn planning_started_during_the_download_waits_then_goes_on_by_itself() {
    let (h, wf, store, id, kicks) = waiting_plan();
    // Nothing is said before the store answered.
    assert_eq!(prompt_lines(&h), Vec::<(String, String)>::new());
    // It answered with a file: one line, in the project's chat, no ids in it.
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    let said = [line(PromptStoreLink::Downloading)];
    assert_eq!(prompt_lines(&h), said);
    assert!(!said[0].1.contains(&id));

    // Other prompts, and one of the two it needs, come: it still waits.
    store.arrive(&wf, &OTHERS);
    store.arrive(&wf, &PLAN_KEYS[1..]);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_eq!(plan_turns(&h), Vec::<Option<String>>::new());
    assert_eq!(wf.wanted_prompts(), keys(&PLAN_KEYS));

    // The last one comes: the run goes on by itself, on its own prompt.
    store.arrive(&wf, &PLAN_KEYS[..1]);
    assert_eq!(kicks.lock().unwrap().clone(), std::slice::from_ref(&id));
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
    // Nothing more is said when it goes on, nor when the store answers again.
    wf.set_prompt_store_link(PromptStoreLink::Offline);
    assert_eq!(prompt_lines(&h), said);
}

#[test]
fn an_offline_computer_is_told_how_to_get_the_prompts_and_the_run_still_goes_on() {
    let (h, wf, store, id, kicks) = waiting_plan();
    wf.set_prompt_store_link(PromptStoreLink::Offline);
    // Said once, however often the download fails the same way.
    wf.set_prompt_store_link(PromptStoreLink::Offline);
    let offline = (
        "prompts.offline".to_owned(),
        "I can't download Tamma's prompts right now. If this computer is offline, connect it to the internet. I'll go on by myself when they arrive.".to_owned(),
    );
    assert_eq!(prompt_lines(&h), std::slice::from_ref(&offline));
    // Back online, the prompts come and the run goes on.
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    let lines = [offline, line(PromptStoreLink::Downloading)];
    assert_eq!(prompt_lines(&h), lines);
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
    assert_eq!(prompt_lines(&h), lines);
}

#[test]
fn a_store_that_does_not_answer_is_said_and_the_run_keeps_waiting() {
    let (h, wf, _store, id, kicks) = waiting_plan();
    wf.set_prompt_store_link(PromptStoreLink::Failing);
    let failing = (
        "prompts.failing".to_owned(),
        "Tamma's prompt store isn't answering right now. I'll keep trying, and your request starts as soon as the prompts are here.".to_owned(),
    );
    // No limit: driven again however often, the run is not failed and does not run without
    // its prompts.
    for _ in 0..3 {
        wf.drive(&id).unwrap();
        wf.set_prompt_store_link(PromptStoreLink::Failing);
    }
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
    assert_eq!(prompt_lines(&h), [failing]);
}

#[test]
fn an_index_this_version_cannot_use_asks_for_an_update_and_the_run_keeps_waiting() {
    let (h, wf, _store, id, kicks) = waiting_plan();
    wf.set_prompt_store_link(PromptStoreLink::UpdateNeeded);
    wf.set_prompt_store_link(PromptStoreLink::UpdateNeeded);
    assert_eq!(
        prompt_lines(&h),
        [(
            "prompts.update_needed".to_owned(),
            "Tamma needs an update to get its prompts. Please install it; your request starts as soon as the prompts are here.".to_owned(),
        )]
    );
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
}

#[test]
fn a_prompt_that_cannot_be_saved_says_so_and_the_run_keeps_waiting() {
    let (h, wf, _store, id, kicks) = waiting_plan();
    wf.set_prompt_store_link(PromptStoreLink::CannotSave);
    assert_eq!(
        prompt_lines(&h),
        [(
            "prompts.cannot_save".to_owned(),
            "Tamma can't save prompts on this computer; check free disk space. Your request starts as soon as they're saved.".to_owned(),
        )]
    );
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
}

#[test]
fn a_run_cancelled_while_it_waits_waits_for_nothing_and_is_not_said_or_driven() {
    let (h, wf, store, id, kicks) = waiting_plan();
    wf.workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(status(&wf, &id), "cancelled");
    // Its prompts are no longer fetched first, and the store is not retried for it.
    assert_eq!(wf.wanted_prompts(), BTreeSet::new());
    assert!(!wf.waits_for_prompts());
    // No line is said for it, and its prompts coming drive nothing.
    wf.set_prompt_store_link(PromptStoreLink::Offline);
    assert_eq!(prompt_lines(&h), Vec::<(String, String)>::new());
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(kicks.lock().unwrap().clone(), Vec::<String>::new());
    assert_eq!(plan_turns(&h), Vec::<Option<String>>::new());
    assert_eq!(status(&wf, &id), "cancelled");
}

#[test]
fn a_run_that_waited_across_a_restart_waits_again_then_goes_on() {
    let (h, wf, _store, id, _kicks) = waiting_plan();
    drop(wf);
    // The app opens again, its prompts still downloading.
    let wf = h.open();
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install(&wf, &PLAN_KEYS);
    // Recovery drives it again, as the daemon's does after a restart.
    wf.recover().unwrap();
    drive_kicked(&wf, &kicks);
    assert_waits(&h, &wf, &id);
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
}

/// Review of #1124 (round 3 L5): prompts published while a stage looks for them (after its
/// lookup answered they are still downloading, before the run is kept as waiting) are seen as
/// the run is kept: it is driven again at once, nothing is said, and it goes on.
#[test]
fn prompts_that_come_while_a_stage_looks_for_them_are_not_waited_for() {
    use std::sync::{Arc, Mutex};
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let checks = count_checks(&wf);
    let store = DownloadingStore::install(&wf, &PLAN_KEYS);
    // The first lookup answers "still downloading", and the prompts come before it returns.
    let racing = Arc::new(Mutex::new(true));
    let (source, publisher, first) = (store.clone(), wf.clone(), racing.clone());
    wf.set_role_prompts(Arc::new(move |_, role, action| {
        let answer = source.resolve(role, action);
        if std::mem::take(&mut *first.lock().unwrap()) {
            source.arrive(&publisher, &PLAN_KEYS);
        }
        answer
    }));
    let id = plan(&wf, &repo);
    assert!(!*racing.lock().unwrap());
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
    assert_eq!(*checks.lock().unwrap(), 0);
    assert_eq!(prompt_lines(&h), Vec::<(String, String)>::new());
    // The lookup holds the service: let it go.
    let source = store.clone();
    wf.set_role_prompts(Arc::new(move |_, role, action| {
        source.resolve(role, action)
    }));
}

#[test]
fn planning_before_the_index_came_waits_for_it_then_for_its_prompts() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install_without_index(&wf, &PLAN_KEYS);
    let id = plan(&wf, &repo);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
    // The index came, listing them as still downloading: it still waits.
    store.index_came(&wf);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
}

/// Review of #1124 (M2): an action's prompt the index stops listing while a run waits is not
/// coming: the run goes on with its role's general prompt (`_system`), as the threads resolver
/// answers, and ends as the plan does.
#[test]
fn a_prompt_the_index_stops_listing_while_a_run_waits_goes_on_with_its_roles_general_prompt() {
    let (h, wf, store, id, kicks) = waiting_plan();
    // Its role's `_system` prompt came; the action's own prompt is no longer listed.
    store.arrive(&wf, &PLAN_KEYS[1..]);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    store.unlist(&wf, &PLAN_KEYS[..1]);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_eq!(
        plan_turns(&h),
        [Some("ROLE PROMPT architect/_system".to_owned())]
    );
    let run = wf.workflow_status(json!({"workflow_id": id})).unwrap();
    common::assert_ended(&run);
    assert_eq!(h.events_of("WORKFLOW.RUN.FAILED"), Vec::<Value>::new());
    assert_eq!(wf.wanted_prompts(), BTreeSet::new());
    assert!(!wf.waits_for_prompts());
}

/// Review of #1124 (M2): when the index stops listing both the action's prompt and its role's
/// general one, nothing answers: the run fails with `PROMPT.NOT_FOUND`, never on another
/// prompt.
#[test]
fn a_run_whose_prompt_and_general_prompt_are_both_unlisted_fails_with_not_found() {
    let (h, wf, store, id, kicks) = waiting_plan();
    store.unlist(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_eq!(status(&wf, &id), "failed");
    assert_eq!(plan_turns(&h), Vec::<Option<String>>::new());
    let failed = h.events_of("WORKFLOW.RUN.FAILED");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error_code"], "PROMPT.NOT_FOUND");
    assert_eq!(wf.wanted_prompts(), BTreeSet::new());
    assert!(!wf.waits_for_prompts());
}

#[test]
fn a_run_waiting_when_no_store_answers_any_more_goes_on_with_what_answers() {
    let (h, wf, store, id, kicks) = waiting_plan();
    store.turn_off(&wf);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_eq!(status(&wf, &id), "failed");
    let failed = h.events_of("WORKFLOW.RUN.FAILED");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error_code"], "PROMPT.NOT_FOUND");
    assert!(!wf.waits_for_prompts());
}

#[test]
fn a_prompt_already_here_waits_for_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let checks = count_checks(&wf);
    DownloadingStore::install(&wf, &OTHERS);
    let id = plan(&wf, &repo);
    drive_kicked(&wf, &kicks);
    assert_went_on(&h, &wf, &id);
    assert_eq!(*checks.lock().unwrap(), 0);
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    assert_eq!(prompt_lines(&h), Vec::<(String, String)>::new());
}

/// Review of #1124: a line is said to each wait, not once per process: a later request that
/// waits too is told again, after the first went on.
#[test]
fn a_second_wait_in_the_same_project_is_told_again() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install(&wf, &PLAN_KEYS);
    let first = plan(&wf, &repo);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    let downloading = line(PromptStoreLink::Downloading);
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    assert_eq!(prompt_lines(&h), std::slice::from_ref(&downloading));
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&first));
    let run = wf.workflow_status(json!({"workflow_id": first})).unwrap();
    common::assert_ended(&run);
    assert_eq!(
        how_it_ended(&run),
        ended_with_prompts_here(),
        "status: {}",
        run["status"]
    );

    // A new index lists the plan's prompts again, still to come: the next plan waits.
    store.relist(&wf, &PLAN_KEYS);
    let second = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-9",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "title": "Plan another thing",
            }),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_eq!(status(&wf, &second), "running");
    assert_eq!(wf.wanted_prompts(), keys(&PLAN_KEYS));
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    assert_eq!(prompt_lines(&h), [downloading.clone(), downloading]);
}

/// Review of #1124: a run started with no project belongs to the `default` project, as every
/// classic run without one does: it waits as any other, and that project's chat is told.
#[test]
fn a_run_started_with_no_project_is_told_in_the_default_projects_chat() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install(&wf, &PLAN_KEYS);
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-9",
                "repo_path": repo.to_string_lossy(),
                "title": "Plan a thing",
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert_waits(&h, &wf, &id);
    wf.set_prompt_store_link(PromptStoreLink::Offline);
    assert_eq!(prompt_lines(&h), [line(PromptStoreLink::Offline)]);
    let said: Vec<Value> = h
        .events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .map(|p| p["projectId"].clone())
        .collect();
    assert_eq!(said, [json!("default")]);
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
}

/// Supervisor ruling on #1124: a repeating schedule keeps one waiting run, not one per tick.
/// A schedule's start is never held (a store flow does not start from a schedule); its run
/// waits for its prompts like any other and stays running, so the next ticks overlap it and
/// are skipped. When the prompts come, that one run goes on.
#[test]
fn a_schedule_ticking_while_its_prompts_download_keeps_one_waiting_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let store = DownloadingStore::install(&wf, &PLAN_KEYS);
    wf.schedule_create(
        json!({"schedule_id": "plan-often", "project_id": "proj", "definition_id": "adl.plan",
               "trigger": {"kind": "cron", "expr": "* * * * *"},
               "input": {"title": "Plan a thing", "issue_id": "ISSUE-8",
                         "repo_path": repo.to_string_lossy()},
               "command_id": "create-plan-often"}),
        "local:test",
    )
    .unwrap();
    let mut runs = Vec::new();
    for _ in 0..3 {
        h.clock.advance(60_000);
        let tick = wf.schedule_tick().unwrap();
        for fired in tick["fired"].as_array().unwrap() {
            if let Some(id) = fired["workflow_id"].as_str() {
                runs.push(id.to_owned());
                let _ = wf.drive(id);
            }
        }
        drive_kicked(&wf, &kicks);
    }
    assert_eq!(runs.len(), 1);
    let id = runs[0].clone();
    assert_waits(&h, &wf, &id);
    let history = wf
        .schedule_history(json!({"schedule_id": "plan-often", "limit": 10}))
        .unwrap();
    let mut states: Vec<String> = history["occurrences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["state"].as_str().unwrap().to_owned())
        .collect();
    states.sort();
    assert_eq!(states, ["dispatched", "skipped_overlap", "skipped_overlap"]);

    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), std::slice::from_ref(&id));
    assert_went_on(&h, &wf, &id);
}
