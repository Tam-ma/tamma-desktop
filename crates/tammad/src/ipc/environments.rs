//! Environment labels for the access floor (5i part A).
//!
//! | Method | What |
//! |---|---|
//! | `governance.environments.list` | Known targets (connector accounts, SSH host names, kube context names, labeled databases) with their labels |
//! | `governance.environments.set` | Replace every label (Desktop session only; agents are refused) |
//!
//! Labels live in `<state root>/environments.json`, never in a repository. Discovery reads
//! only host and context names; nothing else from those files is returned or logged.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_decide::env_floor::{self, EnvLabel, EnvLabels, Environment, TargetKind};

use super::router::ServerState;
use super::rpc::RpcError;

pub(crate) fn handles(method: &str) -> bool {
    method.starts_with("governance.environments.")
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    targets: Vec<EnvLabel>,
}

fn connector_targets(state: &ServerState) -> Vec<(String, String)> {
    let Some(svc) = state.connectors.clone() else {
        return Vec::new();
    };
    let Ok(v) = svc.call("connector.account.list", "desktop", json!({})) else {
        return Vec::new();
    };
    v["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let id = a["account_id"].as_str()?.to_owned();
            // Kind, host and the person's own label only: never a login or email.
            let detail = [a["kind"].as_str(), a["host"].as_str(), a["label"].as_str()]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty() && !s.contains('@'))
                .collect::<Vec<_>>()
                .join(" · ");
            Some((id, detail))
        })
        .collect()
}

fn list(state: &ServerState) -> Value {
    let path = state.state_root.path().join(env_floor::LABELS_FILE);
    let labels = env_floor::load_labels(&path);
    let mut rows: Vec<(TargetKind, String, String)> = Vec::new();
    let mut add = |kind: TargetKind, name: String, detail: String| {
        if !rows
            .iter()
            .any(|(k, n, _)| *k == kind && n.eq_ignore_ascii_case(&name))
        {
            rows.push((kind, name, detail));
        }
    };
    for (id, detail) in connector_targets(state) {
        add(TargetKind::Connector, id, detail);
    }
    for host in env_floor::discover_ssh_hosts() {
        add(TargetKind::Ssh, host, String::new());
    }
    for ctx in env_floor::discover_kube_contexts() {
        add(TargetKind::Kube, ctx, String::new());
    }
    for l in &labels.targets {
        add(l.kind, l.name.clone(), String::new());
    }
    rows.sort_by_key(|a| (a.0, a.1.to_ascii_lowercase()));
    let targets: Vec<Value> = rows
        .into_iter()
        .map(|(kind, name, detail)| {
            let label = labels.get(kind, &name);
            json!({
                "kind": kind,
                "name": name,
                "detail": detail,
                "labeled": label.is_some(),
                // Unlabeled = prod.
                "environment": label.map_or(Environment::Prod, |l| l.environment),
                "read_only_role": label.is_some_and(|l| l.read_only_role),
                "redacting": label.is_some_and(|l| l.redacting),
            })
        })
        .collect();
    json!({
        "targets": targets,
        "environments": Environment::ALL,
        "floor": env_floor::floor_assignments(),
    })
}

fn set(state: &ServerState, raw: Value) -> Result<Value, RpcError> {
    let p: SetParams = serde_json::from_value(raw)
        .map_err(|e| RpcError::new(ErrorCode::InvalidRequest, format!("invalid labels: {e}")))?;
    let path = state.state_root.path().join(env_floor::LABELS_FILE);
    env_floor::save_labels(&path, &EnvLabels { targets: p.targets })
        .map_err(|e| RpcError::new(ErrorCode::InvalidRequest, e))?;
    Ok(list(state))
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let state = state.clone();
    let method = method.to_owned();
    let raw = raw.unwrap_or(Value::Null);
    match tokio::task::spawn_blocking(move || match method.as_str() {
        "governance.environments.list" => Ok(list(&state)),
        "governance.environments.set" => set(&state, raw),
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(
            ErrorCode::Internal,
            "environment task failed",
        )),
    }
}
