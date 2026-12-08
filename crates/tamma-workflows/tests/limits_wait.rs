//! With every account for a step out of usage, a workflow run waits — durably, saying for whom
//! and until when — instead of failing, and resumes by itself once the account resets.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{status, Harness, T0};
use serde_json::{json, Value};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};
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
    common::drive_to_end(&wf, &id);
    assert_eq!(triage_turns(&h), 2);
    assert!(wf.limits_tick(&hub_says(true)).unwrap().is_empty());
    // The wait was blocked time, not a run again: the same turn went on, and the stage did
    // not start again.
    assert!(
        h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN").is_empty(),
        "{:?}",
        h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN")
    );
    let starts: Vec<Value> = h
        .events_of("WORKFLOW.STAGE.STARTED")
        .into_iter()
        .filter(|e| e["stage_id"] == "triage")
        .collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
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
    common::drive_to_end(&wf, &id);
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
    common::drive_to_end(&wf, &id);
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

    // Still out after all: it waits again, and says so again (the run view follows these
    // events, so a wait after a resume is never silent).
    h.agent.push(K::TriageDecision, out_of_usage(None));
    assert_eq!(wf.drive(&id).unwrap(), "waiting");
    assert_eq!(waits(&h).len(), 2);
    let types = h.event_types();
    let last_resumed = types
        .iter()
        .rposition(|t| t == "WORKFLOW.RUN.RESUMED")
        .unwrap();
    let last_waiting = types
        .iter()
        .rposition(|t| t == "WORKFLOW.RUN.WAITING")
        .unwrap();
    assert!(
        last_waiting > last_resumed,
        "waiting is said after the resume"
    );
    assert!(wf.limits_tick(&hub_says(false)).unwrap().is_empty());

    // Back: this time the step runs.
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    common::drive_to_end(&wf, &id);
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

/// A hub with one account, `glm-work`, that can do every kind of work.
fn hub_with_glm(h: &Harness) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                secrets: None,
                providers_dir: h.base.join("providers"),
                factory: factory.clone(),
                clock: h.clock.clone(),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "glm-work", "driver": "claude", "account": "work",
            "account_home": "isolated", "display_name": "GLM", "models": ["m"],
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({"chain": {
            "id": "coding", "scope": {"role": "coder"},
            "entries": [{"instance_id": "glm-work", "model": "m"}],
        }}))
        .unwrap(),
    )
    .unwrap();
    (factory, hub)
}

#[test]
fn with_no_read_and_no_reset_time_the_run_says_so_and_try_again_releases_it() {
    let h = Harness::new();
    let (factory, hub) = hub_with_glm(&h);
    // The tool has no quiet usage read, and its limit error gave no reset time.
    hub.probe("glm-work").unwrap();
    factory
        .account("glm-work")
        .fail_next_turn(tamma_providers::driver::ProviderError::quota(
            "session",
            tamma_providers::usage::WindowKind::Session,
            None,
        ));
    let r = hub
        .run_turn(
            serde_json::from_value(json!({"workflow_id": "x", "role": "coder", "input": "hi"}))
                .unwrap(),
        )
        .unwrap();
    assert_eq!(r["status"], "suspended", "{r}");

    let mut cfg = h.config();
    cfg.ports.hub = Some(hub.clone());
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    h.agent.push(K::TriageDecision, out_of_usage(None));
    let id = start(&wf);
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let w = waits(&h);
    assert_eq!(w[0]["canAutoCheck"], false);
    assert_eq!(w[0]["accountIds"], json!(["glm-work"]));
    assert_eq!(
        w[0]["message"],
        "claude work can't tell us when it's back. Press Try again, or check the account."
    );
    // Hours later nothing has changed on its own, and resuming the run does not unpark it.
    h.clock.advance(6 * HOUR);
    hub.recheck_stale();
    assert_eq!(wf.drive(&id).unwrap(), "waiting");
    let still = wf.workflow_resume(json!({"workflow_id": id}), "local:test");
    assert!(still.is_err() || status(&wf, &id)["status"] == "waiting");

    // Try again on a CLI tool: no synthetic turn; the oldest work waiting on it (this run) is
    // released through the normal path. Its step hits the limit again: it waits again.
    let requests = factory.account("glm-work").requests().len();
    assert_eq!(
        hub.limit_try_again("glm-work").unwrap()["status"],
        "next_task"
    );
    assert_eq!(factory.account("glm-work").requests().len(), requests);
    assert_eq!(
        wf.oldest_limits_wait_on("glm-work")
            .unwrap()
            .map(|(_, id)| id),
        Some(id.clone())
    );
    assert!(wf.resume_limits_wait(&id).unwrap());
    h.agent.push(K::TriageDecision, out_of_usage(None));
    assert_eq!(wf.drive(&id).unwrap(), "waiting");
    assert_eq!(waits(&h).len(), 2, "waiting is said again");
    assert_eq!(
        hub.limit_try_again("glm-work").unwrap()["status"],
        "too_soon"
    );

    // A minute later, Try again again: the step runs and the run completes.
    h.clock.advance(MIN);
    assert_eq!(
        hub.limit_try_again("glm-work").unwrap()["status"],
        "next_task"
    );
    assert!(wf.resume_limits_wait(&id).unwrap());
    common::drive_to_end(&wf, &id);
    assert_eq!(wf.oldest_limits_wait_on("glm-work").unwrap(), None);
    assert_eq!(
        h.events_of("WORKFLOW.RUN.RESUMED").last().unwrap()["resumed_by"],
        "limits"
    );
}

#[test]
fn a_repair_turn_that_waits_for_limits_then_fails_ends_its_round_once_and_resumes_as_resumed() {
    let h = Harness::new();
    let wf = h.open();
    // An invalid document opens a repair round; its turn waits for the account, then goes on
    // and fails; the person resumes the run.
    h.agent.push_body(K::TriageDecision, json!({"bogus": true}));
    h.agent
        .push(K::TriageDecision, out_of_usage(Some(T0 + HOUR)));
    h.agent.push(
        K::TriageDecision,
        Scripted::Fail(PortError::fatal("the provider exited")),
    );
    let id = start(&wf);
    assert_eq!(status(&wf, &id)["status"], "waiting");
    let reasons = |h: &Harness| -> Vec<Value> {
        h.events_of("WORKFLOW.LIFECYCLE.STEP_RERUN")
            .into_iter()
            .map(|e| e["reason"].clone())
            .collect()
    };
    // The wait is neither the end of the round nor a run again.
    assert!(h.events_of("WORKFLOW.LIFECYCLE.REPAIR_ENDED").is_empty());
    assert_eq!(reasons(&h), vec![json!("repair")]);

    h.clock.set(T0 + HOUR + 1_000);
    assert_eq!(wf.limits_tick(&hub_says(true)).unwrap(), vec![id.clone()]);
    let _ = wf.drive(&id);
    assert_eq!(status(&wf, &id)["status"], "failed");
    assert_eq!(reasons(&h), vec![json!("repair")], "the same turn went on");
    let ended = h.events_of("WORKFLOW.LIFECYCLE.REPAIR_ENDED");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["outcome"], "failed");
    assert_eq!(ended[0]["repair_attempt"], 1);

    // The person resumes: that is a genuine run again.
    wf.workflow_resume(json!({"workflow_id": id}), "local:test")
        .unwrap();
    assert_eq!(reasons(&h), vec![json!("repair"), json!("resumed")]);
}
