//! `provider.usage.*`: per-turn usage and equivalent-cost totals, read from the local event
//! store (`COST.TURN.RECORDED`). Read-only; records are summed as stored and never re-priced.
//!
//! | Method | Purpose |
//! |---|---|
//! | `provider.usage.totals` | Totals for a filter (project, run, account, role, time range), overall and per requested dimension (`run`, `role`, `agent`, `account`, `project`, `model`, `day`, `week`) |
//! | `provider.usage.turns` | The newest matching records (bounded), for drill-down |

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::{ErrorCode, EventFilter, EventType, Seq};
use tamma_providers::turn_usage::{summarize, GroupBy, TotalsFilter, TurnUsageRecord};
use tamma_store::{EventQuery, Store};

use super::router::params;
use super::rpc::RpcError;

/// Most records returned by `provider.usage.turns`.
const MAX_TURNS_PAGE: usize = 500;

// No `deny_unknown_fields`: serde does not support it together with `flatten`.
#[derive(Debug, Deserialize)]
struct TotalsParams {
    #[serde(flatten)]
    filter: TotalsFilter,
    #[serde(default)]
    group_by: Vec<GroupBy>,
}

#[derive(Debug, Deserialize)]
struct TurnsParams {
    #[serde(flatten)]
    filter: TotalsFilter,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) fn is_usage_method(method: &str) -> bool {
    matches!(method, "provider.usage.totals" | "provider.usage.turns")
}

/// Every stored turn record, oldest first. Records that fail to parse are skipped.
pub(crate) fn turn_records(store: &Store) -> Result<Vec<TurnUsageRecord>, RpcError> {
    let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED)
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    let mut out = Vec::new();
    let mut after = Seq::ZERO;
    loop {
        let mut q = EventQuery::after(after);
        q.filter = EventFilter {
            types: vec![ty.clone()],
            tags: Vec::new(),
        };
        let page = store
            .read_page(&q)
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        out.extend(
            page.events
                .iter()
                .filter_map(|e| serde_json::from_value::<TurnUsageRecord>(e.payload.clone()).ok()),
        );
        if !page.has_more || page.next_after_seq <= after {
            break;
        }
        after = page.next_after_seq;
    }
    Ok(out)
}

pub(crate) fn call(
    store: &Store,
    pricing_version: Option<String>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "provider.usage.totals" => {
            let p: TotalsParams = params(raw)?;
            let records = turn_records(store)?;
            let summary = summarize(&records, &p.filter, &p.group_by);
            Ok(json!({
                "price_table_version": pricing_version,
                "total": summary.total,
                "groups": summary.groups,
            }))
        }
        "provider.usage.turns" => {
            let p: TurnsParams = params(raw)?;
            let limit = p.limit.unwrap_or(100).clamp(1, MAX_TURNS_PAGE);
            let records = turn_records(store)?;
            let matching: Vec<&TurnUsageRecord> =
                records.iter().filter(|r| p.filter.matches(r)).collect();
            let start = matching.len().saturating_sub(limit);
            Ok(json!({
                "turns": &matching[start..],
                "total_matching": matching.len(),
            }))
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_core::NewEvent;
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TokenCount, TurnFacts, TurnTokens, UsageSource,
    };
    use tamma_store::{AppendRequest, StoreConfig};

    fn record(id: &str, role: &str, run: Option<&str>, input: Option<u64>) -> Value {
        json!(price_turn(
            &Pricing::shipped(),
            TurnFacts {
                turn_id: id.into(),
                at_ms: 1_795_910_399_000,
                project_id: Some("p1".into()),
                run_id: run.map(str::to_owned),
                role: role.into(),
                agent_id: "a".into(),
                account_id: "claude-work".into(),
                provider: "claude".into(),
                billing: "subscription".into(),
                model: "claude-sonnet-4-5".into(),
                model_source: ModelSource::Reported,
                tokens: TurnTokens {
                    input: TokenCount(input),
                    output: TokenCount::reported(10),
                    cache_read: TokenCount::reported(0),
                    cache_write: TokenCount::reported(0),
                    reasoning: TokenCount::NOT_REPORTED,
                },
                usage_source: UsageSource::Turn,
                duration_ms: Some(5),
                provider_reported_cost_micros: None,
            }
        ))
    }

    #[test]
    fn totals_and_turns_read_the_stored_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("t.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED).unwrap();
        let events = vec![
            NewEvent::new(
                ty.clone(),
                record("1", "orchestrator", Some("r1"), Some(1_000)),
            ),
            NewEvent::new(
                ty.clone(),
                record("2", "implementer", Some("r1"), Some(5_000)),
            ),
            NewEvent::new(ty.clone(), record("3", "implementer", Some("r2"), None)),
            NewEvent::new(ty, json!({"garbage": true})),
        ];
        store.append(AppendRequest::events(events)).unwrap();

        let v = call(
            &store,
            Some("v".into()),
            "provider.usage.totals",
            Some(json!({"run_id": "r1", "group_by": ["role"]})),
        )
        .unwrap();
        assert_eq!(v["total"]["turns"], 2);
        assert_eq!(v["total"]["tokens"]["input"], 6_000);
        let roles = v["groups"]["role"].as_array().unwrap();
        assert_eq!(roles.len(), 2);
        assert!(roles.iter().any(|r| r["key"] == "orchestrator"));

        let all = call(&store, None, "provider.usage.totals", Some(json!({}))).unwrap();
        assert_eq!(all["total"]["turns"], 3);
        assert_eq!(all["total"]["tokens"]["input_not_reported"], 1);

        let t = call(
            &store,
            None,
            "provider.usage.turns",
            Some(json!({"limit": 1})),
        )
        .unwrap();
        assert_eq!(t["total_matching"], 3);
        assert_eq!(t["turns"][0]["turn_id"], "3");
        assert_eq!(t["turns"][0]["tokens"]["input"], "not_reported");

        assert!(call(
            &store,
            None,
            "provider.usage.totals",
            Some(json!({"group_by": ["nonsense"]}))
        )
        .is_err());
    }
}
