use super::*;
use crate::drivers::agy_updates::{HintSource, Listed};

#[test]
fn update_status_distinguishes_an_unread_hint_from_a_completed_empty_lookup() {
    for (listed, read, latest, source, newer) in [
        (None, false, None, None, false),
        (Some(None), true, None, None, false),
        (
            Some(Some(Listed {
                version: "1.9.9".into(),
                source: HintSource::Changelog,
            })),
            true,
            Some("1.9.9"),
            Some("changelog"),
            false,
        ),
        (
            Some(Some(Listed {
                version: "1.10.1".into(),
                source: HintSource::Updater,
            })),
            true,
            Some("1.10.1"),
            Some("updater"),
            true,
        ),
    ] {
        let view = ProviderHub::agy_hint_json(Some("1.10.0".into()), listed);
        assert_eq!(
            view,
            json!({"installed":"1.10.0","hint_read":read,"latest_listed":latest,"listed_source":source,"newer_listed":newer})
        );
    }
}

#[test]
fn suspended_routes_explain_each_exclusion_and_only_watch_accounts_that_can_recover() {
    use Exclusion::*;
    let exclusions = vec![
        UnknownInstance,
        Removed,
        Disabled,
        SignOutPending,
        AuthRequired,
        UnknownDriver,
        RoleDenied {
            role: "reviewer".into(),
        },
        ModelNotServed,
        TierIncompatible {
            required: None,
            actual: Some("large".into()),
        },
        QuotaExhausted {
            window: Some("daily".into()),
            resets_at_ms: Some(4000),
        },
        OverThreshold {
            used_pct: 96.,
            threshold_pct: 95.,
        },
        CircuitOpen { until_ms: 8000 },
        BudgetDenied {
            detail: "limit".into(),
        },
        ActiveSubscriptionHasQuota {
            vendor: "fixture".into(),
        },
        RestrictionsUnenforced,
        CannotRun {
            code: "fixture".into(),
        },
    ];
    let mut watched = Vec::new();
    let decisions = exclusions
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            let id = format!("account-{i}");
            let next = match &e {
                QuotaExhausted { resets_at_ms, .. } => *resets_at_ms,
                CircuitOpen { until_ms } => Some(*until_ms),
                _ => None,
            };
            if next.is_some() {
                watched.push(id.clone());
            }
            CandidateDecision {
                instance_id: id,
                model: "m".into(),
                position: i,
                tier: None,
                eligible: false,
                exclusions: vec![e],
                next_eligible_at_ms: next,
                recovery_trial: false,
            }
        })
        .collect::<Vec<_>>();
    let suspended = suspension("all_candidates_unavailable", "team", &decisions, None, 100);
    assert_eq!(suspended.waiting_on, watched);
    assert_eq!(suspended.next_eligible_at_ms, Some(4000));
    for row in &decisions {
        let detail = match &row.exclusions[0] {
            UnknownInstance => "unknown_instance",
            Removed => "removed",
            Disabled => "disabled",
            SignOutPending => "sign_out_pending",
            AuthRequired => "auth_required",
            UnknownDriver => "unknown_driver",
            RoleDenied { .. } => "denied for `reviewer`",
            ModelNotServed => "model_not_served",
            TierIncompatible { .. } => "outside compatible tier (untiered)",
            QuotaExhausted { .. } => "quota exhausted (daily)",
            OverThreshold { .. } => "96% used",
            CircuitOpen { .. } => "cooling down until",
            BudgetDenied { .. } => "budget veto: limit",
            ActiveSubscriptionHasQuota { .. } => "the active fixture subscription",
            RestrictionsUnenforced => "cannot enforce",
            CannotRun { .. } => "cannot_run",
        };
        assert!(
            suspended
                .detail
                .contains(&format!("{} / m: {detail}", row.instance_id)),
            "{detail}"
        );
    }
}

#[test]
fn old_roleless_orders_publish_the_inherited_rankings_once() {
    let entry = json!([{"instance_id":"work","model":"fixture"}]);
    let mut chains: ChainConfig = serde_json::from_value(json!({
        "revision":4, "tiers":{}, "chains":{
            "global":{"id":"global","scope":{},"entries":entry},
            "local":{"id":"local","scope":{"project":"sample"},"entries":entry}
        }
    }))
    .unwrap();
    let events = ProviderHub::set_up_roles(&mut chains);
    let (notice, updates) = events.split_last().unwrap();
    assert_eq!(notice.event_type, ev::ROLES_SET_UP);
    assert_eq!(notice.payload["revision"], 5);
    assert_eq!(notice.payload["unusedProjectOrders"], json!(["sample"]));
    assert_eq!(notice.payload["chains"], updates.len());
    assert!(!updates.is_empty());
    for update in updates {
        assert_eq!(update.event_type, ev::CHAIN_UPDATED);
        let chain = &update.payload["chain"];
        let req: RoutingRequest =
            serde_json::from_value(json!({"role":chain["scope"]["role"],"project":"sample"}))
                .unwrap();
        let resolved = chains.resolve(&req).unwrap();
        assert_eq!(resolved.id, update.payload["chainId"].as_str().unwrap());
        assert_eq!(
            serde_json::to_value(&resolved.entries).unwrap(),
            chain["entries"]
        );
        assert_eq!(resolved.entries[0].model, "fixture");
    }
    let mut persisted: ChainConfig =
        serde_json::from_value(serde_json::to_value(chains).unwrap()).unwrap();
    assert_eq!(persisted.roles_setup_unused_projects, ["sample"]);
    assert!(ProviderHub::set_up_roles(&mut persisted).is_empty());
    assert_eq!(persisted.revision, 5);
}
