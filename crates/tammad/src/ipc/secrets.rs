//! Secret requests over IPC.
//!
//! | Method | Who may call |
//! |---|---|
//! | `orc.agent.secret.request` / `store_to` / `release` | a **running** agent, identified by its live `turn_id` or its `agent_token` (never by caller-supplied ids) |
//! | `secret.request.list` / `secret.request.answer` | Tamma Desktop only (user-session gate in `governance.rs`) |
//! | `secret.providers.list` | anyone (provider names and status only) |
//! | `secret.guard.check_staged` | a local non-agent client (the pre-commit hook); never an agent |
//!
//! Results never contain a secret value.

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::driver::PersonWaitClock;

use super::router::{params, ServerState};
use super::rpc::RpcError;
use super::transport::Peer;
use crate::secrets::{Caller, SecretsError};

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "orc.agent.secret.request"
            | "orc.agent.secret.store_to"
            | "orc.agent.secret.release"
            | "secret.request.list"
            | "secret.request.answer"
            | "secret.providers.list"
            | "secret.guard.check_staged"
    )
}

fn err(e: SecretsError) -> RpcError {
    RpcError::new(e.code, e.message)
}

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Internal, "secret requests are unavailable")
}

/// The provider/agent process the peer runs under; `None` for anything that is not an agent.
pub(crate) async fn peer_agent_root(state: &ServerState, peer: &Peer) -> Option<u32> {
    let pid = peer.pid?;
    let extra = state.extra_agent_pids_snapshot();
    let registry = state.agent_pids.clone();
    tokio::task::spawn_blocking(move || super::governance::agent_root(pid, &registry, &extra))
        .await
        .ok()
        .flatten()
}

/// Binds the call to the caller's live identity and its agent process, and strips the identity
/// fields. A non-agent peer, or an id that is not running, is refused.
fn caller(state: &ServerState, root: Option<u32>, raw: &mut Value) -> Result<Caller, RpcError> {
    let obj = raw
        .as_object_mut()
        .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "expected an object"))?;
    let turn_id = obj.remove("turn_id");
    let token = obj.remove("agent_token");
    let refused = || {
        RpcError::new(
            ErrorCode::InvalidRequest,
            "only a running agent can ask for a secret, and only for itself",
        )
    };
    let root = root.ok_or_else(refused)?;
    let project_root = |project: &Option<String>| {
        let threads = state.threads.as_ref()?;
        let p = project.as_deref().filter(|p| !p.is_empty())?;
        threads.project_path(p).ok().flatten().map(Into::into)
    };
    // The turn is the one the caller's own agent process was started for — never just the id
    // a caller supplies (turn ids are listed publicly). A supplied id is only cross-checked.
    let verified = state
        .agent_pids
        .turn_of(root)
        .and_then(|t| state.turns.running_identity(&t));
    if let Some(supplied) = turn_id.as_ref().and_then(Value::as_str) {
        let id = verified
            .filter(|v| v.turn_id == supplied)
            .ok_or_else(refused)?;
        let folder = project_root(&id.project_id);
        return Ok(Caller {
            owner: format!("turn:{}@{root}", id.turn_id),
            agent_root: Some(root),
            turn_id: Some(id.turn_id),
            project_id: id.project_id,
            project_root: folder,
            role: id.role,
        });
    }
    if let Some(token) = token.as_ref().and_then(Value::as_str) {
        let threads = state.threads.as_ref().ok_or_else(refused)?;
        let id = threads
            .agent_session(token)
            .ok()
            .flatten()
            .ok_or_else(refused)?;
        let project = Some(id.project_id.clone()).filter(|p| !p.is_empty());
        let folder = project_root(&project);
        // Tie the request to the agent's live turn when there is one (file deletion follows it),
        // but only when this very process was started for that turn.
        let running = state.turns.running_turn_for_thread(&id.thread_id);
        let turn = tie_to_turn(
            running,
            |t| t.turn_id.as_str(),
            state.agent_pids.turn_of(root).as_deref(),
        )
        .ok_or_else(refused)?;
        return Ok(Caller {
            owner: turn.as_ref().map_or_else(
                || format!("agent:{}@{root}", id.attempt_id),
                |t| format!("turn:{}@{root}", t.turn_id),
            ),
            agent_root: Some(root),
            turn_id: turn.as_ref().map(|t| t.turn_id.clone()),
            project_id: project,
            project_root: folder,
            role: turn.and_then(|t| t.role),
        });
    }
    Err(refused())
}

/// The live turn an agent-token call is tied to. `Some(None)`: no turn (the process was not
/// started for one). `None`: refused, because the process was started for a different turn
/// than the token's thread is running (or for one while that thread runs none).
fn tie_to_turn<T>(
    running: Option<T>,
    id_of: impl Fn(&T) -> &str,
    process_turn: Option<&str>,
) -> Option<Option<T>> {
    match (running, process_turn) {
        (Some(t), Some(mine)) if id_of(&t) == mine => Some(Some(t)),
        (_, Some(_)) => None,
        (_, None) => Some(None),
    }
}

/// Awaits a card's `answer`; the time until it comes is not the turn's own.
async fn waiting(
    clock: Option<Arc<PersonWaitClock>>,
    answer: impl std::future::Future<Output = Result<Value, SecretsError>>,
) -> Result<Value, RpcError> {
    let wait = clock.as_ref().map(|clock| clock.begin());
    let answer = answer.await;
    if let (Some(wait), Ok(answer)) = (wait, &answer) {
        if answer["status"] != "timed_out" {
            wait.answered();
        }
    }
    answer.map_err(err)
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    peer: &Peer,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    if method == "secret.providers.list" {
        let registry = state.secret_registry.clone();
        return tokio::task::spawn_blocking(move || json!({"providers": registry.describe()}))
            .await
            .map_err(|_| unavailable());
    }
    if method == "secret.guard.check_staged" {
        // Yes/no plus file names; never a value.
        let repo: std::path::PathBuf = raw
            .as_ref()
            .and_then(|v| v["repo"].as_str())
            .map(Into::into)
            .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "`repo` is required"))?;
        return tokio::task::spawn_blocking(move || {
            let git = tamma_git::runner::Git::system()
                .map_err(|_| RpcError::new(ErrorCode::Internal, "Git is not installed"))?;
            Ok(
                match tamma_git::secret_guard::check_staged(&git, &repo, false) {
                    Ok(()) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "message": e.to_string()}),
                },
            )
        })
        .await
        .map_err(|_| unavailable())?;
    }
    let svc = state.secrets.clone().ok_or_else(unavailable)?;
    let mut raw = raw.unwrap_or_else(|| json!({}));
    let root = if method.starts_with("orc.agent.secret.") {
        peer_agent_root(state, peer).await
    } else {
        None
    };
    match method {
        "orc.agent.secret.request" => {
            let caller = caller(state, root, &mut raw)?;
            let p = params(Some(raw))?;
            let turn = caller.turn_id.as_deref();
            let clock = turn.and_then(|id| state.turns.person_wait(id));
            waiting(clock, svc.request(caller, p)).await
        }
        "orc.agent.secret.store_to" => {
            let caller = caller(state, root, &mut raw)?;
            let p = params(Some(raw))?;
            let turn = caller.turn_id.as_deref();
            let clock = turn.and_then(|id| state.turns.person_wait(id));
            waiting(clock, svc.store_to(caller, p)).await
        }
        "orc.agent.secret.release" => {
            let caller = caller(state, root, &mut raw)?;
            let id = raw["request_id"].as_str().unwrap_or_default().to_owned();
            svc.release(&caller.owner, &id).map_err(err)
        }
        "secret.request.list" => Ok(svc.list()),
        "secret.request.answer" => {
            let p = params(Some(raw))?;
            tokio::task::spawn_blocking(move || svc.answer(p))
                .await
                .map_err(|_| unavailable())?
                .map_err(err)
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

/// Methods whose credential accepts a single-use `{"secret_ref": …}` from a secret request (at
/// `credential.secret` only). `connector.account.bind` with a ref is the person's
/// (`governance.rs`); the others are Desktop-only and refuse agents, so a ref (spendable only
/// by the agent that asked) never reaches them, and any other credential call carrying one is
/// refused here.
pub(crate) fn accepts_secret_refs(method: &str) -> bool {
    matches!(
        method,
        "connector.account.bind" | "provider.account.credential.set" | "provider.account.register"
    )
}

/// Whether `v` holds a `{provider, reference}` object anywhere.
fn has_reference(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            (m.contains_key("provider") && m.contains_key("reference"))
                || m.values().any(has_reference)
        }
        Value::Array(a) => a.iter().any(has_reference),
        _ => false,
    }
}

/// Before a credential method runs:
/// * single-use `{"secret_ref": …}` values are swapped for the secret, but only for the agent
///   process the ref was issued to;
/// * a `{provider, reference}` (read from the keychain or 1Password) is accepted only from the
///   Tamma Desktop session, so no other local process can make Tamma read a stored secret and
///   send it somewhere.
pub(crate) async fn resolve_refs(
    state: &ServerState,
    peer: &Peer,
    raw: &mut Option<Value>,
) -> Result<(), RpcError> {
    let Some(v) = raw.as_mut() else {
        return Ok(());
    };
    if v.to_string().contains(crate::secrets::REF_PREFIX) {
        let svc = state.secrets.as_ref().ok_or_else(unavailable)?;
        let root = peer_agent_root(state, peer).await.ok_or_else(|| {
            RpcError::new(
                ErrorCode::InvalidRequest,
                "a secret_ref can only be used by the agent that asked for it",
            )
        })?;
        svc.rewrite_refs(v, root).map_err(err)?;
    }
    if has_reference(v)
        && peer.user_session != super::governance::UserSessionKind::DesktopCapability
    {
        return Err(RpcError::new(
            ErrorCode::InvalidRequest,
            "only Tamma Desktop can use a saved secret reference here",
        )
        .with_data(json!({"code": super::governance::CODE_USER_SESSION_REQUIRED})));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn state() -> (tempfile::TempDir, ServerState) {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let state = ServerState::new(
            store,
            root,
            tokio_util::sync::CancellationToken::new(),
            std::time::Duration::from_secs(5),
        );
        (dir, state)
    }

    /// The time a card waits is the person's, not the turn's, unless nobody answered.
    #[tokio::test]
    async fn a_card_does_not_use_up_the_turns_time() {
        const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        for (status, theirs) in [("saved", true), ("declined", true), ("timed_out", false)] {
            let clock = Arc::new(PersonWaitClock::default());
            let c = clock.clone();
            let card = async move {
                c.advance(DAY);
                Ok(json!({"status": status}))
            };
            waiting(Some(clock.clone()), card).await.unwrap();
            assert_eq!(clock.waited(clock.now()) >= DAY, theirs, "{status}");
        }
    }

    #[test]
    fn a_supplied_turn_id_is_never_borrowed() {
        let (_d, state) = state();
        let refused = |r: Result<Caller, RpcError>| {
            r.err()
                .is_some_and(|e| e.message.contains("only a running agent"))
        };
        // Not an agent process at all.
        let mut raw = json!({"turn_id": "turn-a", "label": "x"});
        assert!(refused(caller(&state, None, &mut raw)));
        // An agent process started for turn-b cannot speak for turn-a ...
        let pid = 4_100_001;
        let _guard = {
            let _scope = tamma_core::agent_pids::enter_turn("turn-b");
            state.agent_pids.register(pid)
        };
        let mut raw = json!({"turn_id": "turn-a", "label": "x"});
        assert!(refused(caller(&state, Some(pid), &mut raw)));
        // ... and a turn that is not running gives no identity, project or role.
        let mut raw = json!({"turn_id": "turn-b", "label": "x"});
        assert!(refused(caller(&state, Some(pid), &mut raw)));
        // An unknown process with no turn record is refused too.
        let mut raw = json!({"turn_id": "turn-b", "label": "x"});
        assert!(refused(caller(&state, Some(4_100_002), &mut raw)));
    }

    #[test]
    fn an_agent_token_is_tied_only_to_the_turn_its_process_was_started_for() {
        let tie = |running: Option<&str>, process: Option<&str>| {
            tie_to_turn(running.map(str::to_owned), String::as_str, process)
        };
        let some = |t: &str| Some(Some(t.to_owned()));
        // The thread's running turn is this process's turn: tied to it.
        assert_eq!(tie(Some("turn-a"), Some("turn-a")), some("turn-a"));
        // A process started for another turn cannot borrow this thread's turn ...
        assert_eq!(tie(Some("turn-a"), Some("turn-b")), None);
        // ... nor speak for a thread running no turn.
        assert_eq!(tie(None, Some("turn-b")), None);
        // A process started for no turn gets no turn (its files are not deleted with one).
        assert_eq!(tie(Some("turn-a"), None), Some(None));
        assert_eq!(tie(None, None), Some(None));
    }
}
