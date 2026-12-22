//! Quiet Tier-1 quota probe parsers (Wave 13D).
//!
//! The drivers own the transport (HTTP `GET`, a Codex `app-server` RPC, an ACP extension
//! request); this module turns each documented read-only answer into a normalized
//! [`UsageSnapshot`]. Every function is pure, so the mapping is unit-tested without binaries or
//! network.
//!
//! | Driver | Quiet read | Mapping |
//! |---|---|---|
//! | `openrouter` | `GET {base}/v1/auth/key` | credit limit / remaining → window `credits`; free-tier and rate-limit facts → runtime |
//! | `ollama` | `GET {base}/api/version` + `GET {base}/api/ps` | no quota; version, loaded models and VRAM → runtime |
//! | `lmstudio` | `GET {base}/v1/models` | no quota; loaded model count → runtime |
//! | `anthropicApi` / `openaiApi` | `GET {base}/v1/models` | rate-limit headers → Tier-2 rollup (`source: passive_telemetry`) |
//! | `codex` | `account/rateLimits/read` | primary / secondary windows (5-hour, weekly or monthly), individual limit, reset credits |
//! | `antigravity` / `acpRegistry:*` | the agent-advertised `agentCapabilities._meta.quotaMethod` | `windows[]` |
//!
//! Window ids match the ids streamed during turns (`session`, `weekly`, …) so Tier-1 probes and
//! live `RateLimitObserved` events describe the same rows.

use serde_json::{json, Value};

use crate::driver::{ErrorKind, ProviderError};
use crate::usage::{Provenance, ResetCredit, UsageSnapshot, UsageWindow, WindowKind};

const SESSION_MINS: u64 = 5 * 60;
const DAY_MINS: u64 = 24 * 60;
const WEEK_MINS: u64 = 7 * DAY_MINS;
const MONTH_MINS: u64 = 28 * DAY_MINS;

/// Clamps a percentage into `[0, 100]` (non-finite → `None`).
pub fn clamp_pct(v: f64) -> Option<f64> {
    v.is_finite().then(|| v.clamp(0.0, 100.0))
}

/// Window kind for a duration in minutes.
pub fn kind_for_minutes(mins: u64) -> WindowKind {
    if mins >= MONTH_MINS {
        WindowKind::Monthly
    } else if mins >= WEEK_MINS {
        WindowKind::Weekly
    } else if mins == DAY_MINS {
        WindowKind::Daily
    } else if mins > DAY_MINS {
        WindowKind::Custom
    } else {
        WindowKind::Session
    }
}

/// The stable window id for a duration (shared with streamed rate-limit events).
pub fn window_id_for_minutes(mins: u64) -> String {
    match kind_for_minutes(mins) {
        WindowKind::Session => "session".into(),
        WindowKind::Weekly => "weekly".into(),
        WindowKind::Monthly => "monthly".into(),
        WindowKind::Daily => "daily".into(),
        _ => format!("{mins}m"),
    }
}

fn label_for(kind: WindowKind) -> &'static str {
    match kind {
        WindowKind::Session => "5-hour",
        WindowKind::Daily => "Daily",
        WindowKind::Weekly => "Weekly",
        WindowKind::Monthly => "Monthly",
        WindowKind::Custom | WindowKind::Other => "Quota",
    }
}

/// Epoch seconds / milliseconds or an RFC 3339 string → epoch milliseconds.
pub fn instant_ms(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return (n > 0).then(|| {
            if n > 100_000_000_000 {
                n
            } else {
                n.saturating_mul(1000)
            }
        });
    }
    if let Some(f) = v.as_f64() {
        return (f.is_finite() && f > 0.0).then(|| {
            if f > 1e11 {
                f.round() as i64
            } else {
                (f * 1000.0).round() as i64
            }
        });
    }
    let s = v.as_str()?;
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|t| i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok())
}

fn window(
    id: impl Into<String>,
    kind: WindowKind,
    label: impl Into<String>,
    used: f64,
) -> UsageWindow {
    UsageWindow {
        id: id.into(),
        kind,
        label: label.into(),
        used_percent: used,
        resets_at_ms: None,
        window_duration_mins: None,
        model_scope: None,
        group: None,
        provenance: Provenance::UpstreamProbe,
    }
}

fn invalid(what: &str) -> ProviderError {
    ProviderError::new(
        ErrorKind::Unknown,
        format!("{what} returned an unexpected shape"),
    )
}

// ---------------------------------------------------------------------------------------------
// OpenRouter.
// ---------------------------------------------------------------------------------------------

/// `GET /v1/auth/key` → credits window. A key without a limit yields a full snapshot with no
/// windows (unlimited), so Tier 1 stays authoritative and nothing is invented.
pub fn openrouter_key_snapshot(body: &Value, now_ms: i64) -> Result<UsageSnapshot, ProviderError> {
    let data = body.get("data").unwrap_or(body);
    if !data.is_object() {
        return Err(invalid("OpenRouter /auth/key"));
    }
    let usage = data.get("usage").and_then(Value::as_f64);
    let limit = data.get("limit").and_then(Value::as_f64);
    let remaining = data.get("limit_remaining").and_then(Value::as_f64);
    let mut snap = UsageSnapshot::new(now_ms);
    if let Some(limit) = limit.filter(|l| l.is_finite() && *l > 0.0) {
        let used = match (remaining, usage) {
            (Some(r), _) if r.is_finite() => 100.0 * (1.0 - r / limit),
            (_, Some(u)) if u.is_finite() => 100.0 * u / limit,
            _ => 0.0,
        };
        let (kind, mins) = match data.get("limit_reset").and_then(Value::as_str) {
            Some("daily") => (WindowKind::Daily, Some(DAY_MINS as u32)),
            Some("weekly") => (WindowKind::Weekly, Some(WEEK_MINS as u32)),
            Some("monthly") => (WindowKind::Monthly, Some(30 * DAY_MINS as u32)),
            _ => (WindowKind::Custom, None),
        };
        let mut w = window(
            "credits",
            kind,
            "Credit limit",
            clamp_pct(used).unwrap_or(0.0),
        );
        w.window_duration_mins = mins;
        snap.windows.push(w);
        snap.zero_spend_cap = Some(remaining.is_some_and(|r| r <= 0.0));
    }
    snap.runtime = Some(json!({
        "usage_usd": usage,
        "limit_usd": limit,
        "limit_remaining_usd": remaining,
        "is_free_tier": data.get("is_free_tier").and_then(Value::as_bool),
        "rate_limit": data.get("rate_limit").filter(|v| v.is_object()),
    }));
    Ok(snap)
}

// ---------------------------------------------------------------------------------------------
// Local engines.
// ---------------------------------------------------------------------------------------------

/// Ollama `GET /api/version` + `GET /api/ps` → runtime metadata (no quota windows).
pub fn ollama_runtime(version: Option<&Value>, ps: Option<&Value>) -> Value {
    let loaded: Vec<Value> = ps
        .and_then(|p| p.get("models"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|m| {
                    let name = m
                        .get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)?;
                    Some(json!({
                        "name": tamma_core::redact::sanitize(name, 128),
                        "size_bytes": m.get("size").and_then(Value::as_u64),
                        "vram_bytes": m.get("size_vram").and_then(Value::as_u64),
                        "expires_at": m.get("expires_at").and_then(Value::as_str),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let vram: u64 = loaded
        .iter()
        .filter_map(|m| m.get("vram_bytes").and_then(Value::as_u64))
        .sum();
    json!({
        "engine": "ollama",
        "version": version.and_then(|v| v.get("version")).and_then(Value::as_str),
        "loaded_models": loaded,
        "vram_bytes": vram,
    })
}

/// A local engine's quiet snapshot: no quota windows (local inference has no plan), only
/// runtime metadata. Sparse so it never clears anything.
pub fn local_runtime_snapshot(runtime: Value, now_ms: i64) -> UsageSnapshot {
    UsageSnapshot {
        full: false,
        runtime: Some(runtime),
        ..UsageSnapshot::new(now_ms)
    }
}

// ---------------------------------------------------------------------------------------------
// Codex app-server.
// ---------------------------------------------------------------------------------------------

/// Non-model `seven_day_*` buckets reported by Claude Code that are not individual models.
const CLAUDE_NON_MODEL_WEEKLY_KEYS: &[&str] = &["seven_day_oauth_apps", "seven_day_cowork"];

/// Returns `true` when `scope` is a valid Claude per-model weekly scope token (e.g. `"opus"`,
/// `"sonnet"`, `"haiku"`), rejecting empty strings, non-model buckets, and arbitrary text.
pub(crate) fn is_valid_claude_model_scope(scope: &str) -> bool {
    if scope.is_empty()
        || scope.len() > 48
        || matches!(scope, "oauth_apps" | "cowork")
        || !scope
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return false;
    }
    true
}

/// Extracts the model suffix from a Claude Code per-model weekly limit key (e.g.
/// `"seven_day_sonnet"` → `Some("sonnet")`, `"seven_day_opus"` → `Some("opus")`), skipping
/// non-model keys and invalid names.
pub(crate) fn claude_model_weekly_scope(key: &str) -> Option<&str> {
    if CLAUDE_NON_MODEL_WEEKLY_KEYS.contains(&key) {
        return None;
    }
    let suffix = key.strip_prefix("seven_day_")?;
    is_valid_claude_model_scope(suffix).then_some(suffix)
}

/// Extracts a validated Claude per-model weekly scope from a window id (`"weekly:opus"` or
/// `"seven_day_opus"`).
pub(crate) fn claude_weekly_scope_from_window_id(id: &str) -> Option<&str> {
    if let Some(scope) = id.strip_prefix("weekly:") {
        return is_valid_claude_model_scope(scope).then_some(scope);
    }
    claude_model_weekly_scope(id)
}

/// Formats a validated Claude model weekly scope into a fixed display label (`"Opus weekly"`).
pub(crate) fn claude_weekly_label(scope: &str) -> String {
    format!("{} weekly", title_case_model_scope(scope))
}

fn title_case_model_scope(scope: &str) -> String {
    let mut chars = scope.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
    }
}

/// Claude Code stream-json `get_usage` → subscription windows (account-wide 5-hour & 7-day
/// windows plus any per-model 7-day weekly limits the CLI reports). Utilization is a percentage.
/// Omitted numbers are left out; no estimates are invented.
pub fn claude_usage_snapshot(body: &Value, now_ms: i64) -> Result<UsageSnapshot, ProviderError> {
    if body["rate_limits_available"].as_bool() != Some(true) {
        return Err(ProviderError::unsupported(
            "Claude Code does not report limits for this account",
        ));
    }
    let limits = body["rate_limits"]
        .as_object()
        .ok_or_else(|| invalid("Claude Code"))?;
    let mut snapshot = UsageSnapshot::new(now_ms);
    // Keep sparse merge semantics so omitted windows cannot clear an active hard block.
    snapshot.full = false;
    for (key, id, kind, mins) in [
        ("five_hour", "session", WindowKind::Session, SESSION_MINS),
        ("seven_day", "weekly", WindowKind::Weekly, WEEK_MINS),
    ] {
        if let Some(value) = limits.get(key) {
            if let Some(used) = value["utilization"].as_f64().and_then(clamp_pct) {
                let mut w = window(id, kind, label_for(kind), used);
                w.resets_at_ms = instant_ms(&value["resets_at"]);
                w.window_duration_mins = Some(mins as u32);
                snapshot.windows.push(w);
            }
        }
    }
    // Per-model weekly limits reported by Claude Code (e.g. `seven_day_opus`, `seven_day_sonnet`).
    let mut model_keys: Vec<(&str, &str)> = limits
        .keys()
        .filter_map(|k| claude_model_weekly_scope(k).map(|scope| (k.as_str(), scope)))
        .collect();
    model_keys.sort_unstable_by_key(|(k, _)| *k);
    for (key, scope) in model_keys {
        let Some(value) = limits.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = value["utilization"].as_f64().and_then(clamp_pct) else {
            continue;
        };
        let mut w = window(
            format!("weekly:{scope}"),
            WindowKind::Weekly,
            format!("{} weekly", title_case_model_scope(scope)),
            used,
        );
        w.resets_at_ms = instant_ms(&value["resets_at"]);
        w.window_duration_mins = Some(WEEK_MINS as u32);
        w.model_scope = Some(scope.to_owned());
        snapshot.windows.push(w);
    }
    // A subscription may report no rolling windows (for example a spend-only plan).
    Ok(snapshot)
}

/// `account/rateLimits/read` → windows, reset credits and plan metadata.
///
/// Model-specific limit snapshots never overwrite the main allowance: the `codex` entry of
/// `rateLimitsByLimitId` wins, then `rateLimits`, then the result itself.
pub fn codex_rate_limits_snapshot(
    result: &Value,
    now_ms: i64,
) -> Result<UsageSnapshot, ProviderError> {
    let rl = result
        .pointer("/rateLimitsByLimitId/codex")
        .filter(|limit| !limit.is_null())
        .or_else(|| result.get("rateLimits"))
        .unwrap_or(result);
    if rl.is_null() && result.get("rateLimits").is_some_and(Value::is_null) {
        return Err(ProviderError::new(
            ErrorKind::AuthExpired,
            "Sign in to Codex to check limits",
        ));
    }
    if !rl.is_object() {
        return Err(invalid("Codex account/rateLimits/read"));
    }
    let plan = rl
        .get("planType")
        .or_else(|| result.get("planType"))
        .and_then(Value::as_str);
    let monthly_plan = matches!(plan, Some("free" | "go"));
    let mut snap = UsageSnapshot::new(now_ms);
    let main_allowance = rl
        .get("limitId")
        .and_then(Value::as_str)
        .is_none_or(|id| id == "codex");
    if main_allowance {
        for (slot, fallback) in [
            (
                "primary",
                if monthly_plan {
                    30 * DAY_MINS
                } else {
                    SESSION_MINS
                },
            ),
            ("secondary", WEEK_MINS),
        ] {
            let Some(w) = rl.get(slot).filter(|w| w.is_object()) else {
                continue;
            };
            let Some(used) = w
                .get("usedPercent")
                .and_then(Value::as_f64)
                .and_then(clamp_pct)
            else {
                continue;
            };
            let mins = w
                .get("windowDurationMins")
                .and_then(Value::as_u64)
                .unwrap_or(fallback);
            let kind = kind_for_minutes(mins);
            let mut uw = window(window_id_for_minutes(mins), kind, label_for(kind), used);
            uw.window_duration_mins = u32::try_from(mins).ok();
            uw.resets_at_ms = w.get("resetsAt").and_then(instant_ms);
            snap.windows.push(uw);
        }
        if let Some(il) = rl.get("individualLimit").filter(|v| v.is_object()) {
            if let Some(rem) = il.get("remainingPercent").and_then(Value::as_f64) {
                if let Some(used) = clamp_pct(100.0 - rem) {
                    let mut uw = window(
                        "individual",
                        WindowKind::Monthly,
                        "Monthly credit limit",
                        used,
                    );
                    uw.resets_at_ms = il.get("resetsAt").and_then(instant_ms);
                    snap.windows.push(uw);
                }
            }
        }
    }
    let resets = result
        .get("rateLimitResetCredits")
        .or_else(|| rl.get("rateLimitResetCredits"))
        .or_else(|| result.get("resetCredits"))
        .filter(|r| r.is_object());
    if let Some(r) = resets {
        let credits = r.get("credits").and_then(Value::as_array);
        match credits {
            Some(list) => {
                for (i, c) in list.iter().enumerate() {
                    if c.get("status").and_then(Value::as_str) != Some("available") {
                        continue;
                    }
                    let id = c
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && s.len() <= 64)
                        .map_or_else(|| format!("reset-{}", i + 1), str::to_owned);
                    snap.reset_credits.push(ResetCredit {
                        id,
                        label: "Rate-limit reset".into(),
                        window_id: None,
                        expires_at_ms: c.get("expiresAt").and_then(instant_ms),
                    });
                }
            }
            None => {
                let n = r.get("availableCount").and_then(Value::as_u64).unwrap_or(0);
                for i in 0..n.min(16) {
                    snap.reset_credits.push(ResetCredit {
                        id: format!("reset-{}", i + 1),
                        label: "Rate-limit reset".into(),
                        window_id: None,
                        expires_at_ms: None,
                    });
                }
            }
        }
    }
    let credits = rl.get("credits").filter(|c| c.is_object());
    snap.runtime = Some(json!({
        "plan": plan,
        "credits": credits.map(|c| json!({
            "has_credits": c.get("hasCredits").and_then(Value::as_bool),
            "unlimited": c.get("unlimited").and_then(Value::as_bool),
        })),
        "rate_limit_reached": rl.get("rateLimitReachedType").and_then(Value::as_str),
    }));
    Ok(snap)
}

/// `model/list` (and similar catalog answers) → model ids.
pub fn model_ids(result: &Value) -> Vec<String> {
    let list = ["data", "models", "items", "availableModels"]
        .iter()
        .find_map(|k| result.get(*k).and_then(Value::as_array))
        .or_else(|| result.as_array());
    let mut out: Vec<String> = list
        .map(|items| {
            items
                .iter()
                .filter_map(|m| match m {
                    Value::String(s) => Some(s.as_str()),
                    Value::Object(_) => ["id", "model", "modelId", "slug", "name"]
                        .iter()
                        .find_map(|k| m.get(*k).and_then(Value::as_str)),
                    _ => None,
                })
                .filter(|id| valid_model_id(id))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    out.dedup();
    out
}

/// A catalog model id that is safe to persist (bounded, printable).
pub fn valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

// ---------------------------------------------------------------------------------------------
// ACP extension.
// ---------------------------------------------------------------------------------------------

/// The quota extension method an ACP agent advertises in `initialize`
/// (`agentCapabilities._meta.quotaMethod`, an `_`-prefixed extension method name).
pub fn acp_quota_method(initialize: &Value) -> Option<String> {
    initialize
        .pointer("/agentCapabilities/_meta/quotaMethod")
        .and_then(Value::as_str)
        .filter(|m| {
            m.starts_with('_')
                && m.len() <= 64
                && m.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_/.-".contains(&b))
        })
        .map(str::to_owned)
}

/// The model catalog an ACP agent advertises in `initialize` (`agentCapabilities._meta.models`).
pub fn acp_advertised_models(initialize: &Value) -> Option<Vec<String>> {
    let models = initialize.pointer("/agentCapabilities/_meta/models")?;
    let ids = model_ids(&json!({ "data": models }));
    (!ids.is_empty()).then_some(ids)
}

/// The models an ACP session advertises (a `session/new` answer, or the options of a
/// `config_option_update`): the `model` config select, its grouped options flattened, or on
/// agents that use the older session API, `models.availableModels`.
pub fn acp_session_models(session: &Value) -> Vec<String> {
    let select = session
        .get("configOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|option| {
            option["category"] == "model"
                && option["type"] == "select"
                && option["id"]
                    .as_str()
                    .is_some_and(|id| !id.trim().is_empty())
        });
    let Some(select) = select else {
        return session
            .pointer("/models/availableModels")
            .map(|models| model_ids(&json!({ "data": models })))
            .unwrap_or_default();
    };
    let mut ids = Vec::new();
    for option in select["options"].as_array().into_iter().flatten() {
        // A group (`{group, name, options}`) holds the choices themselves.
        let choices = option["options"]
            .as_array()
            .map_or_else(|| std::slice::from_ref(option), Vec::as_slice);
        for id in choices.iter().filter_map(|choice| choice["value"].as_str()) {
            if valid_model_id(id) && !ids.iter().any(|seen| seen == id) {
                ids.push(id.to_owned());
            }
        }
    }
    ids
}

/// An ACP quota answer (`{windows: [{id, kind?, label?, usedPercent | remainingFraction,
/// resetsAt?, windowDurationMins?, model?}]}`) → windows.
pub fn acp_quota_snapshot(result: &Value, now_ms: i64) -> Result<UsageSnapshot, ProviderError> {
    let items = result
        .get("windows")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("the ACP quota extension"))?;
    let mut snap = UsageSnapshot::new(now_ms);
    for (i, w) in items.iter().enumerate().take(32) {
        let used = w
            .get("usedPercent")
            .and_then(Value::as_f64)
            .or_else(|| {
                w.get("remainingFraction")
                    .and_then(Value::as_f64)
                    .map(|f| (1.0 - f.clamp(0.0, 1.0)) * 100.0)
            })
            .and_then(clamp_pct);
        let Some(used) = used else {
            continue;
        };
        let mins = w.get("windowDurationMins").and_then(Value::as_u64);
        let kind = match w.get("kind").and_then(Value::as_str) {
            Some("session") => WindowKind::Session,
            Some("daily") => WindowKind::Daily,
            Some("weekly") => WindowKind::Weekly,
            Some("monthly") => WindowKind::Monthly,
            _ => mins.map_or(WindowKind::Other, kind_for_minutes),
        };
        let id = w
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
            .map_or_else(|| format!("quota-{}", i + 1), str::to_owned);
        let label = w.get("label").and_then(Value::as_str).map_or_else(
            || label_for(kind).to_owned(),
            |l| tamma_core::redact::sanitize(l, 64),
        );
        let mut uw = window(id, kind, label, used);
        uw.window_duration_mins = mins.and_then(|m| u32::try_from(m).ok());
        uw.resets_at_ms = w.get("resetsAt").and_then(instant_ms);
        uw.model_scope = w
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| valid_model_id(m))
            .map(str::to_owned);
        snap.windows.push(uw);
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The model select (grouped choices flattened, each id once, unusable ids dropped); a
    /// select without an id or a model option that isn't a select is not it, and without one
    /// the older `models.availableModels` is the answer.
    #[test]
    fn an_acp_session_lists_its_model_select_else_its_available_models() {
        let select = |id: &str, kind: &str, options: Value| json!({"type": kind, "id": id, "category": "model", "options": options});
        let available = json!({"availableModels": [
            {"modelId": "old-a", "name": "A"}, {"modelId": "old-b"}, {"modelId": ""}]});
        let too_long = "m".repeat(129);
        let cases = [
            // The select, grouped and plain choices mixed; a repeat (in a group or across
            // groups) and ids that can't be kept are dropped. It wins over `models`.
            (
                json!({"models": available, "configOptions": [
                    {"type": "select", "id": "mode", "category": "mode",
                     "options": [{"value": "plan"}]},
                    select("model", "select", json!([
                        {"value": "a"},
                        {"group": "g", "options": [{"value": "b"}, {"value": "b"}, {"value": "a"}]},
                        {"value": ""}, {"value": too_long}, {"value": "c\u{7}"}, {"name": "no value"},
                    ])),
                ]}),
                vec!["a", "b"],
            ),
            // Only `models.availableModels`: it is the final answer.
            (json!({"models": available}), vec!["old-a", "old-b"]),
            // A model select with an empty id, or a model option that isn't a select, is not
            // the catalog.
            (
                json!({"models": available, "configOptions": [
                    select(" ", "select", json!([{"value": "x"}])),
                    select("model", "boolean", json!([{"value": "y"}])),
                ]}),
                vec!["old-a", "old-b"],
            ),
            // Neither: no models.
            (
                json!({"configOptions": [select("", "select", json!([{"value": "x"}]))]}),
                vec![],
            ),
            (json!({"configOptions": []}), vec![]),
        ];
        for (session, want) in cases {
            assert_eq!(acp_session_models(&session), want, "{session}");
        }
    }

    #[test]
    fn openrouter_limits_map_to_a_credit_window() {
        let body = json!({"data": {"label": "k", "usage": 2.5, "limit": 10.0, "limit_remaining": 7.5,
            "limit_reset": "monthly", "is_free_tier": false, "rate_limit": {"requests": 10, "interval": "10s"}}});
        let s = openrouter_key_snapshot(&body, 1000).unwrap();
        assert!(s.full);
        assert_eq!(s.windows.len(), 1);
        assert_eq!(s.windows[0].id, "credits");
        assert_eq!(s.windows[0].kind, WindowKind::Monthly);
        assert!((s.windows[0].used_percent - 25.0).abs() < 1e-9);
        assert_eq!(s.zero_spend_cap, Some(false));
        assert_eq!(s.runtime.as_ref().unwrap()["usage_usd"], 2.5);

        let unlimited =
            openrouter_key_snapshot(&json!({"data": {"usage": 3.0, "limit": null}}), 1).unwrap();
        assert!(unlimited.windows.is_empty() && unlimited.zero_spend_cap.is_none());
        let drained = openrouter_key_snapshot(
            &json!({"data": {"usage": 5.0, "limit": 5.0, "limit_remaining": 0}}),
            1,
        )
        .unwrap();
        assert_eq!(drained.windows[0].used_percent, 100.0);
        assert_eq!(drained.zero_spend_cap, Some(true));
        assert!(openrouter_key_snapshot(&json!("x"), 1).is_err());
    }

    #[test]
    fn codex_rate_limits_map_windows_credits_and_plans() {
        let r = json!({
            "rateLimits": {"limitId": "codex", "planType": "plus",
                "primary": {"usedPercent": 42.0, "windowDurationMins": 300, "resetsAt": 1_700_000_000},
                "secondary": {"usedPercent": 101.0, "windowDurationMins": 10080},
                "credits": {"hasCredits": true, "unlimited": false}},
            "rateLimitResetCredits": {"availableCount": 1, "credits": [
                {"id": "rc-1", "status": "available", "expiresAt": 1_700_000_500},
                {"id": "rc-0", "status": "used"}]},
        });
        let s = codex_rate_limits_snapshot(&r, 5).unwrap();
        let ids: Vec<&str> = s.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["session", "weekly"]);
        assert_eq!(s.windows[0].resets_at_ms, Some(1_700_000_000_000));
        assert_eq!(s.windows[1].used_percent, 100.0);
        assert_eq!(s.reset_credits.len(), 1);
        assert_eq!(s.reset_credits[0].id, "rc-1");
        assert_eq!(s.runtime.as_ref().unwrap()["plan"], "plus");

        // Free / Go plans: an unqualified primary window is monthly.
        let free = json!({"rateLimits": {"planType": "free", "primary": {"usedPercent": 10.0}}});
        let s = codex_rate_limits_snapshot(&free, 5).unwrap();
        assert_eq!(s.windows[0].kind, WindowKind::Monthly);
        // By-limit-id snapshots prefer the main allowance; model-specific ones never win.
        let by = json!({"rateLimits": {"limitId": "gpt-x", "primary": {"usedPercent": 99.0}},
                        "rateLimitsByLimitId": {"codex": {"primary": {"usedPercent": 7.0, "windowDurationMins": 300}}}});
        assert_eq!(
            codex_rate_limits_snapshot(&by, 5).unwrap().windows[0].used_percent,
            7.0
        );
        let model_only =
            json!({"rateLimits": {"limitId": "gpt-x", "primary": {"usedPercent": 99.0}}});
        assert!(codex_rate_limits_snapshot(&model_only, 5)
            .unwrap()
            .windows
            .is_empty());
        // Individual limits and count-only reset credits.
        let il = json!({"individualLimit": {"remainingPercent": 30.0, "resetsAt": 1_700_000_000},
                        "rateLimitResetCredits": {"availableCount": 2}});
        let s = codex_rate_limits_snapshot(&il, 5).unwrap();
        assert_eq!(s.windows[0].id, "individual");
        assert!((s.windows[0].used_percent - 70.0).abs() < 1e-9);
        assert_eq!(s.reset_credits.len(), 2);
    }

    #[test]
    fn model_catalogs_and_acp_extensions() {
        assert_eq!(
            model_ids(
                &json!({"data": [{"id": "gpt-5.5"}, {"model": "o5"}, "plain", {"x": 1}, {"id": ""}]})
            ),
            vec!["gpt-5.5", "o5", "plain"]
        );
        assert_eq!(
            model_ids(&json!({"models": [{"name": "llama3:8b"}]})),
            vec!["llama3:8b"]
        );
        let init = json!({"agentCapabilities": {"_meta": {"quotaMethod": "_antigravity/quota", "models": [{"modelId": "gemini-3-pro"}]}}});
        assert_eq!(
            acp_quota_method(&init).as_deref(),
            Some("_antigravity/quota")
        );
        assert_eq!(
            acp_advertised_models(&init),
            Some(vec!["gemini-3-pro".to_owned()])
        );
        assert!(acp_quota_method(
            &json!({"agentCapabilities": {"_meta": {"quotaMethod": "session/prompt"}}})
        )
        .is_none());
        let q = json!({"windows": [
            {"id": "pro-5h", "kind": "session", "remainingFraction": 0.25, "resetsAt": "2023-11-14T22:13:20Z", "model": "gemini-3-pro"},
            {"usedPercent": 10.0, "windowDurationMins": 10080},
            {"label": "no number"}]});
        let s = acp_quota_snapshot(&q, 1).unwrap();
        assert_eq!(s.windows.len(), 2);
        assert!((s.windows[0].used_percent - 75.0).abs() < 1e-9);
        assert_eq!(s.windows[0].resets_at_ms, Some(1_700_000_000_000));
        assert_eq!(s.windows[0].model_scope.as_deref(), Some("gemini-3-pro"));
        assert_eq!(s.windows[1].kind, WindowKind::Weekly);
        assert_eq!(s.windows[1].id, "quota-2");
        assert!(acp_quota_snapshot(&json!({}), 1).is_err());
    }

    #[test]
    fn ollama_runtime_metadata() {
        let rt = ollama_runtime(
            Some(&json!({"version": "0.12.1"})),
            Some(
                &json!({"models": [{"name": "llama3:8b", "size": 10, "size_vram": 8}, {"model": "qwen", "size_vram": 2}]}),
            ),
        );
        assert_eq!(rt["version"], "0.12.1");
        assert_eq!(rt["loaded_models"].as_array().unwrap().len(), 2);
        assert_eq!(rt["vram_bytes"], 10);
        let s = local_runtime_snapshot(rt, 9);
        assert!(!s.full && s.windows.is_empty() && s.runtime.is_some());
    }

    #[test]
    fn durations_and_instants() {
        assert_eq!(kind_for_minutes(300), WindowKind::Session);
        assert_eq!(kind_for_minutes(1440), WindowKind::Daily);
        assert_eq!(kind_for_minutes(10_080), WindowKind::Weekly);
        assert_eq!(kind_for_minutes(43_200), WindowKind::Monthly);
        assert_eq!(window_id_for_minutes(3000), "3000m");
        assert_eq!(instant_ms(&json!(1_700_000_000)), Some(1_700_000_000_000));
        assert_eq!(
            instant_ms(&json!(1_700_000_000_000_i64)),
            Some(1_700_000_000_000)
        );
        assert_eq!(instant_ms(&json!(-5)), None);
        assert_eq!(clamp_pct(f64::NAN), None);
    }
}
