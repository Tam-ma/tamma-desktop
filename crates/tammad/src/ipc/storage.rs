//! `storage.*`: what Tamma keeps on this computer and how much room it takes (the Storage
//! page and `tamma storage`).
//!
//! | Method | Purpose |
//! |---|---|
//! | `storage.report` | The last measured report and whether a measurement is running. Never measures on the call: it starts a background measurement when there is none or it is stale. |
//! | `storage.refresh` | Starts a new background measurement (replacing a running one). |
//! | `storage.clear.preview` | `{section, row}`: what clearing that row will remove and how much, with a `token` for the clear. |
//! | `storage.clear` | `{section, row, token}`: clears what that preview listed (and still may go), records each item as `ACT.STORAGE.CLEARED` and the whole clear as `STORAGE.CLEAR.COMPLETED`, also when some items fail. |
//!
//! Governance. Reading sizes is the `storage.read` action (level 1). Each clear is its own
//! action (`storage.clear.logs`, `storage.clear.worktree`, …) in the action matrix. Agents may
//! never clear (`request_only_action`). The person clears from Tamma Desktop, after the page
//! has shown what will go. Any other local client (`tamma storage clear`) goes through the
//! autonomy policy like every other action: it runs only when the action's level is within
//! the dial, and otherwise is refused with `STORAGE.NEEDS_PERSON`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;

use super::router::{params, ServerState};
use super::rpc::RpcError;
use super::transport::Peer;
use super::UserSessionKind;
use crate::storage::{Allowed, By, ClearError};

/// Code for a clear the autonomy policy leaves to the person.
pub(crate) const CODE_NEEDS_PERSON: &str = "STORAGE.NEEDS_PERSON";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Report,
    Refresh,
    Preview,
    Clear,
}

pub(crate) fn method(name: &str) -> Option<Method> {
    Some(match name {
        "storage.report" => Method::Report,
        "storage.refresh" => Method::Refresh,
        "storage.clear.preview" => Method::Preview,
        "storage.clear" => Method::Clear,
        _ => return None,
    })
}

pub(crate) fn handles(name: &str) -> bool {
    method(name).is_some()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    section: String,
    row: String,
}

/// A clear names the preview it confirms: only what that preview listed may go.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmed {
    section: String,
    row: String,
    token: String,
}

/// Runs a background measurement on a blocking thread.
fn spawn_blocking(job: Box<dyn FnOnce() + Send>) {
    tokio::task::spawn_blocking(job);
}

fn clear_error(e: &ClearError) -> RpcError {
    let code = match e {
        ClearError::Unknown(_) => ErrorCode::NotFound,
        ClearError::NotClearable(_) | ClearError::Active(_) | ClearError::PreviewExpired(_) => {
            ErrorCode::Conflict
        }
        ClearError::Failed(_) => ErrorCode::Internal,
    };
    RpcError::new(code, e.message().to_owned()).with_data(json!({"code": e.code()}))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| RpcError::new(ErrorCode::Internal, "storage task failed"))?
}

/// Who is clearing, with the action's effective level, or why they may not. The person (Tamma
/// Desktop) always may; any other local client only when the autonomy policy automates the
/// action.
fn clearer(state: &ServerState, peer: &Peer, action: &str) -> Result<Allowed, RpcError> {
    let resolved = state
        .workflows
        .as_ref()
        .and_then(|wf| wf.decide_action(action).ok());
    let level = resolved.as_ref().map(|r| r.min_autonomy);
    if peer.user_session == UserSessionKind::DesktopCapability {
        return Ok(Allowed {
            by: By::Person,
            level,
        });
    }
    if resolved.is_some_and(|r| r.decision == tamma_workflows::governance::Decision::Automated) {
        return Ok(Allowed {
            by: By::Policy,
            level,
        });
    }
    Err(RpcError::new(
        ErrorCode::Conflict,
        format!(
            "`{action}` needs you: clear it from Settings → Storage in Tamma Desktop, or raise the automation level"
        ),
    )
    .with_data(json!({"code": CODE_NEEDS_PERSON, "action": action})))
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    m: Method,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let storage = state.storage.clone();
    match m {
        Method::Report => {
            params::<Value>(raw)?;
            Ok(storage.report(spawn_blocking))
        }
        Method::Refresh => {
            params::<Value>(raw)?;
            Ok(json!({"measuring": storage.start(true, spawn_blocking)}))
        }
        Method::Preview => {
            let t: Target = params(raw)?;
            blocking(move || {
                let plan = storage
                    .plan(&t.section, &t.row)
                    .map_err(|e| clear_error(&e))?;
                Ok(serde_json::to_value(plan).expect("a clear plan serializes"))
            })
            .await
        }
        Method::Clear => {
            let t: Confirmed = params(raw)?;
            let action = storage
                .previewed_action(&t.section, &t.row, &t.token)
                .map_err(|e| clear_error(&e))?;
            let allowed = clearer(state, peer, action)?;
            let store = state.store.clone();
            blocking(move || {
                storage
                    .clear_and_record(
                        &store,
                        &t.section,
                        &t.row,
                        &t.token,
                        allowed,
                        spawn_blocking,
                    )
                    .map_err(|e| clear_error(&e))
            })
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use tamma_core::Seq;
    use tamma_store::EventQuery;

    use super::*;
    use crate::ipc::governance::{enforce_if_required, required_action};
    use crate::ipc::CODE_AGENT_FORBIDDEN;

    struct Fx {
        _dir: tempfile::TempDir,
        state: ServerState,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        Fx { _dir: dir, state }
    }

    fn peer(user_session: UserSessionKind) -> Peer {
        Peer {
            principal: tamma_core::PrincipalId::local_user("test"),
            pid: Some(std::process::id()),
            consent_surface: false,
            user_session,
        }
    }

    fn old_log(state: &ServerState) -> std::path::PathBuf {
        let p = state.state_root.path().join("logs").join("tammad.jsonl.1");
        std::fs::write(&p, vec![1u8; 4096]).unwrap();
        p
    }

    fn target() -> Option<Value> {
        Some(json!({"section": "logs", "row": "old_logs"}))
    }

    /// Previews `target` as `who` and returns the clear's params, confirming that preview.
    async fn confirmed(
        state: &Arc<ServerState>,
        who: &Peer,
        target: Option<Value>,
    ) -> Option<Value> {
        let mut t = target.unwrap();
        let preview = dispatch(state, who, Method::Preview, Some(t.clone()))
            .await
            .unwrap();
        t["token"] = preview["token"].clone();
        Some(t)
    }

    fn events(state: &ServerState, ty: &str) -> Vec<Value> {
        let page = state
            .store
            .read_page(&EventQuery::after(Seq::ZERO))
            .unwrap();
        page.events
            .into_iter()
            .filter(|e| e.event_type.as_str() == ty)
            .map(|e| e.payload)
            .collect()
    }

    fn cleared(state: &ServerState) -> Vec<Value> {
        events(state, crate::storage::CLEARED_EVENT)
    }

    /// Each item's act: `(decision, level)`.
    fn acts(state: &ServerState) -> Vec<(Value, Value)> {
        events(state, tamma_core::act_events::STORAGE_CLEARED)
            .into_iter()
            .map(|a| (a["decision"].clone(), a["level"].clone()))
            .collect()
    }

    /// A workflows service with the tutorial finished and the dial at `dial`.
    fn workflows(state: &ServerState, dial: u8) -> Arc<tamma_workflows::Workflows> {
        let cfg = tamma_workflows::WorkflowsConfig::for_state_root(
            &state.state_root,
            state.agent_pids.clone(),
        );
        tamma_workflows::tutorial::testing::seed_finished(&cfg.dir).unwrap();
        let wf =
            Arc::new(tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap());
        wf.governance_dial_set(json!({"value": dial}), "desktop")
            .unwrap();
        wf
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_page_reads_previews_and_the_person_clears() {
        let f = fx();
        let log = old_log(&f.state);
        let state = Arc::new(f.state);
        let desktop = peer(UserSessionKind::DesktopCapability);

        let first = dispatch(&state, &desktop, Method::Report, None)
            .await
            .unwrap();
        assert_eq!(first["measuring"], true);
        let refresh = dispatch(&state, &desktop, Method::Refresh, None)
            .await
            .unwrap();
        assert_eq!(refresh["measuring"], true);

        let preview = dispatch(&state, &desktop, Method::Preview, target())
            .await
            .unwrap();
        assert_eq!(preview["action"], "storage.clear.logs");
        assert_eq!(preview["paths"][0], log.display().to_string());
        assert!(log.exists(), "a preview removes nothing");

        // A clear names the preview it confirms.
        let unconfirmed = dispatch(&state, &desktop, Method::Clear, target())
            .await
            .unwrap_err();
        assert_eq!(unconfirmed.code, ErrorCode::InvalidParams.code());
        let mut stale = target().unwrap();
        stale["token"] = json!("not-a-preview");
        let stale = dispatch(&state, &desktop, Method::Clear, Some(stale))
            .await
            .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict.code());
        assert_eq!(stale.data.unwrap()["code"], "STORAGE.PREVIEW_EXPIRED");
        assert!(log.exists());

        let mut confirm = target().unwrap();
        confirm["token"] = preview["token"].clone();
        let out = dispatch(&state, &desktop, Method::Clear, Some(confirm.clone()))
            .await
            .unwrap();
        assert_eq!(out["action"], "storage.clear.logs");
        assert_eq!(out["items_removed"], 1);
        assert_eq!(out["items_failed"], 0);
        assert!(!log.exists());
        assert_eq!(cleared(&state)[0]["by"], "person");
        // The person was asked; without the workflows service the level is unread.
        assert_eq!(acts(&state), [(json!("asked"), Value::Null)]);
        // A preview confirms one clear.
        let again = dispatch(&state, &desktop, Method::Clear, Some(confirm))
            .await
            .unwrap_err();
        assert_eq!(again.data.unwrap()["code"], "STORAGE.PREVIEW_EXPIRED");

        let bad = dispatch(
            &state,
            &desktop,
            Method::Preview,
            Some(json!({"section": "logs"})),
        )
        .await
        .unwrap_err();
        assert_eq!(bad.code, ErrorCode::InvalidParams.code());
        let kept = dispatch(
            &state,
            &desktop,
            Method::Preview,
            Some(json!({"section": "event_store", "row": "database"})),
        )
        .await
        .unwrap_err();
        assert_eq!(kept.data.unwrap()["code"], "STORAGE.NOT_CLEARABLE");
        let unknown = dispatch(
            &state,
            &desktop,
            Method::Preview,
            Some(json!({"section": "nope", "row": "x"})),
        )
        .await
        .unwrap_err();
        assert_eq!(unknown.code, ErrorCode::NotFound.code());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cli_clear_follows_the_autonomy_policy() {
        let mut f = fx();
        let log = old_log(&f.state);
        let cli = peer(UserSessionKind::None);

        // Without the workflows service the policy can't automate anything.
        let state = Arc::new(fx().state);
        let daemon_log = confirmed(
            &state,
            &cli,
            Some(json!({"section": "logs", "row": "daemon_log"})),
        )
        .await;
        let err = dispatch(&state, &cli, Method::Clear, daemon_log)
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], CODE_NEEDS_PERSON);

        // Below the action's level (30): the person decides, and the preview stays usable.
        f.state.workflows = Some(workflows(&f.state, 20));
        let state = Arc::new(f.state);
        let confirm = confirmed(&state, &cli, target()).await;
        let err = dispatch(&state, &cli, Method::Clear, confirm.clone())
            .await
            .unwrap_err();
        assert_eq!(err.data.as_ref().unwrap()["code"], CODE_NEEDS_PERSON);
        assert_eq!(err.data.unwrap()["action"], "storage.clear.logs");
        assert!(log.exists());
        assert!(cleared(&state).is_empty());

        // At or above it, the policy clears.
        state
            .workflows
            .as_ref()
            .unwrap()
            .governance_dial_set(json!({"value": 30}), "desktop")
            .unwrap();
        dispatch(&state, &cli, Method::Clear, confirm)
            .await
            .unwrap();
        assert!(!log.exists());
        assert_eq!(cleared(&state)[0]["by"], "policy");
        // The policy ran it without asking, at the action's effective level.
        assert_eq!(acts(&state), [(json!("auto"), json!(30))]);
    }

    /// The daemon's own storage reads finished runs from its workflows database and agents
    /// from its own registry, with the real launch settle.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_daemons_storage_follows_its_own_runs_and_agents() {
        let mut f = fx();
        f.state.workflows = Some(workflows(&f.state, 20));
        let root = f.state.state_root.path().to_path_buf();
        let write = |rel: &[&str]| {
            let p = rel.iter().fold(root.clone(), |p, s| p.join(s));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
            p
        };
        let run_tmp = write(&["workflows", "runs", "wf-unknown", "tmp", "t"]);
        let cache = write(&["providers", "acct", "xdg", "cache", "c"]);
        let state = Arc::new(f.state);
        let storage = crate::storage::Storage::for_state(&state);

        // A run the workflows database doesn't list as finished keeps its files.
        let plan = storage.plan("scratch", "run_temp").unwrap();
        assert!(plan.paths.is_empty(), "{:?}", plan.paths);
        assert!(run_tmp.exists());

        // An agent the daemon launched keeps the tool caches...
        let agent = state.agent_pids.register(4_000_004);
        assert_eq!(
            storage
                .plan("provider_tools", "cache:acct")
                .unwrap_err()
                .code(),
            "STORAGE.ACTIVE"
        );
        drop(agent);
        // ...and so does one that launched moments ago, at the clear itself.
        let plan = storage.plan("provider_tools", "cache:acct").unwrap();
        let err = storage
            .clear_and_record(
                &state.store,
                "provider_tools",
                "cache:acct",
                &plan.token,
                Allowed {
                    by: By::Person,
                    level: None,
                },
                |_| {},
            )
            .unwrap_err();
        assert_eq!(err.code(), "STORAGE.ACTIVE");
        assert!(cache.exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agents_never_clear_and_nobody_forges_the_event() {
        let f = fx();
        // A caller whose process can't be identified counts as an agent.
        let unknown = Peer {
            pid: None,
            ..peer(UserSessionKind::None)
        };
        let err = enforce_if_required(&f.state, &unknown, "storage.clear", target().as_ref())
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], CODE_AGENT_FORBIDDEN);
        // Reading sizes is open to any local caller.
        enforce_if_required(&f.state, &unknown, "storage.report", None)
            .await
            .unwrap();
        // An agent's own process (here: this test, registered as one) is refused even when it
        // holds the Desktop session.
        let me = std::process::id();
        let _agent = f.state.agent_pids.register(me);
        let agent = Peer {
            pid: Some(me),
            ..peer(UserSessionKind::DesktopCapability)
        };
        let err = enforce_if_required(&f.state, &agent, "storage.clear", target().as_ref())
            .await
            .unwrap_err();
        assert_eq!(err.data.unwrap()["code"], CODE_AGENT_FORBIDDEN);
        // Only the daemon writes `STORAGE.*` events.
        let forged = json!({"events": [{"type": "STORAGE.CLEAR.COMPLETED", "payload": {}}]});
        assert!(required_action("command.submit", Some(&forged)).is_some());
    }
}
