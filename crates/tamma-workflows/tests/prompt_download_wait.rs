//! A request made while Tamma's prompts download (the first ~50 s after a first start, or
//! longer offline) waits for the prompts its stage needs, with no limit, and goes on by itself
//! when they come: never on another prompt, never failed. The chat says why in one line while
//! it waits; nothing more is said when it goes on.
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

/// A plan started while its prompts and others download: it waits, as it was.
fn waiting_plan() -> (Harness, Workflows, DownloadingStore, String, Kicks) {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    let all: Vec<&str> = PLAN_KEYS.iter().chain(&OTHERS).copied().collect();
    let store = DownloadingStore::install(&wf, &all);
    let id = plan(&wf, &repo);
    drive_kicked(&wf, &kicks);
    // Not failed, and no plan turn ran without its prompt.
    assert_eq!(status(&wf, &id), "running");
    assert!(plan_turns(&h).is_empty(), "no plan turn without its prompt");
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
    (h, wf, store, id, kicks)
}

#[test]
fn planning_started_during_the_download_waits_then_goes_on_by_itself() {
    let (h, wf, store, id, kicks) = waiting_plan();
    // The prompts it waits for are fetched first.
    assert_eq!(
        wf.wanted_prompts(),
        PLAN_KEYS
            .map(str::to_owned)
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    // One line, in the project's chat, no ids in it.
    let said = [(
        "prompts.downloading".to_owned(),
        PromptStoreLink::Downloading.text().to_owned(),
    )];
    assert_eq!(prompt_lines(&h), said);
    assert!(!said[0].1.contains(&id));

    // Other prompts, and one of the two it needs, come: it still waits.
    store.arrive(&wf, &OTHERS);
    store.arrive(&wf, &PLAN_KEYS[1..]);
    assert_eq!(drive_kicked(&wf, &kicks), Vec::<String>::new());
    assert!(plan_turns(&h).is_empty());

    // The last one comes: the run goes on by itself, on its own prompt.
    store.arrive(&wf, &PLAN_KEYS[..1]);
    assert_eq!(kicks.lock().unwrap().clone(), std::slice::from_ref(&id));
    drive_kicked(&wf, &kicks);
    assert_eq!(
        plan_turns(&h).first().cloned().flatten().as_deref(),
        Some("ROLE PROMPT architect/plan-system-design")
    );
    assert_ne!(status(&wf, &id), "failed");
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
    assert!(wf.wanted_prompts().is_empty());
    // Nothing more is said when it goes on.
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
    let lines = prompt_lines(&h);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines.last(), Some(&offline));
    // Back online, the prompts come and the run goes on, with nothing more said.
    wf.set_prompt_store_link(PromptStoreLink::Downloading);
    store.arrive(&wf, &PLAN_KEYS);
    assert_eq!(drive_kicked(&wf, &kicks), [id]);
    assert_eq!(plan_turns(&h).len(), 1);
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
    assert_eq!(prompt_lines(&h).last(), Some(&failing));
    // No limit: driven again however often, the run is not failed and does not run without
    // its prompts.
    for _ in 0..3 {
        wf.drive(&id).unwrap();
    }
    drive_kicked(&wf, &kicks);
    assert_eq!(status(&wf, &id), "running");
    assert!(plan_turns(&h).is_empty());
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
    // Said once still.
    assert_eq!(
        prompt_lines(&h).iter().filter(|l| *l == &failing).count(),
        1
    );
}

#[test]
fn a_prompt_already_here_waits_for_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let kicks = record_kicks(&wf);
    DownloadingStore::install(&wf, &OTHERS);
    plan(&wf, &repo);
    drive_kicked(&wf, &kicks);
    assert_eq!(
        plan_turns(&h).first().cloned().flatten().as_deref(),
        Some("ROLE PROMPT architect/plan-system-design")
    );
    assert!(prompt_lines(&h).is_empty());
    assert!(wf.wanted_prompts().is_empty());
}
