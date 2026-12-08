//! Workflow forks as Jev Choices (#204): allowed steps only, abstract state only, fallback to
//! the rule's step, and an id-only audit.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_connectors::{http::HttpResponse, testing::Scripted, vault::Secret};
use tamma_decide::decision::{
    decide_fork, DeciderKind, DecisionCounts, DecisionKind, ForkAsk, ForkFacts, ForkSource,
    JevDecider, WorkflowFork, DECISION_MADE_EVENT,
};
use tamma_decide::{
    choice_confidence, DecisionSettings, FailureClass, JevEngine, NotificationClass, StageKind,
    MODEL, NONE_FITS_QUESTION,
};

const RUN: &str = "wf-0192b6e4-run";
const PROJECT: &str = "proj-7f3a";

fn response(choice: &str, probs: Value, p: f64, escalate: bool) -> Value {
    let n = probs.as_object().map_or(0, |o| o.len());
    let (p_proc, p_esc) = if escalate { (0.1, 0.9) } else { (0.9, 0.1) };
    json!({
        "model": MODEL,
        "usage": {"input_tokens": 42},
        "answers": {
            "escalate": {
                "type": "choice",
                "choice": if escalate { "escalate" } else { "proceed" },
                "confidence": choice_confidence(0.9, 2).unwrap(),
                "probabilities": {"proceed": p_proc, "escalate": p_esc}
            },
            "choice": {
                "type": "choice",
                "choice": choice,
                "confidence": choice_confidence(p, n).unwrap_or(1.0),
                "probabilities": probs
            }
        }
    })
}

fn wire_with(body: Option<Value>) -> Arc<Scripted> {
    let wire = Arc::new(Scripted::new());
    if let Some(body) = body {
        wire.on("POST", "/systemone", HttpResponse::json(200, &body));
    }
    wire
}

fn jev(wire: Arc<Scripted>, acting: bool) -> Arc<JevDecider> {
    let engine = Arc::new(
        JevEngine::gated(
            true,
            Some(Secret::new("ts_test_fake_key_9942").unwrap()),
            wire,
        )
        .unwrap(),
    );
    let settings = DecisionSettings {
        consent: true,
        consent_version: tamma_decide::CONSENT_VERSION,
        act_enabled: acting,
        ..Default::default()
    };
    Arc::new(JevDecider::with_policy(engine, &settings, true))
}

fn recovery(allowed: &[&str], rule: &str) -> ForkAsk {
    ForkAsk::new(WorkflowFork::FailureRecovery, allowed, rule)
        .unwrap()
        .with_stage(Some(StageKind::Implement))
        .with_facts(ForkFacts {
            used: 1,
            cap: 2,
            failure_class: Some(FailureClass::Network),
            retryable: Some(true),
            ..ForkFacts::new(WorkflowFork::FailureRecovery)
        })
        .with_counts(DecisionCounts {
            attempts: 1,
            ..Default::default()
        })
}

fn body(wire: &Scripted) -> Value {
    let reqs = wire.requests();
    assert_eq!(reqs.len(), 1, "exactly one Jev call");
    serde_json::from_slice(reqs[0].body.as_ref().unwrap()).unwrap()
}

#[test]
fn jev_picks_an_allowed_step_from_abstract_state_only() {
    let wire = wire_with(Some(response(
        "retry",
        json!({"retry": 0.9, "repair": 0.05, "ask_person": 0.05}),
        0.9,
        false,
    )));
    let ask = recovery(&["retry", "repair", "ask_person"], "repair");
    let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire.clone(), true));
    assert_eq!(out.choice, "retry");
    assert_eq!(out.source, ForkSource::Jev);
    assert!(out.changed());
    assert_eq!(out.decision.decider, DeciderKind::FastDecisions);

    let sent = body(&wire);
    let state = &sent["state"];
    assert_eq!(state["kind"], "module");
    assert_eq!(state["decision_kind"], "failure_recovery");
    assert_eq!(state["fork"]["fork"], "failure_recovery");
    assert_eq!(state["fork"]["failure_class"], "network");
    assert_eq!(state["option_count"], 3);
    // Only the allowed steps are offered.
    let offered: Vec<_> = sent["questions"]["choice"]["criteria"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(offered, ["ask_person", "repair", "retry"]);
    // Ids of the run never cross the wire.
    let text = sent.to_string();
    assert!(!text.contains(RUN) && !text.contains(PROJECT), "{text}");
}

#[test]
fn the_audit_records_the_fork_by_id_only() {
    let wire = wire_with(Some(response(
        "retry",
        json!({"retry": 0.9, "repair": 0.1}),
        0.9,
        false,
    )));
    let out = decide_fork(
        &recovery(&["retry", "repair"], "repair"),
        PROJECT,
        RUN,
        50,
        jev(wire, true),
    );
    assert_eq!(out.audit.event_type, DECISION_MADE_EVENT);
    assert_eq!(out.audit.kind, DecisionKind::FailureRecovery);
    let payload = out.audit.to_payload();
    assert_eq!(payload["actionId"], "workflow.fork.failure_recovery");
    assert_eq!(payload["choice"], "retry");
    assert_eq!(payload["runId"], RUN);
    assert_eq!(payload["projectId"], PROJECT);
    let keys: Vec<_> = payload.as_object().unwrap().keys().cloned().collect();
    for key in &keys {
        assert!(
            [
                "auditId",
                "runId",
                "projectId",
                "decisionKind",
                "actionId",
                "actionLabel",
                "level",
                "dial",
                "outcome",
                "escalate",
                "reasonCode",
                "reason",
                "decider",
                "count",
                "choice",
            ]
            .contains(&key.as_str()),
            "unexpected audit field {key}"
        );
    }
    let receipt = out.receipt();
    assert_eq!(receipt["fork"], "failure_recovery");
    assert_eq!(receipt["choice"], "retry");
    assert_eq!(receipt["rule"], "repair");
    assert_eq!(receipt["source"], "jev");
    assert_eq!(receipt["auditId"], out.audit.audit_id);
}

#[test]
fn a_step_the_caps_removed_falls_back_to_the_rule() {
    // The retry cap is spent: retry is not offered, and Jev naming it changes nothing.
    let wire = wire_with(Some(response(
        "retry",
        json!({"retry": 0.9, "repair": 0.1}),
        0.9,
        false,
    )));
    let out = decide_fork(
        &recovery(&["repair", "ask_person"], "repair"),
        PROJECT,
        RUN,
        50,
        jev(wire.clone(), true),
    );
    assert_eq!(out.choice, "repair");
    assert_eq!(out.source, ForkSource::Rule);
    assert_eq!(out.decision.decider, DeciderKind::Rules);
    let offered = body(&wire)["questions"]["choice"]["criteria"].clone();
    assert!(offered.get("retry").is_none());
}

#[test]
fn timeout_unavailable_low_confidence_and_bad_responses_keep_the_rule() {
    let ask = recovery(&["retry", "repair", "ask_person"], "repair");
    let low = response(
        "retry",
        json!({"retry": 0.36, "repair": 0.34, "ask_person": 0.3}),
        0.36,
        false,
    );
    let mut bad = response(
        "retry",
        json!({"retry": 0.9, "repair": 0.05, "ask_person": 0.05}),
        0.9,
        false,
    );
    bad["answers"]["choice"]["confidence"] = json!(0.2);
    let cases: Vec<(&str, Arc<Scripted>)> = vec![
        ("offline", wire_with(None)),
        ("low confidence", wire_with(Some(low))),
        ("failed response check", wire_with(Some(bad))),
        ("server error", {
            let w = Arc::new(Scripted::new());
            w.on("POST", "/systemone", HttpResponse::new(500, "boom"));
            w
        }),
    ];
    for (case, wire) in cases {
        let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire, true));
        assert_eq!(out.choice, "repair", "{case}");
        assert_eq!(out.source, ForkSource::Rule, "{case}");
        assert_eq!(out.decision.decider, DeciderKind::Rules, "{case}");
    }
}

#[test]
fn jev_cannot_loosen_a_rule_that_asks_a_person() {
    let wire = wire_with(Some(response(
        "once_more",
        json!({"once_more": 0.9, "stop_and_ask": 0.1}),
        0.9,
        false,
    )));
    let ask = ForkAsk::new(
        WorkflowFork::VerifyRepair,
        &["once_more", "stop_and_ask"],
        "stop_and_ask",
    )
    .unwrap();
    let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire, true));
    assert_eq!(out.choice, "stop_and_ask");
    assert_eq!(out.source, ForkSource::Rule);
}

#[test]
fn none_fits_asks_a_person_only_where_that_is_an_allowed_step() {
    let mut none_fits = response(
        "once_more",
        json!({"once_more": 0.9, "stop_and_ask": 0.1}),
        0.9,
        false,
    );
    none_fits["answers"][NONE_FITS_QUESTION] = json!({"type": "noul", "noul": 0.95});
    let ask = ForkAsk::new(
        WorkflowFork::VerifyRepair,
        &["once_more", "stop_and_ask"],
        "once_more",
    )
    .unwrap();
    let out = decide_fork(
        &ask,
        PROJECT,
        RUN,
        50,
        jev(wire_with(Some(none_fits.clone())), true),
    );
    assert_eq!(out.choice, "stop_and_ask");
    assert_eq!(out.source, ForkSource::JevAskedPerson);
    let payload = out.audit.to_payload();
    assert_eq!(payload["outcome"], "escalate");
    assert_eq!(payload["choice"], "stop_and_ask");

    // Notifications have no "ask a person" step: the rule's level stays.
    let mut quiet = none_fits;
    quiet["answers"]["choice"] = json!({"type": "choice", "choice": "quiet",
        "confidence": choice_confidence(0.9, 2).unwrap(), "probabilities": {"quiet": 0.9, "normal": 0.1}});
    let ask = ForkAsk::new(WorkflowFork::Notification, &["quiet", "normal"], "normal")
        .unwrap()
        .with_facts(ForkFacts {
            notification_class: Some(NotificationClass::Finished),
            ..ForkFacts::new(WorkflowFork::Notification)
        });
    let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire_with(Some(quiet)), true));
    assert_eq!(out.choice, "normal");
    // Jev settled it (no older path asks again), and the audit says the step taken.
    assert_eq!(out.source, ForkSource::JevKeptRule);
    let payload = out.audit.to_payload();
    assert_eq!(payload["outcome"], "proceed");
    assert_eq!(payload["escalate"], false);
    assert_eq!(payload["choice"], "normal");
    assert_eq!(out.receipt()["source"], "jev_kept_rule");
}

#[test]
fn jev_choosing_the_rules_own_step_still_settles_the_fork() {
    let wire = wire_with(Some(response(
        "repair",
        json!({"retry": 0.05, "repair": 0.9, "ask_person": 0.05}),
        0.9,
        false,
    )));
    let ask = recovery(&["retry", "repair", "ask_person"], "repair");
    let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire, true));
    assert_eq!(out.choice, "repair");
    assert_eq!(out.source, ForkSource::Jev);
    assert!(!out.changed());
    assert_eq!(out.decision.decider, DeciderKind::FastDecisions);
    assert_eq!(out.receipt()["source"], "jev");
}

#[test]
fn one_allowed_step_or_acting_off_never_calls_jev() {
    let wire = wire_with(Some(response(
        "stop_and_ask",
        json!({"stop_and_ask": 1.0}),
        1.0,
        false,
    )));
    let only = ForkAsk::new(
        WorkflowFork::VerifyRepair,
        &["stop_and_ask"],
        "stop_and_ask",
    )
    .unwrap();
    let out = decide_fork(&only, PROJECT, RUN, 50, jev(wire.clone(), true));
    assert_eq!(out.choice, "stop_and_ask");
    assert_eq!(out.source, ForkSource::Rule);
    assert!(wire.requests().is_empty());

    let ask = recovery(&["retry", "repair"], "repair");
    let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire.clone(), false));
    assert_eq!(out.choice, "repair");
    assert!(wire.requests().is_empty());
}

#[test]
fn every_fork_sends_its_own_kind_and_allowed_steps() {
    for fork in WorkflowFork::ALL {
        let steps = fork.choices();
        let ask = ForkAsk::new(fork, steps, steps[0]).unwrap();
        let probs: serde_json::Map<String, Value> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    (*s).to_owned(),
                    json!(if i == 1 {
                        0.9
                    } else {
                        0.1 / (steps.len() - 1) as f64
                    }),
                )
            })
            .collect();
        let wire = wire_with(Some(response(steps[1], Value::Object(probs), 0.9, false)));
        let out = decide_fork(&ask, PROJECT, RUN, 50, jev(wire.clone(), true));
        let sent = body(&wire);
        assert_eq!(sent["state"]["decision_kind"], fork.kind().as_str());
        assert_eq!(sent["state"]["fork"]["fork"], fork.as_str());
        assert_eq!(
            sent["questions"]["choice"]["criteria"]
                .as_object()
                .unwrap()
                .len(),
            steps.len()
        );
        // Jev's second step is taken unless it asks a person and the rule does not (the
        // module lets Jev tighten), which is still an allowed step.
        assert_eq!(out.choice, steps[1], "{}", fork.as_str());
    }
}
