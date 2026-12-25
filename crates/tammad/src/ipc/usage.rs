//! `provider.usage.*`: per-turn usage and equivalent-cost totals, read from the local event
//! store (`COST.TURN.RECORDED`). Read-only; records are summed as stored and never re-priced.
//!
//! | Method | Purpose |
//! |---|---|
//! | `provider.usage.totals` | Totals for a filter (project, run, account, role, time range), overall and per requested dimension (`run`, `role`, `agent`, `account`, `project`, `model`, `day`, `week`) |
//! | `provider.usage.turns` | The newest matching records (bounded), for drill-down |

use std::sync::{Arc, Mutex, OnceLock};

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::{ErrorCode, EventFilter, EventType, Seq};
use tamma_providers::turn_usage::{summarize, GroupBy, TotalsFilter, TurnUsageRecord};
use tamma_providers::widget_snapshot::{
    build_widget_snapshot, write_widget_snapshot_atomic, WidgetSnapshotV1,
};
use tamma_store::{EventQuery, Store};

use super::router::{params, ServerState};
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

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WidgetParams {
    #[serde(default)]
    pub refresh: bool,
}

const DAY_MS: i64 = 86_400_000;
const WEEK_MS: i64 = 7 * DAY_MS;

/// Builds a content-free [`WidgetSnapshotV1`] from live provider quotas + stored
/// 24h / 7-day usage totals, and atomically persists `<state_root>/widget-snapshot.v1.json`.
pub(crate) fn widget_snapshot(
    state: &ServerState,
    refresh: bool,
) -> Result<WidgetSnapshotV1, RpcError> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let raw_accounts: Vec<Value> = if let Some(hub) = state.providers.as_ref() {
        if refresh {
            hub.recheck_stale_without_model();
        }
        hub.quota_snapshot(None)
            .ok()
            .and_then(|v| v.get("accounts").and_then(Value::as_array).cloned())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let records = turn_records(&state.store)?;
    let today_filter = TotalsFilter {
        since_ms: Some(now_ms.saturating_sub(DAY_MS)),
        ..TotalsFilter::default()
    };
    let week_filter = TotalsFilter {
        since_ms: Some(now_ms.saturating_sub(WEEK_MS)),
        ..TotalsFilter::default()
    };
    let today = summarize(records.iter(), &today_filter, &[]);
    let week = summarize(records.iter(), &week_filter, &[]);

    let snapshot = build_widget_snapshot(&raw_accounts, &today.total, &week.total, now_ms);
    let _ = write_widget_snapshot_atomic(state.state_root.path(), &snapshot);
    Ok(snapshot)
}

/// Best-effort refresh of `<state_root>/widget-snapshot.v1.json` for OS widgets.
pub(crate) fn refresh_widget_snapshot_file(state: &ServerState) {
    let _ = widget_snapshot(state, false);
}

pub(crate) fn is_usage_method(method: &str) -> bool {
    matches!(method, "provider.usage.totals" | "provider.usage.turns")
}

/// Records read so far per store: the last event seq seen, the store's erase epoch, and the
/// parsed records. Each call reads only events appended since the previous call, so totals
/// never rescan history, unless an erase ran since: then records may be erased, and it starts
/// over.
type RecordCache = std::collections::HashMap<String, (Seq, u64, Arc<Vec<TurnUsageRecord>>)>;

fn record_cache() -> std::sync::MutexGuard<'static, RecordCache> {
    static CACHE: OnceLock<Mutex<RecordCache>> = OnceLock::new();
    CACHE
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

/// How many times a read starts over because an erase landed while it was reading.
const MAX_SHRED_RETRIES: usize = 8;

/// Every stored turn record, oldest first. Records that fail to parse are skipped.
pub(crate) fn turn_records(store: &Store) -> Result<Arc<Vec<TurnUsageRecord>>, RpcError> {
    for _ in 0..MAX_SHRED_RETRIES {
        if let Some(records) = turn_records_once(store)? {
            return Ok(records);
        }
    }
    // Erases kept landing mid-read: nothing read was cached.
    Err(RpcError::new(
        ErrorCode::Overloaded,
        "usage is being erased; try again in a moment",
    ))
}

/// One read of the records. `None` when an erase ran while reading: some pages were read
/// before it, so nothing is cached and the caller reads again.
fn turn_records_once(store: &Store) -> Result<Option<Arc<Vec<TurnUsageRecord>>>, RpcError> {
    let internal = |e: String| RpcError::new(ErrorCode::Internal, e);
    let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED)
        .expect("TURN_USAGE_RECORDED is a valid event type");
    let key = format!("{}|{}", store.store_id(), store.db_path().display());
    let epoch = store.shred_epoch();
    let head = store.head().map_err(|e| internal(e.to_string()))?;
    let cached = record_cache()
        .get(&key)
        // A head behind the cursor means the store was replaced; a new erase epoch means
        // records may have been erased: either way, start over.
        .filter(|(seq, at, _)| *seq <= head && *at == epoch)
        .map(|(seq, _, recs)| (*seq, recs.clone()));
    let (mut after, mut records) = match cached {
        Some((seq, recs)) if seq == head => return Ok(Some(recs)),
        Some((seq, recs)) => (seq, recs.as_ref().clone()),
        None => (Seq::ZERO, Vec::new()),
    };
    loop {
        let mut q = EventQuery::after(after);
        q.filter = EventFilter {
            types: vec![ty.clone()],
            tags: Vec::new(),
        };
        let page = store.read_page(&q).map_err(|e| internal(e.to_string()))?;
        records.extend(page.events.iter().filter_map(|e| {
            let mut r = serde_json::from_value::<TurnUsageRecord>(e.payload.clone()).ok()?;
            r.normalize_role();
            Some(r)
        }));
        if !page.has_more || page.next_after_seq <= after {
            after = page.next_after_seq.max(after);
            break;
        }
        after = page.next_after_seq;
    }
    if store.shred_epoch() != epoch {
        return Ok(None);
    }
    let records = Arc::new(records);
    record_cache().insert(key, (after.max(head), epoch, records.clone()));
    Ok(Some(records))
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
            let summary = summarize(records.iter(), &p.filter, &p.group_by);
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
                pricing_model: None,
                model_usage: Vec::new(),
                multi_model_single_total: false,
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
                single_request: false,
                session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
            }
        ))
    }

    #[test]
    fn an_interrupted_usage_reader_preserves_the_last_committed_total() {
        if !crate::test_support::isolated(|_| {}) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("t.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        let event = NewEvent::new(
            EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED).unwrap(),
            record("one", "reviewer", None, Some(12)),
        );
        store.append(AppendRequest::events(vec![event])).unwrap();
        let saved = turn_records(&store).unwrap();
        assert_eq!(saved.len(), 1);
        assert!(std::thread::spawn(|| {
            let _cache = record_cache();
            panic!("fixture reader stopped");
        })
        .join()
        .is_err());
        assert!(Arc::ptr_eq(&saved, &turn_records(&store).unwrap()));
    }

    #[test]
    fn an_erase_drops_the_projects_cached_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("t.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED).unwrap();
        store
            .append(AppendRequest::events(vec![NewEvent::new(
                ty,
                record("1", "implementer", Some("r1"), Some(100)),
            )]))
            .unwrap();
        assert_eq!(turn_records(&store).unwrap().len(), 1);
        store.shred_project("p1").unwrap();
        assert!(turn_records(&store).unwrap().is_empty());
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
        assert!(roles.iter().any(|r| r["key"] == "developer"));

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

        // New turns are picked up incrementally (only events after the cached seq are read).
        let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED).unwrap();
        store
            .append(AppendRequest::events(vec![NewEvent::new(
                ty,
                record("4", "reviewer", Some("r1"), Some(10)),
            )]))
            .unwrap();
        let again = call(
            &store,
            None,
            "provider.usage.totals",
            Some(json!({"run_id": "r1"})),
        )
        .unwrap();
        assert_eq!(again["total"]["turns"], 3);
        assert_eq!(turn_records(&store).unwrap().len(), 4);
    }

    #[test]
    fn legacy_usage_records_merge_with_new_owner_roles_in_totals_and_turns() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("t.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        let ty = EventType::parse(tamma_providers::events::TURN_USAGE_RECORDED).unwrap();
        let mut legacy = record("old-design", "developer", Some("r1"), Some(1_000));
        legacy["work_role"] = json!("architect");
        legacy["routing_role"] = json!("planner");
        let fresh = record("new-design", "architect", Some("r1"), Some(2_000));
        store
            .append(AppendRequest::events(vec![
                NewEvent::new(ty.clone(), legacy),
                NewEvent::new(ty, fresh),
            ]))
            .unwrap();

        let totals = call(
            &store,
            None,
            "provider.usage.totals",
            Some(json!({"run_id": "r1", "group_by": ["role"]})),
        )
        .unwrap();
        let roles = totals["groups"]["role"].as_array().unwrap();
        assert_eq!(roles.len(), 1, "{roles:?}");
        assert_eq!(roles[0]["key"], "architect");
        assert_eq!(roles[0]["turns"], 2);
        assert_eq!(roles[0]["tokens"]["input"], 3_000);

        let arch_turns = call(
            &store,
            None,
            "provider.usage.turns",
            Some(json!({"role": "architect"})),
        )
        .unwrap();
        assert_eq!(arch_turns["total_matching"], 2, "{arch_turns}");
        assert!(arch_turns["turns"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["role"] == "architect"));
        let dev_turns = call(
            &store,
            None,
            "provider.usage.turns",
            Some(json!({"role": "developer"})),
        )
        .unwrap();
        assert_eq!(dev_turns["total_matching"], 0, "{dev_turns}");
    }
}
