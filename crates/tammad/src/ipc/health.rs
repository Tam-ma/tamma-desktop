//! D2-6 JSON-RPC methods: `daemon.telemetry`, `daemon.health.check` and `daemon.heal`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::router::ServerState;
use super::rpc::RpcError;
use crate::telemetry::{process_memory, HealRequest, HealthInputs};

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "daemon.telemetry" | "daemon.health.check" | "daemon.heal"
    )
}

#[derive(Debug, Default, Deserialize)]
struct CheckParams {
    #[serde(default)]
    deep: bool,
    /// Report only: an unhealthy answer is not recorded as `DAEMON.HEALTH.DEGRADED`. For a
    /// client that polls (Desktop's approvals-not-saved warning, #590), so a lasting finding
    /// does not add an event on every round, nor compete with the store writer's retries.
    #[serde(default)]
    quiet: bool,
}

fn parse<T: for<'de> Deserialize<'de> + Default>(raw: Option<Value>) -> Result<T, RpcError> {
    match raw {
        None | Some(Value::Null) => Ok(T::default()),
        Some(v) => serde_json::from_value(v)
            .map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string())),
    }
}

fn telemetry(state: &ServerState) -> Result<Value, String> {
    let store = state.store.telemetry().map_err(|e| e.to_string())?;
    let terminals = state.pty.list();
    let running = terminals.iter().filter(|t| t.exit.is_none()).count();
    let (leases, outbox) = match &state.native {
        Some(n) => (
            serde_json::to_value(n.counts()).unwrap_or(Value::Null),
            json!({"backlog": n.outbox_len()}),
        ),
        None => (Value::Null, json!({"backlog": 0, "available": false})),
    };
    Ok(json!({
        "pid": std::process::id(),
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_ms": u64::try_from(state.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "store": store,
        "ipc": {"clients": state.connections.load(Ordering::SeqCst)},
        "pty": {"total": terminals.len(), "running": running},
        "leases": leases,
        "outbox": outbox,
        "memory": process_memory(),
        "health": state.health.summary(),
        "at": tamma_core::now_rfc3339(),
    }))
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let state = state.clone();
    let method = method.to_owned();
    let task = match method.as_str() {
        "daemon.telemetry" => tokio::task::spawn_blocking(move || telemetry(&state)),
        "daemon.health.check" => {
            let p: CheckParams = parse(raw)?;
            tokio::task::spawn_blocking(move || {
                let inputs = HealthInputs {
                    store: &state.store,
                    native: state.native.as_deref(),
                    context: state.context.as_deref(),
                };
                let mut findings = state.health.check(&inputs, p.deep)?;
                findings.extend(records_pending(state.turns.store_pending()));
                findings.extend(journal_unavailable(state.turns.journal_trouble()));
                // Low free space on Tamma's, a project's or the build disk: the Free space flow.
                findings.extend(state.storage.low_space_finding());
                let healthy = findings.is_empty();
                if !healthy && !p.quiet {
                    super::record_event(
                        &state.store,
                        "DAEMON.HEALTH.DEGRADED",
                        json!({"trigger": "check", "findings": findings}),
                        &[],
                    );
                }
                Ok(json!({"healthy": healthy, "findings": findings, "deep": p.deep}))
            })
        }
        _ => {
            let req: HealRequest = parse(raw)?;
            tokio::task::spawn_blocking(move || {
                let inputs = HealthInputs {
                    store: &state.store,
                    native: state.native.as_deref(),
                    context: state.context.as_deref(),
                };
                state.health.heal(&inputs, &req, "rpc")
            })
        }
    };
    match task.await {
        Ok(r) => r.map_err(|e| RpcError::new(ErrorCode::Internal, e)),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "health task failed")),
    }
}

/// Answered approvals whose records the store has not taken yet: the turns' writer keeps them
/// and tries again, and the health check reports them until they are written.
fn records_pending(waiting: usize) -> Option<crate::telemetry::Finding> {
    (waiting > 0).then(|| crate::telemetry::Finding {
        code: "APPROVAL_RECORDS_PENDING",
        detail: format!("{waiting} approval records wait to be written to the store"),
        healable: false,
        action: None,
    })
}

/// The approval journal could not be opened, written or tidied: answered approvals are
/// still answered and stored, but a process kill could lose one. It stays until a restart.
fn journal_unavailable(trouble: Option<String>) -> Option<crate::telemetry::Finding> {
    trouble.map(|error| crate::telemetry::Finding {
        code: "JOURNAL_UNAVAILABLE",
        detail: format!(
            "the approval journal is in trouble ({error}): a process kill could lose a record"
        ),
        healable: false,
        action: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{journal_unavailable, records_pending};

    #[test]
    fn a_journal_that_does_not_work_is_a_finding() {
        assert!(journal_unavailable(None).is_none());
        let finding = journal_unavailable(Some("disk full".into())).expect("a finding");
        assert_eq!(finding.code, "JOURNAL_UNAVAILABLE");
        assert!(finding.detail.contains("disk full"), "{}", finding.detail);
        assert!(!finding.healable);
    }

    #[test]
    fn records_the_store_has_not_taken_are_a_finding() {
        assert!(records_pending(0).is_none());
        let finding = records_pending(3).expect("a finding");
        assert_eq!(finding.code, "APPROVAL_RECORDS_PENDING");
        assert!(finding.detail.starts_with("3 "), "{}", finding.detail);
        assert!(!finding.healable);
    }
}
