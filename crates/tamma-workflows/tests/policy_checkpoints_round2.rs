//! The local policies also read checkpoints written before optional outcome details existed.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use tamma_workflows::devruns::{coding, debug, DevBackend, Kind, LocalBackend as DevPolicy};
use tamma_workflows::requirements::{
    policy, LocalBackend as RequirementsPolicy, RequirementsBackend,
};

fn terminal_token(mut saved: Value, stage: &str, detail: bool) -> String {
    saved["stage"] = json!(stage);
    let fields = saved.as_object_mut().unwrap();
    for (field, value) in [
        ("reason_code", "review_required"),
        ("last_stage", "review"),
        ("message", "Review the invoices"),
    ] {
        if detail {
            fields.insert(field.into(), json!(value));
        } else {
            fields.remove(field);
        }
    }
    saved.to_string()
}

#[test]
fn late_answers_to_ended_local_runs_replay_the_stored_outcome_including_legacy_defaults() {
    for (stage, detail, expected) in [
        (
            "halt",
            false,
            json!({"kind":"halt","code":"halted","message":"halted"}),
        ),
        (
            "halt",
            true,
            json!({"kind":"halt","code":"review_required","message":"Review the invoices"}),
        ),
        (
            "escalate",
            false,
            json!({"kind":"escalate","stage_id":"done","reason_code":"escalated","message":"escalated"}),
        ),
        (
            "escalate",
            true,
            json!({"kind":"escalate","stage_id":"review","reason_code":"review_required","message":"Review the invoices"}),
        ),
    ] {
        let initial = serde_json::to_value(policy::State::initial(1, 60)).unwrap();
        let token = terminal_token(initial, stage, detail);
        let req = RequirementsPolicy::default()
            .respond("req-1", &token, "old-question", "proceed", None, 0)
            .unwrap();
        assert!(req.decision.is_terminal());
        assert_eq!(serde_json::to_value(req.decision).unwrap(), expected);
        for kind in [Kind::Debug, Kind::Coding] {
            let initial = match kind {
                Kind::Debug => serde_json::to_value(debug::State::initial(60)),
                Kind::Coding => serde_json::to_value(coding::State::initial(&[], 60)),
            }
            .unwrap();
            let token = terminal_token(initial, stage, detail);
            let dev = DevPolicy {
                kind,
                wait_secs: 60,
                review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
            }
            .respond(&token, "old-question", "proceed", None, Some("person"), 0)
            .unwrap();
            assert!(dev.decision.is_terminal());
            assert_eq!(
                serde_json::to_value(dev.decision).unwrap(),
                expected,
                "{kind:?}"
            );
        }
    }
}
