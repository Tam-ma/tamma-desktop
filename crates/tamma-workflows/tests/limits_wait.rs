//! With every account for a step out of usage, a workflow run waits — durably, saying for whom
//! and until when — instead of failing, and resumes by itself once the account resets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{status, Harness, T0};
use serde_json::{json, Value};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{PortError, Scripted};

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

fn start(wf: &tamma_workflows::Workflows) -> String {
    let s = wf
        .workflow_start(
            json!({"definition_id": "adl.triage", "issue_id": "ISSUE-1", "project_id": "proj", "brief": "Add rate limiting."}),
            "local:test",
        )
        .unwrap();
    s["workflow_id"].as_str().unwrap().to_owned()
}

/// The hub suspended the step: the only account for it is out until `resumes`.
fn out_of_usage(resumes: Option<i64>) -> Scripted {
    Scripted::Fail(PortError::waiting_for_limits(&json!({
        "resumes_at_ms": resumes,
        "accounts": [{"id": "glm-work", "resets_at_ms": resumes}],
    })))
}

fn triage_turns(h: &Harness) -> usize {
    h.agent
        .calls()
        .iter()
        .filter(|c| c.document_type == K::TriageDecision)
        .count()
}

/// The hub's answer per account: `glm-work` can run again once `back` holds.
fn hub_says(back: bool) -> impl Fn(&[String]) -> bool {
    move |accounts: &[String]| {
        assert_eq!(
            accounts,
            ["glm-work".to_owned()],
            "asks only about the account it waits on"
        );
        back
    }
}

fn waits(h: &Harness) -> Vec<Value> {
    h.events_of("WORKFLOW.RUN.WAITING")
        .into_iter()
        .filter(|e| e["gate"] == "limits")
        .collect()
}

#[test]
fn a_single_provider_run_waits_says_until_when_and_resumes_after_the_reset() {
    let h = Harness::new();
    let wf = h.open();
    h.agent
        .push(K::TriageDecision, out_of_usage(Some(T0 + HOUR)));
    let id = start(&wf);

    // Waiting, not failed, and it says for whom and until when.
    let st = status(&wf, &id);
    assert_eq!(st["status"], "waiting", "{st}");
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
    let w = waits(&h);
    assert_eq!(w.len(), 1);
    assert_eq!(w[0]["resumesAtMs"], T0 + HOUR);
    assert_eq!(w[0]["accounts"], json!(["glm-work"]));
    assert_eq!(w[0]["stage_id"], "triage");
    assert!(
        w[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Waiting for glm-work — resumes at "),
        "{}",
        w[0]["message"]
    );
    assert_eq!(triage_turns(&h), 1);

    // Driving again before the reset does nothing, and the run stays parked while the hub
    // says the account is still out.
    assert_eq!(wf.drive(&id).unwrap(), "waiting");
    assert!(wf.limits_tick(&hub_says(false)).unwrap().is_empty());
    assert_eq!(triage_turns(&h), 1);

    // After the reset the hub says it can run: the run resumes and the step runs again.
    h.clock.set(T0 + HOUR + 1_000);
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    let resumed = h.events_of("WORKFLOW.RUN.RESUMED");
    assert_eq!(resumed.last().unwrap()["resumed_by"], "limits");
    let done = wf.drive(&id).unwrap();
    assert_eq!(done, "completed", "{}", status(&wf, &id));
    assert_eq!(triage_turns(&h), 2);
    assert!(wf.limits_tick(&hub_says(true)).unwrap().is_empty());
}

#[test]
fn an_early_reset_reported_by_the_hub_resumes_before_the_expected_time() {
    let h = Harness::new();
    let wf = h.open();
    h.agent
        .push(K::TriageDecision, out_of_usage(Some(T0 + 3 * HOUR)));
    let id = start(&wf);
    assert_eq!(status(&wf, &id)["status"], "waiting");
    // The hub's re-check found the account back early.
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    assert_eq!(wf.drive(&id).unwrap(), "completed");
}

#[test]
fn a_restart_while_waiting_keeps_the_wait_and_still_resumes() {
    let h = Harness::new();
    let id = {
        let wf = h.open();
        h.agent
            .push(K::TriageDecision, out_of_usage(Some(T0 + HOUR)));
        let id = start(&wf);
        assert_eq!(status(&wf, &id)["status"], "waiting");
        id
    };
    // Restart: recovery re-drives open runs, but a run waiting on limits stays waiting.
    let wf = h.open();
    wf.recover().unwrap();
    let st = status(&wf, &id);
    assert_eq!(st["status"], "waiting", "{st}");
    assert_eq!(triage_turns(&h), 1);
    assert!(wf.limits_tick(&hub_says(false)).unwrap().is_empty());

    h.clock.set(T0 + HOUR + 1_000);
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    assert_eq!(wf.drive(&id).unwrap(), "completed");
    assert_eq!(triage_turns(&h), 2);
}

#[test]
fn an_unknown_reset_waits_says_so_plainly_and_resumes_when_the_account_is_back() {
    let h = Harness::new();
    let wf = h.open();
    h.agent.push(K::TriageDecision, out_of_usage(None));
    let id = start(&wf);
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let w = waits(&h);
    assert_eq!(w.len(), 1);
    assert!(w[0]["resumesAtMs"].is_null());
    assert_eq!(
        w[0]["message"],
        "Waiting for glm-work — its reset time isn't known yet; Tamma checks it every 5 minutes and resumes when it's back"
    );

    // No time to wait for: nothing resumes until the hub's re-check finds the account back.
    h.clock.advance(30 * MIN);
    assert!(wf.limits_tick(&hub_says(false)).unwrap().is_empty());
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);

    // Still out after all: it waits again without repeating the same notice.
    h.agent.push(K::TriageDecision, out_of_usage(None));
    assert_eq!(wf.drive(&id).unwrap(), "waiting");
    assert_eq!(waits(&h).len(), 1);
    assert!(wf.limits_tick(&hub_says(false)).unwrap().is_empty());

    // Back: this time the step runs.
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    assert_eq!(wf.drive(&id).unwrap(), "completed");
    assert_eq!(triage_turns(&h), 3);
    assert!(h.events_of("WORKFLOW.RUN.FAILED").is_empty());
}

#[test]
fn a_cancelled_run_is_never_resumed_by_a_reset() {
    let h = Harness::new();
    let wf = h.open();
    h.agent
        .push(K::TriageDecision, out_of_usage(Some(T0 + HOUR)));
    let id = start(&wf);
    wf.workflow_cancel(
        json!({"workflow_id": id, "reason": "Not needed."}),
        "local:test",
    )
    .unwrap();
    h.clock.set(T0 + 2 * HOUR);
    assert!(wf.limits_tick(&hub_says(true)).unwrap().is_empty());
    assert_eq!(status(&wf, &id)["status"], "cancelled");
    assert_eq!(triage_turns(&h), 1);
}
