//! What budget admission and the reset-credit dispatcher see after a ledger change.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_providers::cost::{Attribution, CostLedger, HoldState, Period, Price, PriceBook};
use tamma_providers::credits::{CreditLedger, Redemption, RedemptionStatus};

#[test]
fn invalid_prices_leave_the_previous_turn_estimate_in_effect() {
    let mut ledger = CostLedger::default();
    let book = |version: &str, rates: [i64; 3]| PriceBook {
        version: version.into(),
        models: [(
            "fixture".into(),
            Price {
                input_per_mtok: rates[0],
                output_per_mtok: rates[1],
                cached_input_per_mtok: rates[2],
            },
        )]
        .into(),
    };
    ledger
        .set_price_book(book("first", [1_000_000, 2_000_000, 0]))
        .unwrap();
    for (v, rates) in [
        ("", [1, 1, 1]),
        ("next", [-1, 1, 1]),
        ("next", [1, -1, 1]),
        ("next", [1, 1, -1]),
    ] {
        assert!(ledger.set_price_book(book(v, rates)).is_err());
        assert_eq!(ledger.estimate("fixture", 20, Some(2)), Some(24));
        assert_eq!(ledger.estimate("absent", 20, Some(2)), None);
        assert_eq!(ledger.estimate("fixture", 20, None), None);
    }
}

#[test]
fn uncertain_holds_still_count_toward_this_projects_monthly_limit() {
    let mut ledger = CostLedger::default();
    let job = Attribution {
        attempt_id: "attempt",
        instance_id: "work",
        workflow_id: "flow",
        project_id: Some("project"),
    };
    ledger
        .set_budget("project:project", Period::Monthly, Some(10), None, "USD")
        .unwrap();
    ledger.reserve(&job, Some(10), 0).unwrap();
    ledger.mark_uncertain("attempt");
    let mut saved: CostLedger =
        serde_json::from_value(serde_json::to_value(ledger).unwrap()).unwrap();
    assert_eq!(saved.reservations["attempt"].state, HoldState::Uncertain);
    assert!(saved.project_month_over_limit("project", 0));
    assert!(!saved.project_month_over_limit("unrelated", 0));
    assert!(!saved.project_month_over_limit("project", 32 * 86_400_000));
    saved.release("attempt");
    assert!(!saved.project_month_over_limit("project", 0));
}

#[test]
fn redemption_state_controls_redispatch_even_after_restart() {
    use RedemptionStatus::*;
    for status in [
        Reset,
        AlreadyRedeemed,
        Uncertain,
        NothingToReset,
        NoCredit,
        NotApplied,
    ] {
        let blocks = match status {
            Reset | AlreadyRedeemed | Uncertain => true,
            NothingToReset | NoCredit | NotApplied => false,
        };
        for dispatched in [false, true] {
            let mut ledger = CreditLedger::default();
            ledger.insert(Redemption {
                command_id: "command".into(),
                instance_id: "Work".into(),
                credit_id: "credit".into(),
                window_id: None,
                credential_generation: 1,
                status,
                dispatched,
                requested_at_ms: 1,
                resolved_at_ms: None,
                detail: None,
            });
            let restored: CreditLedger =
                serde_json::from_value(serde_json::to_value(ledger).unwrap()).unwrap();
            assert_eq!(
                restored.blocking("work", "credit").is_some(),
                blocks && dispatched
            );
            assert!(restored.blocking("other", "credit").is_none());
            assert!(restored.blocking("work", "other").is_none());
            for listed in [false, true] {
                let mut ledger = restored.clone();
                let ids = if listed {
                    vec!["credit".into()]
                } else {
                    vec![]
                };
                let changed = ledger.reconcile("WORK", &ids, 9);
                assert_eq!(changed.contains(&"command".into()), status == Uncertain);
                let after = ledger.get("command").unwrap();
                let expected = if status != Uncertain {
                    status
                } else if listed {
                    NotApplied
                } else if dispatched {
                    Reset
                } else {
                    AlreadyRedeemed
                };
                assert_eq!(after.status, expected);
                assert_eq!(after.resolved_at_ms, (status == Uncertain).then_some(9));
                assert!(ledger.reconcile("work", &ids, 10).is_empty());
            }
        }
    }
}
