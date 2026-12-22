//! Compact, strictly content-free usage & limits snapshot shared across Tamma's
//! in-app mini-widget, macOS WidgetKit/Menu Bar, Windows WPF/Adaptive Card,
//! iOS WidgetKit, and Android Glance widgets.
//!
//! Privacy invariant: a [`WidgetSnapshotV1`] is visible on lock screens and
//! desktops, so it NEVER contains prompts, message text, thread titles, repo
//! names, file paths, emails, credentials, or raw error stacks.

use std::cmp::Ordering;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::turn_usage::Totals;

/// Schema version for `widget-snapshot.v1.json`.
pub const WIDGET_SNAPSHOT_VERSION: u32 = 1;

/// Filename inside `<state_root>` where `tammad` persists the latest snapshot.
pub const WIDGET_SNAPSHOT_FILENAME: &str = "widget-snapshot.v1.json";

/// Threshold (percentage remaining) at or below which an active account is marked `low`.
pub const LOW_REMAINING_THRESHOLD: u8 = 25;

/// Snapshot age after which freshness degrades from `live` to `stale`.
pub const SNAPSHOT_STALE_AFTER_MS: i64 = 10 * 60_000;

/// Freshness state of a widget snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetFreshness {
    Live,
    Stale,
    Offline,
}

/// Visual state of a single account in widget surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetAccountState {
    Active,
    Low,
    Exhausted,
    Unknown,
}

/// Basis of the API-equivalent spend figures shown in widgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSpendBasis {
    ApiEquivalent,
    Estimated,
    NotReported,
}

/// Per-model weekly quota reading for widget surfaces (content-free).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetModelLimit {
    pub model: String,
    pub label: String,
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
}

/// Compact per-account quota reading for widget surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetAccount {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub state: WidgetAccountState,
    /// Remaining quota share (`0..=100`). `None` when unknown — NEVER rendered as `0%`.
    pub remaining_percent: Option<u8>,
    /// Used quota share (`0.0..=100.0`) when known.
    pub used_percent: Option<f64>,
    /// Plain window label (`5h`, `daily`, `weekly`, `monthly`, `other`) when known.
    pub window_label: Option<String>,
    /// Next quota reset instant (Unix ms) when known.
    pub resets_at_ms: Option<i64>,
    /// True when the account's quota reading is stale.
    pub stale: bool,
    /// Per-model weekly limits reported by the provider (e.g. Claude `Opus weekly`, `Sonnet weekly`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_weekly_limits: Vec<WidgetModelLimit>,
}

/// Compact API-equivalent spend and token rollup for Today (24h) and 7-day windows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetSpend {
    pub today_usd: f64,
    pub week_usd: f64,
    pub today_tokens: u64,
    pub week_tokens: u64,
    pub basis: WidgetSpendBasis,
    /// Clamped ratio `today_usd / week_usd` (`0.0..=1.0`) for the summary progress bar.
    pub today_share_of_week: f64,
}

/// Version 1 widget snapshot contract shared across all 5 widget platforms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidgetSnapshotV1 {
    pub version: u32,
    pub generated_at_ms: i64,
    pub freshness: WidgetFreshness,
    /// Mean remaining percentage across reporting accounts (`None` when none report).
    pub pooled_remaining_percent: Option<u8>,
    /// Soonest upcoming reset instant across reporting accounts (Unix ms).
    pub next_reset_at_ms: Option<i64>,
    pub accounts: Vec<WidgetAccount>,
    pub spend: WidgetSpend,
}

/// Builds a strictly content-free [`WidgetSnapshotV1`] from `ProviderHub::quota_snapshot`
/// account JSON views and today/7-day [`Totals`].
pub fn build_widget_snapshot(
    raw_accounts: &[Value],
    today: &Totals,
    week: &Totals,
    now_ms: i64,
) -> WidgetSnapshotV1 {
    let mut accounts: Vec<WidgetAccount> = raw_accounts
        .iter()
        .filter(|row| row.get("enabled").and_then(Value::as_bool).unwrap_or(true))
        .filter_map(|row| parse_account_row(row, now_ms))
        .collect();

    sort_accounts(&mut accounts);

    let reporting: Vec<u8> = accounts
        .iter()
        .filter_map(|a| a.remaining_percent)
        .collect();
    let pooled_remaining_percent = if reporting.is_empty() {
        None
    } else {
        let sum: u64 = reporting.iter().map(|&p| u64::from(p)).sum();
        Some(
            (sum as f64 / reporting.len() as f64)
                .round()
                .clamp(0.0, 100.0) as u8,
        )
    };

    let next_reset_at_ms = accounts
        .iter()
        .filter_map(|a| a.resets_at_ms)
        .filter(|&ts| ts > now_ms)
        .min()
        .or_else(|| accounts.iter().filter_map(|a| a.resets_at_ms).min());

    let any_stale = accounts.iter().any(|a| a.stale);
    let freshness = if any_stale {
        WidgetFreshness::Stale
    } else {
        WidgetFreshness::Live
    };

    let spend = build_spend(today, week);

    WidgetSnapshotV1 {
        version: WIDGET_SNAPSHOT_VERSION,
        generated_at_ms: now_ms,
        freshness,
        pooled_remaining_percent,
        next_reset_at_ms,
        accounts,
        spend,
    }
}

fn parse_account_row(row: &Value, now_ms: i64) -> Option<WidgetAccount> {
    let id = row.get("instance_id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let projection = row.get("projection");
    let provider = projection
        .and_then(|p| p.get("provider"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_lowercase();
    let raw_label = projection
        .and_then(|p| p.get("account"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(id);
    let label = sanitize_label(raw_label);

    let limits = row.get("limits");
    let limit_state = limits
        .and_then(|l| l.get("state"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let used_percent = limits
        .and_then(|l| l.get("used_pct"))
        .and_then(Value::as_f64)
        .map(|u| u.clamp(0.0, 100.0));
    let window_label = limits
        .and_then(|l| l.get("window"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let resets_at_ms = limits
        .and_then(|l| l.get("resets_at_ms"))
        .and_then(Value::as_i64);
    let limit_stale = limits
        .and_then(|l| l.get("stale"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let row_stale = row.get("stale").and_then(Value::as_bool).unwrap_or(false);
    let checked_at_ms = limits
        .and_then(|l| l.get("checked_at_ms"))
        .and_then(Value::as_i64)
        .or_else(|| row.get("checked_at_ms").and_then(Value::as_i64))
        .filter(|&t| t > 0);
    let age_stale =
        checked_at_ms.is_some_and(|t| now_ms.saturating_sub(t) > SNAPSHOT_STALE_AFTER_MS);
    let stale = limit_stale || row_stale || age_stale;

    // Only a whole-account hard block marks the account exhausted in the widget; a model-scoped
    // block (e.g. Opus weekly) leaves the rest of the account active.
    let hard_blocked = row
        .get("hard_block")
        .is_some_and(|v| !v.is_null() && v.get("model").is_none_or(Value::is_null));

    let (state, remaining_percent) = if limit_state == "out" || hard_blocked {
        // Never fabricate 0% when utilization was not reported.
        let rem = used_percent.map(|used| (100.0 - used).round().clamp(0.0, 100.0) as u8);
        (WidgetAccountState::Exhausted, rem)
    } else if let Some(used) = used_percent {
        let rem = (100.0 - used).round().clamp(0.0, 100.0) as u8;
        let state = if rem == 0 {
            WidgetAccountState::Exhausted
        } else if limit_state == "near" || rem <= LOW_REMAINING_THRESHOLD {
            WidgetAccountState::Low
        } else {
            WidgetAccountState::Active
        };
        (state, Some(rem))
    } else {
        (WidgetAccountState::Unknown, None)
    };

    let is_claude = matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "claude" | "claude-code" | "claude_code" | "claudeagent" | "claude-agent"
    );
    let mut model_weekly_limits: Vec<WidgetModelLimit> = if is_claude {
        row.get("windows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|w| {
                let scope = w
                    .get("model_scope")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| crate::probers::is_valid_claude_model_scope(s))?;
                let kind = w.get("kind").and_then(Value::as_str).unwrap_or("");
                if !kind.eq_ignore_ascii_case("weekly") {
                    return None;
                }
                let used = w
                    .get("used_percent")
                    .and_then(Value::as_f64)
                    .filter(|u| u.is_finite())
                    .map(|u| u.clamp(0.0, 100.0))?;
                let resets = w.get("resets_at_ms").and_then(Value::as_i64);
                // Always derive the display label from the validated Claude scope so untrusted
                // provider labels can never leak into the lock-screen snapshot.
                Some(WidgetModelLimit {
                    model: scope.to_owned(),
                    label: crate::probers::claude_weekly_label(scope),
                    used_percent: used,
                    resets_at_ms: resets,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    model_weekly_limits.sort_by(|a, b| a.model.cmp(&b.model));

    Some(WidgetAccount {
        id: id.to_owned(),
        provider,
        label,
        state,
        remaining_percent,
        used_percent,
        window_label,
        resets_at_ms,
        stale,
        model_weekly_limits,
    })
}

/// Keeps display labels concise and free of newlines or control characters.
fn sanitize_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    let mut out = String::new();
    for ch in cleaned.chars().take(48) {
        out.push(ch);
    }
    if out.is_empty() {
        "Account".to_owned()
    } else {
        out
    }
}

fn account_tier(state: WidgetAccountState) -> u8 {
    match state {
        WidgetAccountState::Active | WidgetAccountState::Low => 0,
        WidgetAccountState::Unknown => 1,
        WidgetAccountState::Exhausted => 2,
    }
}

fn sort_accounts(accounts: &mut [WidgetAccount]) {
    accounts.sort_by(|a, b| {
        let tier_ord = account_tier(a.state).cmp(&account_tier(b.state));
        if tier_ord != Ordering::Equal {
            return tier_ord;
        }
        if account_tier(a.state) == 0 {
            let reset_ord = match (a.resets_at_ms, b.resets_at_ms) {
                (Some(ra), Some(rb)) => ra.cmp(&rb),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            if reset_ord != Ordering::Equal {
                return reset_ord;
            }
        }
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn build_spend(today: &Totals, week: &Totals) -> WidgetSpend {
    let round_cents = |micros: i64| -> f64 {
        let usd = micros.max(0) as f64 / 1_000_000.0;
        (usd * 100.0).round() / 100.0
    };
    let today_usd = round_cents(today.equivalent_cost_micros);
    let week_usd = round_cents(week.equivalent_cost_micros);

    let sum_tokens = |t: &Totals| -> u64 {
        t.tokens
            .input
            .saturating_add(t.tokens.output)
            .saturating_add(t.tokens.cache_read)
            .saturating_add(t.tokens.cache_write)
            .saturating_add(t.tokens.reasoning)
    };
    let today_tokens = sum_tokens(today);
    let week_tokens = sum_tokens(week);

    let basis = if (week.turns == 0 && today.turns == 0)
        || (week.cost_known_turns == 0 && today.cost_known_turns == 0)
    {
        WidgetSpendBasis::NotReported
    } else if week.estimated_turns > 0
        || week.incomplete_pricing_turns > 0
        || week.price_unknown_turns > 0
        || today.estimated_turns > 0
    {
        WidgetSpendBasis::Estimated
    } else {
        WidgetSpendBasis::ApiEquivalent
    };

    let today_share_of_week = if week_usd > 0.0 {
        (today_usd / week_usd).clamp(0.0, 1.0)
    } else if today_usd > 0.0 {
        1.0
    } else {
        0.0
    };

    WidgetSpend {
        today_usd,
        week_usd,
        today_tokens,
        week_tokens,
        basis,
        today_share_of_week,
    }
}

/// Path to the widget snapshot file inside `state_root`.
pub fn widget_snapshot_path(state_root: &Path) -> PathBuf {
    state_root.join(WIDGET_SNAPSHOT_FILENAME)
}

/// Atomically writes `widget-snapshot.v1.json` into `state_root` (mode `0600` on Unix).
pub fn write_widget_snapshot_atomic(
    state_root: &Path,
    snapshot: &WidgetSnapshotV1,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(state_root)?;
    let target = widget_snapshot_path(state_root);
    let bytes = serde_json::to_vec_pretty(snapshot)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = state_root.join(format!(
        ".{WIDGET_SNAPSHOT_FILENAME}.{}.tmp",
        uuid::Uuid::new_v4()
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }

    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(target)
}

/// Reads the cached `widget-snapshot.v1.json` from `state_root`, marking `freshness = Offline`
/// if requested by a fallback reader when the daemon is unreachable.
pub fn read_widget_snapshot(state_root: &Path, mark_offline: bool) -> Option<WidgetSnapshotV1> {
    let bytes = fs::read(widget_snapshot_path(state_root)).ok()?;
    let mut snap: WidgetSnapshotV1 = serde_json::from_slice(&bytes).ok()?;
    if snap.version != WIDGET_SNAPSHOT_VERSION {
        return None;
    }
    if mark_offline {
        snap.freshness = WidgetFreshness::Offline;
    }
    Some(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account_json(
        id: &str,
        provider: &str,
        label: &str,
        state: &str,
        used_pct: Option<f64>,
        resets_at_ms: Option<i64>,
        stale: bool,
    ) -> Value {
        json!({
            "instance_id": id,
            "enabled": true,
            "stale": stale,
            "checked_at_ms": 1_000_000,
            "projection": {
                "provider": provider,
                "account": label,
            },
            "limits": {
                "state": state,
                "used_pct": used_pct,
                "window": "5h",
                "resets_at_ms": resets_at_ms,
                "stale": stale,
                "checked_at_ms": 1_000_000,
            }
        })
    }

    #[test]
    fn sorts_active_by_soonest_reset_then_unknown_then_exhausted() {
        let now = 1_000_000;
        let rows = vec![
            account_json(
                "a-out",
                "antigravity",
                "Antigravity",
                "out",
                Some(100.0),
                Some(now + 100),
                false,
            ),
            account_json("k-unk", "kimi", "Kimi", "unknown", None, None, false),
            account_json(
                "c-later",
                "codex",
                "Codex",
                "ok",
                Some(58.0),
                Some(now + 5_000),
                false,
            ),
            account_json(
                "cl-soon",
                "claude",
                "Claude Max",
                "ok",
                Some(22.0),
                Some(now + 1_000),
                false,
            ),
            account_json(
                "z-low",
                "zai",
                "Z.ai",
                "near",
                Some(85.0),
                Some(now + 500),
                false,
            ),
        ];
        let mut today = Totals {
            turns: 4,
            cost_known_turns: 4,
            equivalent_cost_micros: 2_490_000,
            ..Default::default()
        };
        today.tokens.input = 300_000;
        today.tokens.output = 112_000;

        let mut week = Totals {
            turns: 30,
            cost_known_turns: 30,
            equivalent_cost_micros: 18_400_000,
            ..Default::default()
        };
        week.tokens.input = 2_500_000;
        week.tokens.output = 600_000;

        let snap = build_widget_snapshot(&rows, &today, &week, now);
        assert_eq!(snap.version, 1);
        assert_eq!(snap.freshness, WidgetFreshness::Live);

        let ids: Vec<&str> = snap.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["z-low", "cl-soon", "c-later", "k-unk", "a-out"]);

        // Unknown is NEVER 0%
        let kimi = snap.accounts.iter().find(|a| a.id == "k-unk").unwrap();
        assert_eq!(kimi.state, WidgetAccountState::Unknown);
        assert_eq!(kimi.remaining_percent, None);

        // Exhausted is 0%
        let agy = snap.accounts.iter().find(|a| a.id == "a-out").unwrap();
        assert_eq!(agy.state, WidgetAccountState::Exhausted);
        assert_eq!(agy.remaining_percent, Some(0));

        // Pooled across reporting (15, 78, 42, 0 -> avg 33.75 -> 34)
        assert_eq!(snap.pooled_remaining_percent, Some(34));
        assert_eq!(snap.next_reset_at_ms, Some(now + 100));

        assert!((snap.spend.today_usd - 2.49).abs() < 1e-6);
        assert!((snap.spend.week_usd - 18.40).abs() < 1e-6);
        assert_eq!(snap.spend.today_tokens, 412_000);
        assert_eq!(snap.spend.week_tokens, 3_100_000);
        assert_eq!(snap.spend.basis, WidgetSpendBasis::ApiEquivalent);
    }

    #[test]
    fn atomic_write_and_offline_read_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let snap = build_widget_snapshot(&[], &Totals::default(), &Totals::default(), 42_000);
        let written = write_widget_snapshot_atomic(dir.path(), &snap).unwrap();
        assert!(written.is_file());
        let live = read_widget_snapshot(dir.path(), false).unwrap();
        assert_eq!(live.freshness, WidgetFreshness::Live);
        let offline = read_widget_snapshot(dir.path(), true).unwrap();
        assert_eq!(offline.freshness, WidgetFreshness::Offline);
    }

    #[test]
    fn extracts_per_model_weekly_limits_and_omits_missing_numbers() {
        let now = 1_000_000;
        let row = json!({
            "instance_id": "claude-max",
            "projection": { "provider": "claude", "account": "Claude Max" },
            "limits": {
                "state": "ok",
                "used_pct": 40.0,
                "window": "weekly",
                "resets_at_ms": now + 10_000,
                "stale": false
            },
            "windows": [
                { "id": "weekly", "kind": "weekly", "label": "Weekly", "used_percent": 40.0, "resets_at_ms": now + 10_000 },
                { "id": "weekly:sonnet", "kind": "weekly", "label": "Sonnet weekly", "model_scope": "sonnet", "used_percent": 22.5, "resets_at_ms": null },
                { "id": "weekly:opus", "kind": "weekly", "label": "Untrusted ACP private text", "model_scope": "opus", "used_percent": 88.0, "resets_at_ms": now + 20_000 },
                { "id": "weekly:haiku", "kind": "weekly", "label": "Haiku weekly", "model_scope": "haiku", "used_percent": null, "resets_at_ms": now + 30_000 },
                { "id": "session:opus", "kind": "session", "label": "Opus 5h", "model_scope": "opus", "used_percent": 10.0, "resets_at_ms": now + 5_000 }
            ]
        });
        let snap = build_widget_snapshot(
            &[
                row,
                json!({
                    "instance_id": "acp-other",
                    "projection": { "provider": "acp", "account": "ACP" },
                    "limits": { "state": "ok", "used_pct": 10.0, "window": "weekly", "resets_at_ms": now + 10_000, "stale": false },
                    "windows": [
                        { "id": "weekly:secret", "kind": "weekly", "label": "Private prompt text", "model_scope": "opus", "used_percent": 50.0, "resets_at_ms": now + 10_000 }
                    ]
                }),
            ],
            &Totals::default(),
            &Totals::default(),
            now,
        );
        assert_eq!(snap.accounts.len(), 2);
        let claude = snap.accounts.iter().find(|a| a.id == "claude-max").unwrap();
        assert_eq!(
            claude.model_weekly_limits,
            vec![
                WidgetModelLimit {
                    model: "opus".into(),
                    label: "Opus weekly".into(),
                    used_percent: 88.0,
                    resets_at_ms: Some(now + 20_000),
                },
                WidgetModelLimit {
                    model: "sonnet".into(),
                    label: "Sonnet weekly".into(),
                    used_percent: 22.5,
                    resets_at_ms: None,
                },
            ]
        );
        // Non-Claude providers never project arbitrary model labels into the lock-screen snapshot.
        let acp = snap.accounts.iter().find(|a| a.id == "acp-other").unwrap();
        assert!(acp.model_weekly_limits.is_empty());
    }

    #[test]
    fn opus_only_hard_block_stays_active_and_unknown_exhausted_keeps_none_remaining() {
        let now = 1_000_000;
        let claude_opus_blocked = json!({
            "instance_id": "claude-max",
            "projection": { "provider": "claude", "account": "Claude Max" },
            "limits": {
                "state": "ok",
                "used_pct": 40.0,
                "window": "weekly",
                "resets_at_ms": now + 10_000,
                "stale": false
            },
            "hard_block": {
                "window_id": "weekly:opus",
                "kind": "weekly",
                "model": "opus",
                "resets_at_ms": now + 20_000,
                "observed_at_ms": now - 100,
                "source": "turn_error"
            },
            "windows": [
                { "id": "weekly:opus", "kind": "weekly", "label": "Opus weekly", "model_scope": "opus", "used_percent": 100.0, "resets_at_ms": now + 20_000 }
            ]
        });
        let exhausted_no_pct = json!({
            "instance_id": "claude-out",
            "projection": { "provider": "claude", "account": "Claude Out" },
            "limits": {
                "state": "out",
                "used_pct": null,
                "window": "weekly",
                "resets_at_ms": now + 30_000,
                "stale": false
            },
            "hard_block": {
                "window_id": "weekly",
                "kind": "weekly",
                "model": null,
                "resets_at_ms": now + 30_000,
                "observed_at_ms": now - 100,
                "source": "turn_error"
            }
        });
        let snap = build_widget_snapshot(
            &[claude_opus_blocked, exhausted_no_pct],
            &Totals::default(),
            &Totals::default(),
            now,
        );
        let max = snap.accounts.iter().find(|a| a.id == "claude-max").unwrap();
        assert_eq!(max.state, WidgetAccountState::Active);
        assert_eq!(max.remaining_percent, Some(60));
        let out = snap.accounts.iter().find(|a| a.id == "claude-out").unwrap();
        assert_eq!(out.state, WidgetAccountState::Exhausted);
        assert_eq!(out.remaining_percent, None);
        // Pooled remaining uses only reporting accounts (60%), never fabricating 0% for unknown.
        assert_eq!(snap.pooled_remaining_percent, Some(60));
    }
}
