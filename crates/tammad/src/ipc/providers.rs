//! `provider.*` JSON-RPC methods (Epic D3).
//!
//! Every call runs on a blocking thread against the [`ProviderHub`], which serializes state
//! changes behind its own lock and releases it while a driver (official harness or scripted
//! shim) works. Hub state changes are appended to the event store as `PROVIDER.*` events in
//! commit order through [`event_sink`]; the Desktop projection hydrates its Providers & Quotas
//! dashboard from `PROVIDER.QUOTA.UPDATED`, `PROVIDER.QUOTA.EXHAUSTED`,
//! `PROVIDER.FAILOVER.SWITCHED` and `PROVIDER.QUOTA.RECOVERED`.
//!
//! | Method | Purpose |
//! |---|---|
//! | `provider.account.register` / `list` / `remove` / `status` | Isolated multi-account registry (D3-1/2) |
//! | `provider.account.credential.set` / `signout` | Staged credential replacement and per-account sign-out |
//! | `provider.account.env.set` / `env.remove` | An account's agent variables; secret values go to the OS keychain and are never returned (Desktop session only) |
//! | `provider.quota.snapshot` / `probe` / `redeem` | 3-tier usage, quiet probes, explicit idempotent credit redemption (D3-3) |
//! | `provider.routing.chain.set` / `remove` / `simulate` / `select` | Ordered chains, tiers, policies, admission and a person's one-turn pick (D3-4) |
//! | `provider.routing.switching.set` | "When one runs out" settings on every chain, never touching rankings |
//! | `provider.sandbox.local_server` / `.set` | Whether agent commands may run local servers and reach them (action `net.listen.local`, on by default, never asked), and what the sandbox gives them; set is the off switch (Desktop session only) |
//! | `provider.roles.get` / `set` | Each canonical role the active tier's implemented flows run AI turns as (`tier`: local, lite or full) and its ranked accounts and models, with a suggested ranking per role (`suggested_by_role`, from signed-in accounts and the models they list) |
//! | `provider.turn.run` | Fenced dispatch with automatic failover, handoff and budget admission (blocking, unchanged) |
//! | `provider.mcp.handshake` | `tamma mcp` reports that the harness asked for its tool list (`nonce`, `tools`). Only a nonce a running attempt armed counts, once; unknown nonces are ignored. A completed OpenCode turn that never listed Tamma's tools marks the account (#677) |
//! | `provider.account.setup.check` | Explicit binary / profile / auth / endpoint check with ToS-safe setup steps (Wave 13D) |
//! | `provider.account.login.start` / `status` / `cancel` | Official sign-in in the isolated profile, tracked as `pending` / `completed` / `failed` / `cancelled` |
//! | `provider.account.login.submit_code` | The code from the Google page for a pending separate-Antigravity sign-in; kept in memory only and never echoed (Desktop session only) |
//! | `provider.account.agy.version` / `agy.hint` / `agy.update` | The installed `agy` version at once (with the newest one listed, when a recent reading is kept); the newest one listed, read when needed; `agy update` on the person's request (update: Desktop session only) |
//! | `provider.cli.install.plan` / `provider.cli.install` | A provider's official install command for its CLI, then running it in a terminal, governed as action `provider.cli.install` (install: Desktop session only; see `cli_install.rs`) |
//! | `provider.account.models.refresh` | Explicit model catalog discovery, persisted to the instance |
//! | `provider.turn.start` | Non-blocking streaming turn (`provider.turn.event` notifications to the starting connection) |
//! | `provider.turn.events` | Cursor-paged (optionally long-polled) buffered turn events and pending approvals |
//! | `provider.turn.steer` / `cancel` / `approval.respond` / `list` | Mid-turn steering, cancellation, fail-closed interactive approvals |
//! | `provider.handoff.plan` | Context a switch would inject (D3-5) |
//! | `provider.budget.status` / `set` | Ledger buckets, budgets and price book (D3-6) |
//! | `provider.usage.totals` / `turns` | Per-turn usage and equivalent-cost totals from `COST.TURN.RECORDED` (see `usage.rs`) |

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::hub::{
    BudgetSetSpec, ChainRemoveSpec, ChainSetSpec, CredentialSpec, DetectSpec, EnvRemoveSpec,
    EnvSetSpec, RedeemSpec, RegisterSpec, RolesGetSpec, RolesSetSpec, RouteSpec, SwitchingSetSpec,
    TurnSpec,
};
use tamma_providers::registry::InstanceUpdateSpec;
use tamma_providers::turns::{ApprovalChoice, BufferedEvent, TurnNotifier, TurnStartSpec};
use tamma_providers::{EventSink, HubError, ProviderEvent, ProviderHub};
use tamma_store::Store;

use super::router::{params, Outbox, ServerState};
use super::rpc::RpcError;

/// Notification pushed to the connection that started a streaming turn.
pub(crate) const TURN_EVENT_NOTIFICATION: &str = "provider.turn.event";

fn hub_error(e: HubError) -> RpcError {
    let err = RpcError::new(e.code, e.message);
    match e.data {
        Some(d) => err.with_data(d),
        None => err,
    }
}

/// Chat may not start a turn while the Chat ranking is missing: the caller gets
/// [`tamma_providers::roles::NEEDS_RANKING`] (with the project and the role) and asks the
/// person, instead of Tamma picking an account on their behalf. A workflow (whatever starts
/// it, an approval included) is checked for the roles its steps use where every workflow
/// starts (`Agent::ready`), and Tamma AI runs in `brain.run.start`.
pub(crate) fn require_rankings(
    state: &ServerState,
    method: &str,
    raw: Option<&Value>,
) -> Result<(), RpcError> {
    // Injected workflow ports (not the accounts) do this work.
    let only: Option<&[&str]> = match method {
        // A queued message is read by the same Chat: refused at Send, not later in the queue.
        "orc.chat" | "orc.queue.enqueue" | "orc.queue.send_again" | "orc.queue.resume" => {
            Some(&["orchestrator"])
        }
        _ => return Ok(()),
    };
    if !state.workflows_use_accounts {
        return Ok(());
    }
    // Chat without a project belongs to the default one.
    let project = raw
        .and_then(|r| r.get("project_id"))
        .and_then(Value::as_str)
        .unwrap_or("default");
    require_ranking(state, Some(project), only)
}

/// For a Tamma AI run, which calls out and can spend money: an account must exist and every
/// kind of work must have a ranking.
/// Fails unless an account exists and each of `routing_roles` is ranked for the project
/// (`None`: globally). Without the accounts state nothing could do the work: refuse, never skip.
pub(crate) fn require_ready_for(
    state: &ServerState,
    project: Option<&str>,
    routing_roles: &[&str],
) -> Result<(), RpcError> {
    hub_of(state)?
        .require_ready_for(project, routing_roles)
        .map_err(hub_error)
}

fn require_ranking(
    state: &ServerState,
    project: Option<&str>,
    only: Option<&[&str]>,
) -> Result<(), RpcError> {
    match &state.providers {
        Some(hub) => hub.require_rankings(project, only).map_err(hub_error),
        None => Ok(()),
    }
}

/// Who the provider turns' records are appended as: the receipts of their commands.
const APPROVALS_PRINCIPAL: &str = "tammad.approvals";

/// The provider turns' store append for their writer: the store's own answer, so a failed
/// append is retried and reported. A record with a receipt is appended as that command, so a
/// record the journal replays after the store already took it is stored once.
pub(crate) fn store_append(store: Store) -> tamma_providers::turns::store_writer::StoreAppend {
    Arc::new(
        move |r: &tamma_providers::turns::store_writer::StoreRecord| {
            let tags: Vec<(&str, &str)> = r
                .tags
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let command = r.receipt.map(|command_id| tamma_store::CommandIdentity {
                principal: tamma_core::PrincipalId::new(APPROVALS_PRINCIPAL)
                    .expect("APPROVALS_PRINCIPAL is a valid principal ID"),
                command_id,
                digest: tamma_core::RequestDigest::compute("approval.record", &r.to_value()),
            });
            super::workspace::try_record_as(
                &store,
                command,
                &r.event_type,
                r.payload.clone(),
                &tags,
            )
        },
    )
}

/// Appends hub events to the store (failures are logged; the hub state is authoritative), and
/// hands the accounts they concern to the provider health notices
/// ([`crate::provider_health`]), which only queue here: the hub holds its lock while it
/// calls this.
pub(crate) fn event_sink(
    store: Store,
    health: Option<std::sync::mpsc::Sender<crate::provider_health::Signal>>,
) -> EventSink {
    let health = health.map(std::sync::Mutex::new);
    Arc::new(move |e: ProviderEvent| {
        if let Some(tx) = &health {
            let signals = crate::provider_health::signals(&e);
            if !signals.is_empty() {
                let tx = tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                for s in signals {
                    let _ = tx.send(s);
                }
            }
        }
        let tags: Vec<(&str, &str)> = e.tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        super::record_event(&store, e.event_type, e.payload, &tags);
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    include_removed: bool,
}

/// `provider.signins.detect`: the tool folder variables Tamma Desktop was started with.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignInsParams {
    #[serde(default)]
    inherited: Vec<(String, String)>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalServerSetParams {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeParams {
    instance_id: String,
    /// The person pressed the check; without it, it runs by itself.
    #[serde(default)]
    person: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceParams {
    instance_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionalInstance {
    #[serde(default)]
    instance_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialParams {
    instance_id: String,
    #[serde(default)]
    expected_generation: Option<u64>,
    credential: CredentialSpec,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffParams {
    workflow_id: String,
    target_instance_id: String,
    /// The next turn starts a fresh session (a workflow step): preview what it is handed.
    #[serde(default)]
    fresh_session: bool,
    /// That step's stage: a fresh step is handed only its own stopped attempts.
    #[serde(default)]
    stage_id: Option<String>,
    /// The next turn is a review: it is handed nothing.
    #[serde(default)]
    review: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetStatusParams {
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginStatusParams {
    #[serde(default)]
    login_id: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginTerminalParams {
    instance_id: String,
    #[serde(default)]
    rows: Option<u16>,
    #[serde(default)]
    cols: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpHandshakeParams {
    nonce: String,
    #[serde(default)]
    tools: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginIdParams {
    login_id: String,
}

/// A pasted sign-in code. `Debug` never prints it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitCodeParams {
    login_id: String,
    code: String,
}

impl std::fmt::Debug for SubmitCodeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubmitCodeParams")
            .field("login_id", &self.login_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnIdParams {
    turn_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerParams {
    turn_id: String,
    input: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalRespondParams {
    turn_id: String,
    request_id: String,
    decision: ApprovalChoice,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsParams {
    turn_id: String,
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

fn call(
    state: &ServerState,
    hub: &Arc<ProviderHub>,
    principal: &str,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let turns = &state.turns;
    let record = |turn: &str, key: &str, text: &str| -> Result<(), HubError> {
        if let (Some(w), Some(id)) = (&state.workflows, turns.workflow_owner(turn)) {
            w.record_turn_input(&id, key, text)
                .map_err(|e| HubError::internal(e.message))?;
        }
        Ok(())
    };
    let r = match method {
        "provider.account.setup.check" => {
            hub.setup_check(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.account.login.start" => {
            hub.login_start(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.account.login.status" => {
            let p: LoginStatusParams = params(raw)?;
            hub.login_status(p.login_id.as_deref(), p.instance_id.as_deref())
        }
        "provider.account.login.cancel" => {
            hub.login_cancel(&params::<LoginIdParams>(raw)?.login_id)
        }
        "provider.account.login.submit_code" => {
            let p: SubmitCodeParams = params(raw)?;
            hub.login_submit_code(&p.login_id, &p.code)
        }
        "provider.account.agy.version" => {
            hub.agy_version(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.account.agy.hint" => hub.agy_hint(&params::<InstanceParams>(raw)?.instance_id),
        "provider.account.agy.update" => {
            hub.agy_update(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.account.models.refresh" => {
            hub.models_refresh(&params::<InstanceParams>(raw)?.instance_id)
        }
        // `tamma mcp` reports that a harness asked it for its tool list (#677). Open to agents:
        // it only marks a one-off nonce as seen.
        "provider.mcp.handshake" => {
            let p: McpHandshakeParams = params(raw)?;
            hub.note_mcp_handshake(&p.nonce, p.tools);
            Ok(serde_json::json!({}))
        }
        "provider.turn.start" => turns.start(hub.clone(), params::<TurnStartSpec>(raw)?, None),
        "provider.turn.steer" => {
            let p: SteerParams = params(raw)?;
            turns.steer(&p.turn_id, &p.input).and_then(|v| {
                if let Some(key) = v["message_id"].as_str() {
                    record(&p.turn_id, key, &p.input)?;
                }
                Ok(v)
            })
        }
        "provider.turn.cancel" => turns.cancel(&params::<TurnIdParams>(raw)?.turn_id),
        "provider.turn.approval.respond" => {
            let p: ApprovalRespondParams = params(raw)?;
            let input_id = format!("{}:{}", p.turn_id, p.request_id);
            // The completion input is written while the approval is still pending, so a
            // failed write leaves the approval to be answered again instead of consuming it.
            let record_answer = |decision: &tamma_providers::driver::ApprovalDecision| {
                let decision = approval_decision_name(decision);
                let note = match p.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(reason) => format!("Tool approval: {decision} — {reason}"),
                    None => format!("Tool approval: {decision}"),
                };
                record(&p.turn_id, &input_id, &note)
            };
            let retract_answer = || {
                if let (Some(w), Some(id)) = (&state.workflows, turns.workflow_owner(&p.turn_id)) {
                    if let Err(e) = w.retract_turn_input(&id, &input_id) {
                        tracing::warn!(
                            workflow_id = %id,
                            input_id = %input_id,
                            error = %e.message,
                            "an undelivered tool approval stays in the completion inputs"
                        );
                    }
                }
            };
            turns.respond_recorded(
                &p.turn_id,
                &p.request_id,
                p.decision,
                p.reason.as_deref(),
                principal,
                &record_answer,
                &retract_answer,
            )
        }
        "provider.turn.events" => {
            let p: EventsParams = params(raw)?;
            turns.events(
                &p.turn_id,
                p.after_seq,
                p.limit.unwrap_or(256),
                std::time::Duration::from_millis(p.wait_ms.unwrap_or(0)),
            )
        }
        "provider.turn.list" => Ok(turns.list()),
        "provider.account.register" => hub.register(params::<RegisterSpec>(raw)?),
        "provider.account.update" => {
            let spec: InstanceUpdateSpec = params(raw)?;
            let disabling = spec.enabled == Some(false);
            let instance_id = spec.instance_id.clone();
            let res = hub.update(spec);
            if res.is_ok() && disabling {
                turns.cancel_account(&instance_id);
            }
            res
        }
        "provider.account.list" => Ok(hub.list(params::<ListParams>(raw)?.include_removed)),
        "provider.acp.verify" => {
            hub.verify_acp_session(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.acp.agents" => hub.acp_agents(),
        "provider.detect" => hub.detect(params::<DetectSpec>(raw)?),
        // "Check again" in Settings, and the window coming back to the front: read the tool
        // PATH again and log each tool whose result changed.
        "provider.tools.refresh" => {
            let force = raw
                .as_ref()
                .and_then(|v| v.get("force"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(crate::tool_path::refresh(force))
        }
        "provider.cli.install.plan" => {
            let gate = install_gate(state);
            return super::cli_install::plan(hub, gate, params(raw)?);
        }
        "provider.cli.install" => {
            let gate = install_gate(state);
            return super::cli_install::start(
                hub,
                &super::cli_install::PtyRunner(&state.pty),
                gate,
                tamma_providers::cli_install::running_elevated(),
                params(raw)?,
            );
        }
        "provider.cli.install.direct" => {
            let gate = install_gate(state);
            return super::cli_install::start_direct(
                hub,
                gate,
                tamma_providers::cli_install::running_elevated(),
                params(raw)?,
            );
        }
        "provider.account.login.terminal" => {
            let p: LoginTerminalParams = params(raw)?;
            let Some(launch) = hub
                .prepare_login_terminal(&p.instance_id)
                .map_err(hub_error)?
            else {
                return Ok(serde_json::json!({"acp_authenticate": true}));
            };
            let size = tamma_pty::TermSize {
                rows: p.rows.unwrap_or(24).clamp(4, 200),
                cols: p.cols.unwrap_or(88).clamp(20, 500),
            };
            let command = launch.argv.clone();
            let term = state
                .pty
                .spawn_login(
                    launch.cwd,
                    tamma_pty::SpawnRequest {
                        argv: Some(launch.argv),
                        env: launch.env,
                        size: Some(size),
                        workflow_id: None,
                        worktree_id: None,
                        user_opened: false,
                    },
                )
                .map_err(super::terminal::pty_error)?;
            return Ok(serde_json::json!({
                "instance_id": launch.instance_id,
                "terminal": term.info(),
                "command": command,
            }));
        }
        "provider.account.remove" => {
            let p: InstanceParams = params(raw)?;
            // Validate first, then close any sign-in terminal still running in the account's
            // folder, and only then delete the folder: a terminal's working folder can't be
            // deleted on Windows, and elsewhere its CLI could keep writing into it.
            if let Err(e) = hub.check_removable(&p.instance_id, p.expected_generation) {
                return Err(hub_error(e));
            }
            turns.cancel_account(&p.instance_id);
            if let Some(dir) = hub.account_dir(&p.instance_id) {
                for term in state.pty.list() {
                    if term.cwd.starts_with(&dir) {
                        let _ = state.pty.kill(&term.terminal_id);
                        let _ = state.pty.remove(&term.terminal_id);
                    }
                }
            }
            hub.remove(&p.instance_id, p.expected_generation)
        }
        "provider.account.status" => hub.status(&params::<InstanceParams>(raw)?.instance_id),
        "provider.account.credential.set" => {
            let p: CredentialParams = params(raw)?;
            hub.set_credential(&p.instance_id, p.expected_generation, p.credential)
        }
        "provider.account.env.set" => hub.set_env(params::<EnvSetSpec>(raw)?),
        "provider.account.env.remove" => hub.remove_env(params::<EnvRemoveSpec>(raw)?),
        "provider.signins.detect" => hub.detect_sign_ins(&params::<SignInsParams>(raw)?.inherited),
        "provider.account.signout" => {
            let id = params::<InstanceParams>(raw)?.instance_id;
            let res = hub.sign_out(&id);
            // `hub.sign_out` already cancels live hub controls before profile purge; also mark
            // any registry turns as account-revoked even if cleanup failed after persisting sign-out.
            turns.cancel_account(&id);
            res
        }
        // Settings only (Tamma Desktop session gate): credential variables in the keychain.
        "provider.account.secret_env.list" => {
            hub.secret_env_status(&params::<InstanceParams>(raw)?.instance_id)
        }
        "provider.account.secret_env.set" => {
            let p: SecretEnvSet = params(raw)?;
            hub.set_secret_env(&p.instance_id, &p.name, &p.value)
        }
        "provider.account.secret_env.remove" => {
            let p: SecretEnvRemove = params(raw)?;
            hub.remove_secret_env(&p.instance_id, &p.name)
        }
        "provider.quota.snapshot" => {
            hub.quota_snapshot(params::<OptionalInstance>(raw)?.instance_id.as_deref())
        }
        "provider.quota.probe" => {
            let p: ProbeParams = params(raw)?;
            let res = if p.person {
                hub.probe_for_person(&p.instance_id)
            } else {
                hub.probe(&p.instance_id)
            };
            if res.is_ok() {
                super::usage::refresh_widget_snapshot_file(state);
            }
            res
        }
        "provider.limits.try_again" => {
            let id = params::<InstanceParams>(raw)?.instance_id;
            let res = hub.limit_try_again(&id).map(|mut v| {
                match v["status"].as_str() {
                    // Back: the work waiting on it resumes now, not at the next minute's check.
                    Some("back") => resume_waiting_work(state, hub),
                    // A CLI or agent tool: the person's oldest waiting work is the check.
                    Some("next_task") => v["resumed"] = json!(resume_oldest_on(state, hub, &id)),
                    _ => {}
                }
                v
            });
            if res.is_ok() {
                super::usage::refresh_widget_snapshot_file(state);
            }
            res
        }
        "provider.quota.redeem" => hub.redeem(params::<RedeemSpec>(raw)?),
        "provider.routing.chain.get" => Ok(hub.effective_chain(params::<RouteSpec>(raw)?)),
        "provider.routing.chain.set" => hub.set_chain(params::<ChainSetSpec>(raw)?),
        "provider.routing.switching.set" => hub.set_switching(params::<SwitchingSetSpec>(raw)?),
        "provider.sandbox.local_server" => Ok(hub.local_test_server()),
        // Desktop only (see `governance::required_action`).
        "provider.sandbox.local_server.set" => {
            hub.set_local_test_server(params::<LocalServerSetParams>(raw)?.enabled)
        }
        "provider.routing.chain.remove" => hub.remove_chain(params::<ChainRemoveSpec>(raw)?),
        "provider.routing.simulate" => hub.simulate(params::<RouteSpec>(raw)?),
        // The page lists exactly the roles the active tier's implemented flows run AI turns
        // as (CT-2), and says which tier that is.
        "provider.roles.get" => {
            let mut spec = params::<RolesGetSpec>(raw)?;
            let tier = crate::flow_roles::active_tier(state.brain.as_deref());
            spec.visible = Some(crate::flow_roles::settings_roles_for(
                tier,
                state.brain.as_deref(),
            ));
            let mut view = hub.roles(spec);
            view["tier"] = json!(tier);
            Ok(view)
        }
        "provider.roles.set" => hub.set_roles(params::<RolesSetSpec>(raw)?),
        "provider.routing.select" => hub.select(params::<RouteSpec>(raw)?),
        // Desktop only (see `governance::required_action`): the person takes the account
        // Tamma's chat offered when its account ran out.
        "provider.routing.switch.accept" => {
            hub.accept_switch(params::<tamma_providers::hub::AcceptSwitchSpec>(raw)?)
        }
        "provider.turn.run" => hub.run_turn(params::<TurnSpec>(raw)?),
        "provider.handoff.plan" => {
            let p: HandoffParams = params(raw)?;
            let step = tamma_providers::hub::HandoffStep {
                fresh_session: p.fresh_session,
                stage_id: p.stage_id,
                review: p.review,
            };
            hub.plan_handoff_for(&p.workflow_id, &p.target_instance_id, &step)
                .map(|h| serde_json::to_value(h).expect("a context hand-off serializes"))
        }
        "provider.budget.status" => {
            hub.budget_status(params::<BudgetStatusParams>(raw)?.scope.as_deref())
        }
        "provider.budget.set" => hub.budget_set(params::<BudgetSetSpec>(raw)?),
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method `{other}`"),
            ))
        }
    };
    r.map_err(hub_error)
}

/// Try again on a CLI or agent tool: the one piece of work (a run or a thread) that has waited
/// longest on `account` gets the pass and resumes through the normal path. A thread whose rules
/// no longer let it run on its own says why and the next-oldest is tried. With nothing able to
/// resume, the pass goes to whichever task comes next. `null` when nothing resumed.
fn resume_oldest_on(state: &ServerState, hub: &ProviderHub, account: &str) -> Option<Value> {
    let mut order: Vec<(i64, &str, String)> = Vec::new();
    if let Some(wf) = &state.workflows {
        for (at, id) in wf.limits_waits_on(account).unwrap_or_default() {
            order.push((at, "run", id));
        }
    }
    if let Some(threads) = &state.threads {
        for (at, id) in threads.waiting_on(account).unwrap_or_default() {
            order.push((at, "thread", id));
        }
    }
    order.sort();
    for (_, kind, id) in order {
        // The pass is for this work only: no other turn can take it.
        if hub.grant_try_pass(account, Some(&id)).is_err() {
            return None;
        }
        let resumed = match kind {
            "run" => state
                .workflows
                .as_ref()
                .is_some_and(|wf| wf.resume_limits_wait(&id).unwrap_or(false)),
            _ => state
                .threads
                .as_ref()
                .is_some_and(|t| t.resume_one(&id).unwrap_or(false)),
        };
        if resumed {
            return Some(json!({"kind": kind, "id": id}));
        }
    }
    let _ = hub.grant_try_pass(account, None);
    None
}

/// Resumes workflow runs, threads and chat queues waiting on an account that can run again (the
/// hub decides per account). Shared by Try again and the daemon's 60-second limits check.
pub(crate) fn resume_waiting_work(state: &ServerState, hub: &ProviderHub) {
    let ready = |accounts: &[String]| hub.ready_to_resume(accounts);
    if let Some(wf) = &state.workflows {
        match wf.limits_tick(&ready) {
            Ok(resumed) if !resumed.is_empty() => {
                tracing::info!(
                    count = resumed.len(),
                    "resumed runs that waited for an account"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "resuming waiting runs failed"),
        }
    }
    if let Some(threads) = &state.threads {
        match threads.resume_waiting(&ready) {
            Ok(resumed) if !resumed.is_empty() => {
                tracing::info!(
                    count = resumed.len(),
                    "resumed work that waited for an account"
                );
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "resuming waiting work failed"),
        }
    }
    read_chat_queues(state);
}

/// Reads on in every chat queue that holds the person's messages: one paused for an outage looks
/// whether an account can answer now, and a message a database error left being read is settled.
pub(crate) fn read_chat_queues(state: &ServerState) {
    if let Some(Err(e)) = state.workflows.as_ref().map(|wf| wf.chat_queue_tick()) {
        tracing::warn!(error = %e, "reading the chat queues failed");
    }
}

fn hub_of(state: &ServerState) -> Result<Arc<ProviderHub>, RpcError> {
    state.providers.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "provider accounts are unavailable: provider state failed to open at daemon start",
        )
    })
}

// Reserve IPC capacity for ordinary requests, including when several clients poll at once.
static QUOTA_PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

fn probe_permit(method: &str) -> Result<Option<tokio::sync::SemaphorePermit<'static>>, RpcError> {
    if method != "provider.quota.probe" && method != "provider.limits.try_again" {
        return Ok(None);
    }
    QUOTA_PROBES.try_acquire().map(Some).map_err(|_| {
        RpcError::new(
            ErrorCode::Overloaded,
            "Other accounts are being checked. Try again shortly.",
        )
    })
}

/// How the dial decides `provider.cli.install` now (always ask without the workflow service).
fn install_gate(state: &ServerState) -> super::cli_install::Gate {
    state
        .workflows
        .as_ref()
        .and_then(|w| w.effective_autonomy_policy().ok())
        .map_or_else(super::cli_install::Gate::ask_always, |p| {
            super::cli_install::Gate::from_policy(&p)
        })
}

/// `principal` is who called: an "always" approval answer is remembered as theirs.
pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    principal: &str,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    if method == "provider.usage.widget" {
        let p: super::usage::WidgetParams = params(raw)?;
        let state = state.clone();
        return match tokio::task::spawn_blocking(move || {
            let snap = super::usage::widget_snapshot(&state, p.refresh)?;
            serde_json::to_value(snap)
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        })
        .await
        {
            Ok(r) => r,
            Err(_) => Err(RpcError::new(
                ErrorCode::Internal,
                "widget snapshot task failed",
            )),
        };
    }
    if super::usage::is_usage_method(method) {
        // Reads the event store only: works even when provider state failed to open.
        let store = state.store.clone();
        let version = state
            .providers
            .as_ref()
            .map(|h| h.pricing().version().to_owned());
        let method = method.to_owned();
        return match tokio::task::spawn_blocking(move || {
            super::usage::call(&store, version, &method, raw)
        })
        .await
        {
            Ok(r) => r,
            Err(_) => Err(RpcError::new(ErrorCode::Internal, "usage task failed")),
        };
    }
    let hub = hub_of(state)?;
    let permit = probe_permit(method)?;
    let method = method.to_owned();
    let principal = principal.to_owned();
    let state = state.clone();
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        call(&state, &hub, &principal, &method, raw)
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "provider task failed")),
    }
}

/// `provider.turn.start` from a connection: like [`dispatch`], plus live
/// `provider.turn.event` notifications to that connection. A slow or closed connection only
/// loses notifications (never blocks the turn); `provider.turn.events` still has everything.
pub(crate) async fn start_turn(
    state: &Arc<ServerState>,
    out: Outbox,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let hub = hub_of(state)?;
    let spec: TurnStartSpec = params(raw)?;
    let notify: TurnNotifier = Arc::new(move |turn_id: &str, e: &BufferedEvent| {
        out.try_notify(
            TURN_EVENT_NOTIFICATION,
            serde_json::json!({"turn_id": turn_id, "seq": e.seq, "at_ms": e.at_ms, "event": e.event}),
        );
    });
    let state = state.clone();
    match tokio::task::spawn_blocking(move || {
        state
            .turns
            .start(hub, spec, Some(notify))
            .map_err(hub_error)
    })
    .await
    {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "provider task failed")),
    }
}

#[cfg(test)]
mod quota_probe_tests {
    use super::*;

    #[test]
    fn full_probe_capacity_leaves_other_calls_available() {
        let permits: Vec<_> = (0..3)
            .map(|_| probe_permit("provider.quota.probe").unwrap())
            .collect();
        assert!(probe_permit("provider.quota.probe").is_err());
        assert!(probe_permit("provider.quota.snapshot").unwrap().is_none());
        drop(permits);
        assert!(probe_permit("provider.quota.probe").unwrap().is_some());
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretEnvSet {
    instance_id: String,
    name: String,
    /// The value typed in Settings, or `{provider, reference}`.
    value: tamma_secrets::SecretInput,
}

impl std::fmt::Debug for SecretEnvSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretEnvSet")
            .field("instance_id", &self.instance_id)
            .field("name", &self.name)
            .field("value", &self.value)
            .finish()
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretEnvRemove {
    instance_id: String,
    name: String,
}

#[cfg(test)]
#[path = "providers/tests/diagnostics.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[path = "providers/tests/waiting_work.rs"]
mod waiting_work_tests;

/// The name a completion input records for a tool approval: the decision's serde tag.
fn approval_decision_name(decision: &tamma_providers::driver::ApprovalDecision) -> &'static str {
    use tamma_providers::driver::ApprovalDecision;
    match decision {
        ApprovalDecision::AllowOnce | ApprovalDecision::AllowOnceWithUpdatedInput { .. } => {
            "allow_once"
        }
        ApprovalDecision::Deny { .. } => "deny",
    }
}

#[cfg(test)]
mod approval_decision_name_tests {
    use tamma_providers::driver::ApprovalDecision;

    #[test]
    fn every_decision_records_its_serde_tag() {
        for d in [ApprovalDecision::AllowOnce, ApprovalDecision::deny("no")] {
            let tag = serde_json::to_value(&d).unwrap()["decision"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(super::approval_decision_name(&d), tag);
        }
    }
}
