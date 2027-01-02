//! The provider port: capability inventory, explicit-target admission and routed turns.
//!
//! Every thread is its own D3 route (`workflow_id = thread_id`), so the hub's role chains,
//! admission, quota cooldowns, failover, `ContextHandoff` and native-session coverage apply to
//! each thread and sub-thread independently. [`HubProviders`] binds the daemon's
//! [`tamma_providers::ProviderHub`]; [`NoProviders`] is the fail-closed default.

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::hub::SwitchRouteSpec;

use crate::error::{codes, Result, ThreadsError};

/// Cancellation / generation-fence predicate checked by [`HubProviders`] once a turn is
/// registered in [`tamma_providers::turns::ActiveTurnRegistry`] (closing the window between
/// attempt start and turn registration).
#[derive(Clone)]
pub struct CancelCheck(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl std::fmt::Debug for CancelCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelCheck(..)")
    }
}

/// One routed turn.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    /// The thread id (the hub route key).
    pub route: String,
    /// This turn only: start at this `(account, model)` entry of the role's ranking when it
    /// can run (an empty model means any of that account's). Never saved by the hub.
    pub start_at: Option<(String, String)>,
    pub cwd: Option<std::path::PathBuf>,
    /// The turn's private temp folder (`TMPDIR`), when it has one, so the hub confines the turn
    /// with the command sandbox like workflow stage turns.
    pub scratch_dir: Option<std::path::PathBuf>,
    pub role: String,
    /// The workflow run this thread belongs to, for usage totals.
    pub run_id: Option<String>,
    pub project_id: String,
    pub task: String,
    pub input: String,
    pub execution: Arc<tamma_providers::driver::TurnExecutionContext>,
    pub agent_token: Option<crate::messaging::AgentToken>,
    /// Returns `true` when this attempt's thread was cancelled or fenced to a newer generation.
    pub is_cancelled: Option<CancelCheck>,
}

/// The settled outcome of a turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnResult {
    /// `completed`, `suspended` or `failed`.
    pub status: String,
    pub output: String,
    pub instance_id: Option<String>,
    /// The authoritative provider-reported model that ran (`None` when unreported).
    pub model: Option<String>,
    /// The model routing requested/selected for the turn, kept separate from `reported_model`.
    pub requested_model: Option<String>,
    /// The authoritative provider-reported model that ran (mirrors `model`).
    pub reported_model: Option<String>,
    /// The `ContextHandoff` injected into this attempt (D3-5), when any.
    pub handoff: Option<Value>,
    /// Per-candidate attempts (more than one means the hub failed over mid-turn).
    pub attempts: Vec<Value>,
    pub output_tokens: u64,
    /// Suspension / failure explanation (no credentials).
    pub reason: Option<Value>,
}

/// Provider access used by the thread runtime.
pub trait ProviderPort: Send + Sync + std::fmt::Debug {
    /// Every configured account — including disabled, cooling and exhausted ones — with live
    /// usage. Never carries credentials, environment values or native session ids.
    fn inventory(&self) -> Result<Vec<Value>>;
    /// Runs one fenced turn on the route's current (or chain-selected) account.
    fn turn(&self, req: &TurnRequest) -> Result<TurnResult>;
    /// Schedule a safe provider change through the same route used to run the thread.
    fn switch_route(&self, _spec: SwitchRouteSpec) -> Result<Value> {
        Err(unavailable())
    }
    /// A role's saved ranking as `(account, model)` entries, best first. Empty when no
    /// ranking is saved for the role (nothing is ever chosen automatically).
    fn ranking(&self, _role: &str, _project_id: &str) -> Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    /// Cancels live turns belonging to `thread_id` (and `orc-{project_id}` when `include_project_orc`).
    fn cancel_thread_turns(&self, _project_id: &str, _thread_id: &str, _include_project_orc: bool) {
    }
    /// `ROLES.NEEDS_RANKING` when accounts exist but nobody ranked this routing role for the
    /// project: a delegation or message asks before any turn starts. Injected ports are ready.
    fn ready(&self, _role: &str, _project_id: &str) -> Result<()> {
        Ok(())
    }
}

/// Fail-closed default: no providers are configured.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProviders;

fn unavailable() -> ThreadsError {
    ThreadsError::coded(
        ErrorCode::Internal,
        codes::PROVIDERS,
        "no provider hub is available: agent turns cannot launch",
    )
}

impl ProviderPort for NoProviders {
    fn inventory(&self) -> Result<Vec<Value>> {
        Ok(Vec::new())
    }

    fn turn(&self, _: &TurnRequest) -> Result<TurnResult> {
        Err(unavailable())
    }
}

/// Binds the D3 provider hub.
#[derive(Debug, Clone)]
pub struct HubProviders {
    turns: Option<Arc<tamma_providers::turns::ActiveTurnRegistry>>,
    hub: Arc<tamma_providers::ProviderHub>,
}

impl HubProviders {
    pub fn new(hub: Arc<tamma_providers::ProviderHub>) -> Self {
        HubProviders { hub, turns: None }
    }

    pub fn with_registry(mut self, turns: Arc<tamma_providers::turns::ActiveTurnRegistry>) -> Self {
        self.turns = Some(turns);
        self
    }
}

/// Fields of a hub account view that are safe to expose to `orc` and clients.
const SAFE_ACCOUNT_FIELDS: &[&str] = &[
    "instance_id",
    "driver",
    "provider",
    "vendor",
    "family",
    "display_name",
    "account",
    "plan",
    "billing",
    "accent_color",
    "enabled",
    "state",
    "models",
    "status",
    "config_generation",
    "credential_generation",
];

impl ProviderPort for HubProviders {
    fn switch_route(&self, spec: SwitchRouteSpec) -> Result<Value> {
        self.hub.switch_route(spec).map_err(|err| {
            if err
                .data
                .as_ref()
                .is_some_and(|v| v["reason"] == "outside_fallback")
            {
                ThreadsError::conflict(codes::ADMISSION_DENIED, err.message)
            } else {
                err.into()
            }
        })
    }
    fn cancel_thread_turns(&self, project_id: &str, thread_id: &str, include_project_orc: bool) {
        if let Some(turns) = &self.turns {
            turns.cancel_thread_turns(project_id, thread_id, include_project_orc);
        }
    }
    fn ready(&self, role: &str, project_id: &str) -> Result<()> {
        Ok(self.hub.require_role_ranked(project_id, role)?)
    }
    fn inventory(&self) -> Result<Vec<Value>> {
        let accounts = self.hub.list(false);
        let usage = self.hub.quota_snapshot(None)?;
        let mut out = Vec::new();
        for a in accounts["accounts"].as_array().cloned().unwrap_or_default() {
            let mut v = serde_json::Map::new();
            for f in SAFE_ACCOUNT_FIELDS {
                if let Some(x) = a.get(*f) {
                    if !x.is_null() {
                        v.insert((*f).to_owned(), x.clone());
                    }
                }
            }
            let id = a["instance_id"].as_str().unwrap_or_default();
            if let Some(u) = usage["accounts"]
                .as_array()
                .and_then(|l| l.iter().find(|u| u["instance_id"].as_str() == Some(id)))
            {
                v.insert("usage".into(), usage_view(u));
            }
            out.push(Value::Object(v));
        }
        Ok(out)
    }

    fn ranking(&self, role: &str, project_id: &str) -> Result<Vec<(String, String)>> {
        // Two strings for two string fields; every other field has a default.
        let spec: tamma_providers::hub::RouteSpec =
            serde_json::from_value(json!({"role": role, "project_id": project_id}))
                .expect("a route spec of role and project deserializes");
        let effective = self.hub.effective_chain(spec);
        if effective["automatic"] == json!(true) {
            return Ok(Vec::new());
        }
        Ok(effective["chain"]["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let id = e["instance_id"].as_str()?.to_owned();
                Some((id, e["model"].as_str().unwrap_or_default().to_owned()))
            })
            .collect())
    }

    fn turn(&self, req: &TurnRequest) -> Result<TurnResult> {
        let mut spec: tamma_providers::hub::TurnSpec = serde_json::from_value(json!({
            "workflow_id": req.route,
            "input": req.input,
            "project_id": req.project_id,
            "role": req.role,
            "run_id": req.run_id,
            "agent_id": req.route,
            "task": tamma_core::redact::sanitize(&req.task, 120),
            "max_output_tokens": 8192,
            // An agent's task is long work: avoid an account that is nearly used up.
            "long_task": true,
        }))
        // Built only from values of the fields' own types; omitted fields have defaults.
        .expect("a turn spec built from typed fields deserializes");
        spec.cwd = req.cwd.clone();
        spec.approval_policy.scratch_dir = req.scratch_dir.clone();
        spec.require_command_sandbox = req.scratch_dir.is_some();
        spec.start_at =
            req.start_at
                .as_ref()
                .map(|(instance_id, model)| tamma_providers::hub::StartAt {
                    instance_id: instance_id.clone(),
                    model: model.clone(),
                });
        if let Some(base) = self
            .hub
            .default_mcp_servers()
            .iter()
            .find(|s| s.name == "tamma")
        {
            let mut server = base.clone();
            let profile = if let Some(token) = &req.agent_token {
                server
                    .env
                    .insert("TAMMA_AGENT_TOKEN".into(), token.expose().to_owned());
                "agent"
            } else {
                "read_only"
            };
            if !server
                .args
                .iter()
                .any(|a| a == "--tools" || a.starts_with("--tools="))
            {
                server.args.extend(["--tools".into(), profile.into()]);
            }
            spec.mcp_servers.push(server);
        }
        let cancelled = || req.is_cancelled.as_ref().is_some_and(|check| (check.0)());
        let v = match &self.turns {
            Some(turns) => turns.run_owned_unless(
                &self.hub,
                spec,
                Some(&req.route),
                Some(req.execution.clone()),
                &cancelled,
            ),
            None => {
                if cancelled() {
                    Ok(json!({
                        "workflow_id": spec.workflow_id,
                        "status": "cancelled",
                        "output": "",
                        "attempts": [],
                    }))
                } else {
                    self.hub.run_turn_streaming(spec, &req.execution)
                }
            }
        }?;
        let status = v["status"].as_str().unwrap_or("failed").to_owned();
        let reason = (status != "completed").then(|| {
            json!({
                "status": status,
                "reconcile_required": v["reconcile_required"] == true,
                "reason": v["suspension"]["reason"].clone(),
                "detail": v["suspension"]["detail"].clone(),
                "next_eligible_at_ms": v["suspension"]["next_eligible_at_ms"].clone(),
                "waiting_on": v["suspension"]["waiting_on"].clone(),
                // The normalized error kind (never its text) of the failed turn or its last
                // failed attempt, and each candidate's exclusion tags: what the thread's failure
                // code is classified from.
                "error_kind": error_kind(&v),
                "exclusions": exclusion_tags(&v["suspension"]["decisions"]),
            })
        });
        let requested_model = v["model_requested"]
            .as_str()
            .or_else(|| v["selected"]["model"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let reported_model = v["model_reported"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(TurnResult {
            output: v["output"].as_str().unwrap_or_default().to_owned(),
            instance_id: v["selected"]["instance_id"].as_str().map(str::to_owned),
            model: reported_model.clone(),
            requested_model,
            reported_model,
            handoff: v.get("handoff").filter(|h| !h.is_null()).map(handoff_view),
            attempts: v["attempts"].as_array().cloned().unwrap_or_default(),
            output_tokens: v["usage"]["output_tokens"].as_u64().unwrap_or(0),
            status,
            reason,
        })
    }
}

/// The normalized error kind of a turn that did not complete: its own, else its last failed
/// attempt's.
fn error_kind(v: &Value) -> Value {
    let own = &v["error"]["kind"];
    if own.is_string() {
        return own.clone();
    }
    v["attempts"]
        .as_array()
        .and_then(|a| a.iter().rev().find(|a| a["error"]["kind"].is_string()))
        .map_or(Value::Null, |a| a["error"]["kind"].clone())
}

/// For each candidate the hub ruled out, its exclusion tags (`quota_exhausted`,
/// `auth_required`, ...): closed names only, never an exclusion's detail.
fn exclusion_tags(decisions: &Value) -> Value {
    Value::Array(
        decisions
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["eligible"] != true)
            .map(|d| {
                Value::Array(
                    d["exclusions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|x| x["reason"].as_str().map(|r| json!(r)))
                        .collect(),
                )
            })
            .collect(),
    )
}

/// The inspectable part of a `ContextHandoff`: strategy, coverage and a bounded summary. The
/// native session handle stays private to the hub.
fn handoff_view(h: &Value) -> Value {
    json!({
        "handoff_id": h["handoff_id"],
        "target_instance_id": h["target_instance_id"],
        "strategy": h["strategy"],
        "covered_runs": h["covered_runs"],
        "through_ordinal": h["through_ordinal"],
        "generator": h["generator"],
        "summary": h["summary"].as_str().map(|s| tamma_core::redact::sanitize(s, 4096)),
        "resumes_native_session": h["target_native_thread_id"].is_string(),
    })
}

/// Remaining session / weekly percentages with freshness (verified observations only).
fn usage_view(u: &Value) -> Value {
    let mut session = Value::Null;
    let mut weekly = Value::Null;
    for w in u["windows"].as_array().cloned().unwrap_or_default() {
        let used = w["used_percent"].as_f64();
        let view = json!({
            "remaining_pct": used.map(|p| (100.0 - p).clamp(0.0, 100.0)),
            "resets_at_ms": w["resets_at_ms"],
            "badge": w["badge"],
            "model_scope": w["model_scope"],
        });
        match w["kind"].as_str() {
            Some("session") if session.is_null() => session = view,
            Some("weekly") if weekly.is_null() => weekly = view,
            _ => {}
        }
    }
    json!({
        "status": u["status"],
        "session": session,
        "weekly": weekly,
        "checked_at_ms": u["checked_at_ms"],
        "stale": u["stale"],
        "unavailable": u["unavailable"],
        "circuit_open_until_ms": u["circuit_open_until_ms"],
    })
}

/// Canonical model family (independence unit for review panels). Aliases and several accounts
/// of the same vendor collapse to one family.
pub fn model_family(model: &str, vendor: Option<&str>) -> String {
    let m = model.to_ascii_lowercase();
    let m = m.rsplit('/').next().unwrap_or(&m);
    let table: &[(&[&str], &str)] = &[
        (&["claude", "opus", "sonnet", "haiku", "fable"], "anthropic"),
        (&["gpt", "o1", "o3", "o4", "codex", "sol"], "openai"),
        (&["gemini", "gemma"], "google"),
        (&["kimi", "moonshot"], "moonshot"),
        (&["glm", "zhipu"], "zhipu"),
        (&["deepseek"], "deepseek"),
        (&["qwen"], "alibaba"),
        (&["llama"], "meta"),
        (&["mistral", "codestral", "devstral"], "mistral"),
        (&["grok"], "xai"),
    ];
    for (prefixes, family) in table {
        if prefixes.iter().any(|p| m.starts_with(p)) {
            return (*family).to_owned();
        }
    }
    vendor.unwrap_or("unknown").to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::model_family;

    #[test]
    fn usage_windows_show_remaining_quota_for_the_first_observation_of_each_kind() {
        use serde_json::json;
        let view = super::usage_view(&json!({
            "checked_at_ms": 300, "stale": false, "windows": [
                {"kind":"session","used_percent":12.5,"badge":"current","resets_at_ms":400},
                {"kind":"session","used_percent":75},
                {"kind":"weekly","used_percent":105,"model_scope":"large"},
            ]
        }));
        assert_eq!(view["session"]["remaining_pct"], 87.5);
        assert_eq!(view["session"]["badge"], "current");
        assert_eq!(view["session"]["resets_at_ms"], 400);
        assert_eq!(view["weekly"]["remaining_pct"], 0.0);
        assert_eq!(view["weekly"]["model_scope"], "large");
        assert_eq!(view["checked_at_ms"], 300);
        let unknown = super::usage_view(&json!({"windows":[{"kind":"weekly"}]}));
        assert!(unknown["weekly"]["remaining_pct"].is_null());
        assert!(unknown["session"].is_null());
    }

    #[test]
    fn families_collapse_aliases_and_accounts() {
        assert_eq!(
            model_family("claude-opus-5-5", Some("anthropic")),
            "anthropic"
        );
        assert_eq!(model_family("anthropic/claude-sonnet", None), "anthropic");
        assert_eq!(model_family("gpt-6.2-astra", Some("openai")), "openai");
        assert_eq!(model_family("glm-5.3", Some("glm")), "zhipu");
        assert_eq!(model_family("kimi-k3.1-pro", None), "moonshot");
        assert_eq!(model_family("mystery", Some("Local")), "local");
    }
}
