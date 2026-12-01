//! Account limits: when each account runs out, and when it comes back.
//!
//! [`crate::usage`] keeps the raw readings (probe windows, passive headers, local plan caps and
//! hard blocks). This module turns them into one plain answer per account ([`LimitStatus`]):
//! how much is used, which window binds, the exact or estimated reset time, and whether the
//! reading is fresh enough to act on. It also reads reset times out of limit errors and
//! headers for providers that only tell us when a request fails.
//!
//! Re-check rules (never trust a stored "out until X" or "90% used" blindly):
//!
//! * a reading older than [`STALE_AFTER_MS`] is re-checked before routing acts on it;
//! * a stored reset time that has passed is re-checked right away (the account is neither
//!   assumed back nor assumed still out);
//! * each account is re-checked at most once every [`RECHECK_MIN_GAP_MS`] — a quiet usage
//!   read where the provider has one, otherwise one small real turn (the recovery trial).

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::usage::{PlanLimit, Provenance, UsageState, UsageWindow, WindowKind};

/// An account at or above this share of its binding window is "nearly used up". Routing
/// avoids it for long tasks when another account can run, and the UI shows a warning badge.
pub const NEAR_PCT: f64 = 90.0;
/// A reading older than this is re-checked before an "out" or "nearly used up" verdict is
/// acted on.
pub const STALE_AFTER_MS: i64 = 10 * 60_000;
/// At most one re-check (usage read or recovery trial) per account in this span.
pub const RECHECK_MIN_GAP_MS: i64 = 5 * 60_000;
/// A reset observed within this span after its expected time counts as on schedule.
pub const SCHEDULE_GRACE_MS: i64 = 2 * 60_000;

/// How trustworthy a reset time is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetSource {
    /// Reported by the provider as an instant (or an offset from now).
    Exact,
    /// Inferred: a local time with no zone, a clock time, a local plan cap, or a cycle.
    Estimated,
    /// The provider did not say.
    Unknown,
}

/// The account's limit state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitState {
    Ok,
    /// At or above [`NEAR_PCT`].
    Near,
    /// Used up (a verified limit error or a window at 100%).
    Out,
    /// No reading (or the last reading expired with its window).
    Unknown,
}

/// How a reset was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetDetection {
    /// At (or after) the expected reset time.
    Scheduled,
    /// Before the expected reset time (plan change, manual reset, a window that rolled early).
    Early,
}

impl ResetDetection {
    /// Scheduled when the expected reset time (if any) has passed at `observed_ms`.
    pub fn at(expected_ms: Option<i64>, observed_ms: i64) -> Self {
        match expected_ms {
            Some(r) if r > observed_ms + SCHEDULE_GRACE_MS => ResetDetection::Early,
            _ => ResetDetection::Scheduled,
        }
    }
}

/// A reset time read from an error message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetHint {
    pub resets_at_ms: Option<i64>,
    pub source: ResetSource,
    /// "resets in the next cycle": the reset time is the window's next renewal.
    pub next_cycle: bool,
}

/// Plain window name: `5h`, `daily`, `weekly`, `monthly` or `other`.
pub fn window_name(kind: WindowKind, mins: Option<u32>) -> &'static str {
    match (kind, mins) {
        (WindowKind::Session, _) | (_, Some(300)) => "5h",
        (WindowKind::Daily, _) => "daily",
        (WindowKind::Weekly, _) => "weekly",
        (WindowKind::Monthly, _) => "monthly",
        _ => "other",
    }
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static limit pattern"))
}

const DAY_MS: i64 = 86_400_000;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Howard Hinnant's algorithm (proleptic Gregorian).
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    let valid = (1..=12).contains(&mo)
        && (1..=31).contains(&d)
        && (0..=23).contains(&h)
        && (0..=59).contains(&mi)
        && (0..=60).contains(&s)
        && (1970..=9999).contains(&y);
    valid.then(|| days_from_civil(y, mo, d) * DAY_MS + ((h * 60 + mi) * 60 + s) * 1000)
}

fn num(c: Option<regex::Match<'_>>) -> Option<i64> {
    c.and_then(|m| m.as_str().parse().ok())
}

/// `Z`, `UTC`, `GMT`, `+08:00`, `-0500` → seconds east of UTC.
fn zone_offset_secs(raw: &str) -> Option<i64> {
    let z = raw.trim();
    if z.eq_ignore_ascii_case("z") || z.eq_ignore_ascii_case("utc") || z.eq_ignore_ascii_case("gmt")
    {
        return Some(0);
    }
    let sign = match z.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = z[1..].chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 4 {
        return None;
    }
    let h: i64 = digits[..2].parse().ok()?;
    let m: i64 = digits[2..].parse().ok()?;
    Some(sign * (h * 3600 + m * 60))
}

fn to_24h(hour: i64, ampm: Option<&str>) -> Option<i64> {
    match ampm.map(str::to_ascii_lowercase).as_deref() {
        None => (0..=23).contains(&hour).then_some(hour),
        Some("am") => (1..=12).contains(&hour).then_some(hour % 12),
        Some("pm") => (1..=12).contains(&hour).then_some(hour % 12 + 12),
        _ => None,
    }
}

fn month_index(name: &str) -> Option<i64> {
    let n = name.get(..3)?.to_ascii_lowercase();
    [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|m| *m == n)
    .map(|i| i as i64 + 1)
}

/// Reads a reset time out of a limit error message. Times with no zone are read as UTC and
/// marked [`ResetSource::Estimated`]; the next re-check replaces them with the provider's own
/// reading where one exists.
///
/// Understood shapes (case-insensitive):
/// * `…|1764650365` (Claude Code's epoch suffix, seconds or milliseconds) — exact;
/// * `resets at 2026-12-01 23:39:25`, `…T23:39:25Z`, `… +08:00`, `… UTC` — exact with a zone;
/// * `try again at Dec 3rd, 2026 5:31 PM` — estimated;
/// * `resets in 3h 20m`, `try again in 2 days 3 hours 4 minutes`, `retry after 45 seconds` —
///   exact (an offset from now);
/// * `resets 3pm`, `resets at 11:39pm`, `try again at 23:39` — the next such clock time,
///   estimated;
/// * `will reset in the next cycle` / `next billing period` — no time, `next_cycle`.
pub fn reset_from_text(text: &str, now_ms: i64) -> Option<ResetHint> {
    static EPOCH: OnceLock<Regex> = OnceLock::new();
    static CONTEXT: OnceLock<Regex> = OnceLock::new();
    static ISO: OnceLock<Regex> = OnceLock::new();
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static REL: OnceLock<Regex> = OnceLock::new();
    static REL_PART: OnceLock<Regex> = OnceLock::new();
    static CLOCK: OnceLock<Regex> = OnceLock::new();
    static CYCLE: OnceLock<Regex> = OnceLock::new();

    let exact = |ms: i64| ResetHint {
        resets_at_ms: Some(ms),
        source: ResetSource::Exact,
        next_cycle: false,
    };
    let estimated = |ms: i64| ResetHint {
        resets_at_ms: Some(ms),
        source: ResetSource::Estimated,
        next_cycle: false,
    };

    if let Some(c) = re(&EPOCH, r"\|\s*(\d{10}|\d{13})\b").captures(text) {
        let v: i64 = c[1].parse().ok()?;
        return Some(exact(if c[1].len() == 13 { v } else { v * 1000 }));
    }
    let context = re(
        &CONTEXT,
        r"(?i)\b(reset|resets|try again|retry|available again|available at|until|renew|renews)\b",
    );
    if !context.is_match(text) {
        return None;
    }
    if let Some(c) = re(
        &ISO,
        r"(?i)\b(\d{4})-(\d{2})-(\d{2})[T ](\d{1,2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?\s*(Z|UTC|GMT|[+-]\d{2}:?\d{2})?",
    )
    .captures(text)
    {
        let ms = civil_ms(
            num(c.get(1))?,
            num(c.get(2))?,
            num(c.get(3))?,
            num(c.get(4))?,
            num(c.get(5))?,
            num(c.get(6)).unwrap_or(0),
        )?;
        return Some(match c.get(7).and_then(|z| zone_offset_secs(z.as_str())) {
            Some(off) => exact(ms - off * 1000),
            None => estimated(ms),
        });
    }
    if let Some(c) = re(
        &NAMED,
        r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(\d{4})(?:,?\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?)?",
    )
    .captures(text)
    {
        let hour = match c.get(4) {
            Some(h) => to_24h(h.as_str().parse().ok()?, c.get(6).map(|m| m.as_str()))?,
            None => 0,
        };
        let ms = civil_ms(
            num(c.get(3))?,
            month_index(&c[1])?,
            num(c.get(2))?,
            hour,
            num(c.get(5)).unwrap_or(0),
            0,
        )?;
        return Some(estimated(ms));
    }
    if let Some(c) = re(
        &REL,
        r"(?i)\b(?:in|after)\s+((?:\d+(?:\.\d+)?\s*(?:days?|d|hours?|hrs?|hr|h|minutes?|mins?|min|m|seconds?|secs?|sec|s)\b[\s,]*(?:and\s+)?)+)",
    )
    .captures(text)
    {
        let mut total = 0f64;
        for p in re(
            &REL_PART,
            r"(?i)(\d+(?:\.\d+)?)\s*(days?|d|hours?|hrs?|hr|h|minutes?|mins?|min|m|seconds?|secs?|sec|s)\b",
        )
        .captures_iter(&c[1])
        {
            let v: f64 = p[1].parse().ok()?;
            let unit = p[2].to_ascii_lowercase();
            let ms = match unit.as_bytes().first() {
                Some(b'd') => 86_400_000.0,
                Some(b'h') => 3_600_000.0,
                Some(b'm') => 60_000.0,
                _ => 1_000.0,
            };
            total += v * ms;
        }
        if total > 0.0 && total.is_finite() {
            return Some(exact(now_ms + total as i64));
        }
    }
    if let Some(c) = re(
        &CLOCK,
        r"(?i)\b(?:resets?|try again|available again|until)\s+(?:at\s+)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b",
    )
    .captures(text)
    {
        let ampm = c.get(3).map(|m| m.as_str());
        // A bare number is a clock time only with a minute part or am/pm.
        if ampm.is_some() || c.get(2).is_some() {
            let hour = to_24h(c[1].parse().ok()?, ampm)?;
            let minute = num(c.get(2)).unwrap_or(0);
            if (0..=59).contains(&minute) {
                let day_start = now_ms.div_euclid(DAY_MS) * DAY_MS;
                let mut at = day_start + (hour * 60 + minute) * 60_000;
                if at <= now_ms {
                    at += DAY_MS;
                }
                return Some(estimated(at));
            }
        }
    }
    if re(
        &CYCLE,
        r"(?i)\bnext\s+(?:billing\s+|usage\s+|quota\s+)?(?:cycle|period|month|window)\b",
    )
    .is_match(text)
    {
        return Some(ResetHint {
            resets_at_ms: None,
            source: ResetSource::Unknown,
            next_cycle: true,
        });
    }
    None
}

/// One reset header value: seconds from now, an epoch (seconds or milliseconds), a Go-style
/// duration, RFC 3339 or an HTTP date.
pub fn parse_reset_value(raw: &str, now_ms: i64) -> Option<i64> {
    let raw = raw.trim();
    if let Ok(v) = raw.parse::<f64>() {
        if !v.is_finite() || v < 0.0 {
            return None;
        }
        return Some(if v >= 1e12 {
            v as i64
        } else if v >= 1e9 {
            (v * 1000.0) as i64
        } else {
            now_ms + (v * 1000.0) as i64
        });
    }
    if let Ok(t) = time::OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc2822)
    {
        return i64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok();
    }
    crate::usage::parse_reset(raw, now_ms)
}

/// The reset instant carried by limit-response headers: `retry-after`, then Anthropic's
/// unified reset, then the `x-ratelimit-reset*` / `ratelimit-reset` family (the latest one
/// whose remaining count is zero, else the latest one).
pub fn reset_from_headers(headers: &[(String, String)], now_ms: i64) -> Option<i64> {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    for name in [
        "retry-after",
        "anthropic-ratelimit-unified-reset",
        "x-ratelimit-reset",
        "ratelimit-reset",
    ] {
        if let Some(at) = get(name).and_then(|v| parse_reset_value(v, now_ms)) {
            return Some(at);
        }
    }
    let mut exhausted = None::<i64>;
    let mut any = None::<i64>;
    for (k, v) in headers {
        let k = k.to_ascii_lowercase();
        let Some(at) = (k.starts_with("x-ratelimit-reset-")
            || (k.starts_with("anthropic-ratelimit-") && k.ends_with("-reset")))
        .then(|| parse_reset_value(v, now_ms))
        .flatten() else {
            continue;
        };
        any = Some(any.map_or(at, |a| a.max(at)));
        let remaining = if let Some(unit) = k.strip_prefix("x-ratelimit-reset-") {
            get(&format!("x-ratelimit-remaining-{unit}"))
        } else {
            get(&k.replace("-reset", "-remaining"))
        };
        if remaining.and_then(|r| r.trim().parse::<f64>().ok()) == Some(0.0) {
            exhausted = Some(exhausted.map_or(at, |a| a.max(at)));
        }
    }
    exhausted.or(any)
}

/// One account's limits, as shown and as routing uses them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitStatus {
    pub state: LimitState,
    /// Share of the binding window used, when known.
    pub used_pct: Option<f64>,
    /// `5h`, `daily`, `weekly`, `monthly` or `other`.
    pub window: Option<String>,
    pub window_id: Option<String>,
    pub resets_at_ms: Option<i64>,
    pub source: ResetSource,
    /// When the reading was taken.
    pub checked_at_ms: Option<i64>,
    /// The reading is older than [`STALE_AFTER_MS`] (or the last check failed).
    pub stale: bool,
    /// A stored reset time has passed, or the reading is stale while the account is out or
    /// nearly used up: re-check before acting on it.
    pub recheck_due: bool,
}

fn window_source(w: &UsageWindow) -> ResetSource {
    match (w.provenance, w.resets_at_ms) {
        (_, None) => ResetSource::Unknown,
        (Provenance::LocalPlanLimit, Some(_)) => ResetSource::Estimated,
        _ => ResetSource::Exact,
    }
}

/// The account's limits at `now_ms`.
pub fn status(u: &UsageState, limits: &[PlanLimit], now_ms: i64) -> LimitStatus {
    let checked = [
        u.last_success_ms,
        u.passive_observed_ms,
        u.samples.last().map(|s| s.at_ms),
    ]
    .into_iter()
    .flatten()
    .max();
    if let Some(b) = &u.hard_block {
        let window = b
            .window_id
            .as_ref()
            .and_then(|id| u.upstream.get(id).or_else(|| u.passive.get(id)));
        let name = b
            .kind
            .map(|k| window_name(k, window.and_then(|w| w.window_duration_mins)))
            .filter(|n| *n != "other")
            .map(str::to_owned);
        let source = b.reset_source.unwrap_or(if b.resets_at_ms.is_some() {
            ResetSource::Exact
        } else {
            ResetSource::Unknown
        });
        let seen = b.observed_at_ms.max(checked.unwrap_or(i64::MIN));
        let stale = u.stale || now_ms - seen > STALE_AFTER_MS;
        let passed = b.resets_at_ms.is_some_and(|r| r <= now_ms);
        return LimitStatus {
            state: LimitState::Out,
            used_pct: Some(100.0),
            window: name,
            window_id: b.window_id.clone(),
            resets_at_ms: b.resets_at_ms,
            source: if b.resets_at_ms.is_some() {
                source
            } else {
                ResetSource::Unknown
            },
            checked_at_ms: Some(seen),
            stale,
            recheck_due: passed || stale || b.resets_at_ms.is_none(),
        };
    }
    // A window whose reset has passed no longer says anything about now.
    let mut expired = false;
    let binding = u
        .all_windows(limits, now_ms)
        .into_iter()
        .filter(|w| w.model_scope.is_none())
        .filter(|w| {
            let live = w.resets_at_ms.is_none_or(|r| r > now_ms)
                || w.provenance == Provenance::LocalPlanLimit;
            expired |= !live;
            live
        })
        .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent));
    let Some(w) = binding else {
        return LimitStatus {
            state: LimitState::Unknown,
            used_pct: None,
            window: None,
            window_id: None,
            resets_at_ms: None,
            source: ResetSource::Unknown,
            checked_at_ms: checked,
            stale: u.stale,
            recheck_due: expired,
        };
    };
    let stale = u.stale || checked.is_none_or(|c| now_ms - c > STALE_AFTER_MS);
    let state = if w.used_percent >= 100.0 {
        LimitState::Out
    } else if w.used_percent >= NEAR_PCT {
        LimitState::Near
    } else {
        LimitState::Ok
    };
    let name = window_name(w.kind, w.window_duration_mins);
    LimitStatus {
        state,
        used_pct: Some(w.used_percent),
        window: (name != "other").then(|| name.to_owned()),
        window_id: Some(w.id.clone()),
        resets_at_ms: w.resets_at_ms,
        source: window_source(&w),
        checked_at_ms: checked,
        stale,
        recheck_due: expired || (state != LimitState::Ok && stale),
    }
}

/// Whether the account should be re-checked now: the reading needs it
/// ([`LimitStatus::recheck_due`]) and the last re-check is at least [`RECHECK_MIN_GAP_MS`] old.
pub fn recheck_due(u: &UsageState, limits: &[PlanLimit], now_ms: i64) -> bool {
    let gap_ok = u
        .last_recheck_ms
        .is_none_or(|t| now_ms - t >= RECHECK_MIN_GAP_MS);
    gap_ok && status(u, limits, now_ms).recheck_due
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_764_630_000_000; // 2025-12-01T23:00:00Z

    fn at(s: &str) -> i64 {
        let t =
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).unwrap();
        (t.unix_timestamp_nanos() / 1_000_000) as i64
    }

    #[test]
    fn known_reset_messages() {
        let cases: &[(&str, Option<i64>, ResetSource)] = &[
            (
                "Usage limit reached for 5 hour. Your limit will reset at 2026-12-01 23:39:25",
                Some(at("2026-12-01T23:39:25Z")),
                ResetSource::Estimated,
            ),
            (
                "quota exceeded, resets at 2026-12-01T23:39:25+08:00",
                Some(at("2026-12-01T15:39:25Z")),
                ResetSource::Exact,
            ),
            (
                "limit reached; resets at 2026-12-01 23:39 UTC",
                Some(at("2026-12-01T23:39:00Z")),
                ResetSource::Exact,
            ),
            (
                "Claude AI usage limit reached|1764650365",
                Some(1_764_650_365_000),
                ResetSource::Exact,
            ),
            (
                "You've hit your usage limit. Upgrade to Pro or try again in 2 days 3 hours 4 minutes.",
                Some(NOW + ((2 * 24 + 3) * 60 + 4) * 60_000),
                ResetSource::Exact,
            ),
            (
                "rate limited: retry after 45 seconds",
                Some(NOW + 45_000),
                ResetSource::Exact,
            ),
            (
                "Weekly limit reached, resets in 3h 20m",
                Some(NOW + 200 * 60_000),
                ResetSource::Exact,
            ),
            (
                "You've hit your usage limit. Try again at Dec 3rd, 2026 5:31 PM.",
                Some(at("2026-12-03T17:31:00Z")),
                ResetSource::Estimated,
            ),
            (
                "5-hour limit reached ∙ resets 11pm",
                Some(NOW + DAY_MS),
                ResetSource::Estimated,
            ),
            (
                "5-hour limit reached ∙ resets 11:30pm",
                Some(NOW + 30 * 60_000),
                ResetSource::Estimated,
            ),
        ];
        for (text, want, source) in cases {
            let got = reset_from_text(text, NOW).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(got.resets_at_ms, *want, "{text}");
            assert_eq!(got.source, *source, "{text}");
            assert!(!got.next_cycle);
        }
        let cycle = reset_from_text("Your quota will reset in the next cycle", NOW).unwrap();
        assert!(cycle.next_cycle);
        assert_eq!(cycle.resets_at_ms, None);
        assert_eq!(cycle.source, ResetSource::Unknown);
        assert_eq!(reset_from_text("quota exhausted", NOW), None);
        assert_eq!(reset_from_text("error 2026-12-01 23:39:25", NOW), None);
    }

    #[test]
    fn known_reset_headers() {
        let h = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        assert_eq!(
            reset_from_headers(&h(&[("Retry-After", "120")]), NOW),
            Some(NOW + 120_000)
        );
        assert_eq!(
            reset_from_headers(&h(&[("retry-after", "Tue, 01 Dec 2026 23:39:25 GMT")]), NOW),
            Some(at("2026-12-01T23:39:25Z"))
        );
        assert_eq!(
            reset_from_headers(
                &h(&[("anthropic-ratelimit-unified-reset", "1764650365")]),
                NOW
            ),
            Some(1_764_650_365_000)
        );
        assert_eq!(
            reset_from_headers(&h(&[("x-ratelimit-reset", "1764650365123")]), NOW),
            Some(1_764_650_365_123)
        );
        assert_eq!(
            reset_from_headers(
                &h(&[
                    ("x-ratelimit-remaining-requests", "0"),
                    ("x-ratelimit-reset-requests", "1m30s"),
                    ("x-ratelimit-remaining-tokens", "9000"),
                    ("x-ratelimit-reset-tokens", "6m0s"),
                ]),
                NOW
            ),
            Some(NOW + 90_000)
        );
        assert_eq!(
            reset_from_headers(
                &h(&[("anthropic-ratelimit-tokens-reset", "2026-12-01T23:39:25Z")]),
                NOW
            ),
            Some(at("2026-12-01T23:39:25Z"))
        );
        assert_eq!(reset_from_headers(&h(&[("x-other", "1")]), NOW), None);
    }

    fn window(id: &str, kind: WindowKind, pct: f64, resets: Option<i64>) -> UsageWindow {
        UsageWindow {
            id: id.into(),
            kind,
            label: id.into(),
            used_percent: pct,
            resets_at_ms: resets,
            window_duration_mins: None,
            model_scope: None,
            provenance: Provenance::UpstreamProbe,
        }
    }

    #[test]
    fn status_is_stored_and_expires_with_its_window() {
        let mut u = UsageState::new(1);
        assert_eq!(status(&u, &[], NOW).state, LimitState::Unknown);
        let mut snap = crate::usage::UsageSnapshot::new(NOW);
        snap.windows = vec![
            window("session", WindowKind::Session, 93.0, Some(NOW + 3_600_000)),
            window("weekly", WindowKind::Weekly, 40.0, Some(NOW + 5 * DAY_MS)),
        ];
        u.apply_probe(snap, 1).unwrap();
        let s = status(&u, &[], NOW + 60_000);
        assert_eq!(s.state, LimitState::Near);
        assert_eq!(s.window.as_deref(), Some("5h"));
        assert_eq!(s.resets_at_ms, Some(NOW + 3_600_000));
        assert_eq!(s.source, ResetSource::Exact);
        assert!(!s.stale && !s.recheck_due);

        // Survives a save and reload.
        let back: UsageState = serde_json::from_str(&serde_json::to_string(&u).unwrap()).unwrap();
        assert_eq!(status(&back, &[], NOW + 60_000), s);

        // Stale while nearly used up: re-check, at most once per gap.
        let later = NOW + STALE_AFTER_MS + 1;
        assert!(status(&u, &[], later).recheck_due);
        assert!(recheck_due(&u, &[], later));
        u.last_recheck_ms = Some(later);
        assert!(!recheck_due(&u, &[], later + 60_000));
        assert!(recheck_due(&u, &[], later + RECHECK_MIN_GAP_MS));

        // Past its reset, the 5-hour reading says nothing; the weekly one binds.
        let s = status(&u, &[], NOW + 3_600_001);
        assert_eq!(s.state, LimitState::Ok);
        assert_eq!(s.window.as_deref(), Some("weekly"));
        assert!(s.recheck_due);

        // A block is "out" with its reset; a passed reset means re-check, not "back".
        u.record_quota_error(
            Some("session".into()),
            Some(WindowKind::Session),
            None,
            Some(NOW + 1_000),
            NOW,
        );
        let s = status(&u, &[], NOW + 2_000);
        assert_eq!(s.state, LimitState::Out);
        assert_eq!(s.resets_at_ms, Some(NOW + 1_000));
        assert!(s.recheck_due);
    }

    #[test]
    fn streamed_rate_limits_update_the_store() {
        let mut u = UsageState::new(1);
        let mut snap = crate::usage::UsageSnapshot::new(NOW);
        snap.windows = vec![window(
            "session",
            WindowKind::Session,
            10.0,
            Some(NOW + 3_600_000),
        )];
        u.apply_probe(snap, 1).unwrap();
        let seen = |id: &str, status: &str, util: Option<f64>, resets: Option<i64>| {
            crate::driver::ObservedRateLimit {
                status: status.into(),
                window_id: Some(id.into()),
                resets_at_ms: resets,
                utilization: util,
            }
        };
        u.observe_rate_limits(
            &[
                seen(
                    "session",
                    "allowed_warning",
                    Some(0.91),
                    Some(NOW + 1_800_000),
                ),
                seen("seven_day", "rejected", None, Some(NOW + 2 * DAY_MS)),
            ],
            NOW + 1,
        );
        assert_eq!(u.upstream["session"].used_percent.round(), 91.0);
        assert_eq!(u.upstream["session"].resets_at_ms, Some(NOW + 1_800_000));
        let weekly = &u.passive["seven_day"];
        assert_eq!(weekly.kind, WindowKind::Weekly);
        assert_eq!(weekly.used_percent, 100.0);
        let s = status(&u, &[], NOW + 2);
        assert_eq!(s.state, LimitState::Out);
        assert_eq!(s.window.as_deref(), Some("weekly"));
        assert_eq!(s.resets_at_ms, Some(NOW + 2 * DAY_MS));
    }

    #[test]
    fn detection_is_scheduled_or_early() {
        assert_eq!(
            ResetDetection::at(Some(NOW), NOW + 1),
            ResetDetection::Scheduled
        );
        assert_eq!(ResetDetection::at(None, NOW), ResetDetection::Scheduled);
        assert_eq!(
            ResetDetection::at(Some(NOW + 3_600_000), NOW),
            ResetDetection::Early
        );
    }
}
