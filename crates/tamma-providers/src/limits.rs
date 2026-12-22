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

use std::sync::atomic::{AtomicI64, Ordering};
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
/// A nearly-used-up window counts as reset when it falls at least this many points (and below
/// [`NEAR_PCT`]), or when its reset time passed and it moved on: a rolling window wobbling around
/// the line is not a reset.
pub const RESET_DROP_PCT: f64 = 15.0;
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

/// This machine's UTC offset in seconds, used to read reset times that carry no zone (Z.ai's
/// `2026-12-01 23:39:25`, Claude's `resets 3pm`): tools print those in local time.
static LOCAL_OFFSET_SECS: AtomicI64 = AtomicI64::new(0);

/// Captures the machine's UTC offset. Call once at startup, before any other thread starts
/// (reading the local zone is only sound while the process is single-threaded); elsewhere it
/// keeps the last captured value (UTC by default).
pub fn capture_local_offset() {
    if let Ok(off) = time::UtcOffset::current_local_offset() {
        set_local_offset_secs(i64::from(off.whole_seconds()));
    }
    set_local_zone_name(read_local_zone_name().as_deref());
}

/// This machine's IANA zone name (`America/New_York`), when it could be read. A reset time
/// printed with this name in parentheses is read with the local offset; any other name is not
/// read at all (no zone database is linked, and the local offset would be wrong for it).
static LOCAL_ZONE_NAME: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Sets this machine's zone name (startup, and tests).
pub fn set_local_zone_name(name: Option<&str>) {
    if let Ok(mut z) = LOCAL_ZONE_NAME.write() {
        *z = name.map(str::to_owned).filter(|n| !n.is_empty());
    }
}

/// `TZ`, else the `/etc/localtime` link (`…/zoneinfo/Europe/Berlin` → `Europe/Berlin`).
fn read_local_zone_name() -> Option<String> {
    let from_path = |p: &str| p.split_once("zoneinfo/").map(|(_, n)| n.to_owned());
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if tz.contains('/') {
            return Some(from_path(tz).unwrap_or_else(|| tz.to_owned()));
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    from_path(&target.to_string_lossy())
}

fn is_local_zone(name: &str) -> bool {
    LOCAL_ZONE_NAME
        .read()
        .ok()
        .and_then(|z| z.as_ref().map(|z| z.eq_ignore_ascii_case(name)))
        .unwrap_or(false)
}

/// Sets the offset used for zone-less reset times (tests and hosts that know it).
pub fn set_local_offset_secs(secs: i64) {
    if secs.abs() <= 14 * 3600 {
        LOCAL_OFFSET_SECS.store(secs, Ordering::Relaxed);
    }
}

fn local_offset_ms() -> i64 {
    LOCAL_OFFSET_SECS.load(Ordering::Relaxed) * 1000
}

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

/// Days since 1970-01-01 → `(year, month, day)` (Howard Hinnant's inverse).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The calendar year of wall-clock milliseconds (already shifted into a zone).
fn civil_year(wall_ms: i64) -> i64 {
    civil_from_days(wall_ms.div_euclid(DAY_MS)).0
}

/// `Dec 5 04:59`: an instant on this machine's clock ([`capture_local_offset`]).
pub fn local_time_label(at_ms: i64) -> String {
    local_time_label_at(at_ms, local_offset_ms())
}

/// [`local_time_label`] with an explicit UTC offset (milliseconds east of UTC).
pub fn local_time_label_at(at_ms: i64, local_ms: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let wall = at_ms + local_ms;
    let (_, m, d) = civil_from_days(wall.div_euclid(DAY_MS));
    let mins = wall.rem_euclid(DAY_MS) / 60_000;
    let month = usize::try_from(m - 1)
        .ok()
        .and_then(|i| MONTHS.get(i))
        .copied()
        .unwrap_or("?");
    format!("{month} {d} {:02}:{:02}", mins / 60, mins % 60)
}

/// The plain name of a used-up window in a sentence (`weekly`, `5-hour`, …), when known.
pub fn usage_window_word(
    window_id: Option<&str>,
    kind: Option<WindowKind>,
) -> Option<&'static str> {
    let id = window_id.unwrap_or_default().to_ascii_lowercase();
    match kind {
        Some(WindowKind::Session) => return Some("5-hour"),
        Some(WindowKind::Daily) => return Some("daily"),
        Some(WindowKind::Weekly) => return Some("weekly"),
        Some(WindowKind::Monthly) => return Some("monthly"),
        _ => {}
    }
    if id == "session" || id.contains("five") || id.contains("5h") {
        Some("5-hour")
    } else if id.contains("week") || id.contains("seven") {
        Some("weekly")
    } else if id.contains("month") {
        Some("monthly")
    } else if id.contains("day") || id.contains("daily") {
        Some("daily")
    } else {
        None
    }
}

/// What the chat says when an account is out: "Claude is out of weekly usage until Dec 5
/// 04:59." No account name or email: the provider and the window only.
pub fn out_of_usage_sentence(
    provider: &str,
    window_id: Option<&str>,
    kind: Option<WindowKind>,
    resets_at_ms: Option<i64>,
    now_ms: i64,
) -> String {
    out_of_usage_sentence_at(
        provider,
        window_id,
        kind,
        resets_at_ms,
        now_ms,
        local_offset_ms(),
    )
}

/// [`out_of_usage_sentence`] with an explicit UTC offset (milliseconds east of UTC).
pub fn out_of_usage_sentence_at(
    provider: &str,
    window_id: Option<&str>,
    kind: Option<WindowKind>,
    resets_at_ms: Option<i64>,
    now_ms: i64,
    local_ms: i64,
) -> String {
    let provider = if provider.trim().is_empty() {
        "This account"
    } else {
        provider.trim()
    };
    let usage = match usage_window_word(window_id, kind) {
        Some(w) => format!("{w} usage"),
        None => "usage".to_owned(),
    };
    match resets_at_ms.filter(|r| *r > now_ms) {
        Some(at) => format!(
            "{provider} is out of {usage} until {}.",
            local_time_label_at(at, local_ms)
        ),
        None => format!("{provider} is out of {usage}; it did not say when it resets."),
    }
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Wall-clock fields → milliseconds as if UTC (callers subtract the zone offset).
fn civil_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    let valid = (1970..=9999).contains(&y)
        && (1..=12).contains(&mo)
        && (1..=days_in_month(y, mo)).contains(&d)
        && (0..=23).contains(&h)
        && (0..=59).contains(&mi)
        && (0..=59).contains(&s);
    valid.then(|| days_from_civil(y, mo, d) * DAY_MS + ((h * 60 + mi) * 60 + s) * 1000)
}

fn num(c: Option<regex::Match<'_>>) -> Option<i64> {
    c.and_then(|m| m.as_str().parse().ok())
}

/// A trailing zone: optional spaces, then `Z`, `UTC`/`GMT`/`UT`, a US abbreviation
/// (`EST`, `PDT`, …), `±HH:MM` / `±HHMM`, or a zone name in parentheses (`(UTC)`,
/// `(America/New_York)`).
const ZONE: &str = r"(?:\s*(Z|UTC|GMT|UT|[ECMP][SD]T|[+-]\d{2}:?\d{2}|\((?:UTC|GMT|UT)\)|\([A-Za-z_]+(?:/[A-Za-z0-9_+-]+)+\)))?";

/// The zone's offset east of UTC in seconds, and whether it is exact. A zone name in
/// parentheses: `(UTC)`, `(GMT)`, `(UT)`, `(Etc/UTC)`, `(Etc/GMT)` are UTC; this machine's
/// own zone is read with the local offset (estimated: daylight saving may differ on the reset
/// day); any other name is not read (`None`), never with the local offset.
fn zone_offset(raw: &str, local_ms: i64) -> Option<(i64, bool)> {
    let z = raw.trim();
    let upper = z.to_ascii_uppercase();
    let hours = match upper.as_str() {
        "Z" | "UTC" | "GMT" | "UT" | "(UTC)" | "(GMT)" | "(UT)" | "(ETC/UTC)" | "(ETC/GMT)" => {
            Some(0)
        }
        "EST" => Some(-5),
        "EDT" | "CST" => Some(if upper == "EDT" { -4 } else { -6 }),
        "CDT" => Some(-5),
        "MST" => Some(-7),
        "MDT" => Some(-6),
        "PST" => Some(-8),
        "PDT" => Some(-7),
        _ => None,
    };
    if let Some(h) = hours {
        return Some((h * 3600, true));
    }
    if let Some(name) = z.strip_prefix('(').and_then(|n| n.strip_suffix(')')) {
        return is_local_zone(name).then_some((local_ms / 1000, false));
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
    ((0..=14).contains(&h) && (0..=59).contains(&m)).then_some((sign * (h * 3600 + m * 60), true))
}

/// Wall-clock milliseconds plus an optional zone → `(instant, exact)`. No zone means local.
fn with_zone(wall_ms: i64, zone: Option<&str>, local_ms: i64) -> Option<(i64, bool)> {
    match zone {
        Some(z) => zone_offset(z, local_ms).map(|(off, exact)| (wall_ms - off * 1000, exact)),
        None => Some((wall_ms - local_ms, false)),
    }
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

/// Plausible epoch range for a reset (2020-01-01 .. 2100-01-01), in seconds.
const EPOCH_RANGE_SECS: std::ops::Range<i64> = 1_577_836_800..4_102_444_800;

/// Reads a reset time out of a limit error message. Times with no zone are the machine's
/// local time ([`capture_local_offset`]) and marked [`ResetSource::Estimated`]; a time at or
/// before `now_ms` is ignored (a stale or misread time must never look like "back now").
///
/// Understood shapes (case-insensitive):
/// * `…|1764650365` (Claude Code's epoch suffix, seconds or milliseconds, 2020–2100) — exact;
/// * `resets at 2026-12-01 23:39:25` (local, estimated), `…T23:39:25Z`, `… +08:00`, `… UTC`,
///   `… EST` — exact with a zone;
/// * `try again at Dec 3rd, 2026 5:31 PM` (optionally with a zone);
/// * `resets in 3h 20m`, `try again in 2 days 3 hours 4 minutes`, `retry after 45 seconds` —
///   exact (an offset from now; only after a reset / retry verb);
/// * `resets 3pm`, `resets at 11:39pm (America/New_York)`, `try again at 23:39` — the next
///   such clock time, estimated;
/// * `will reset in the next cycle` / `next billing period` — no time, `next_cycle`.
pub fn reset_from_text(text: &str, now_ms: i64) -> Option<ResetHint> {
    reset_from_text_at(text, now_ms, local_offset_ms())
}

/// [`reset_from_text`] with an explicit local UTC offset (milliseconds east of UTC).
pub fn reset_from_text_at(text: &str, now_ms: i64, local_ms: i64) -> Option<ResetHint> {
    let hint = parse_reset_text(text, now_ms, local_ms)?;
    match hint.resets_at_ms {
        Some(at) if at <= now_ms => None,
        _ => Some(hint),
    }
}

fn parse_reset_text(text: &str, now_ms: i64, local_ms: i64) -> Option<ResetHint> {
    static EPOCH: OnceLock<Regex> = OnceLock::new();
    static CONTEXT: OnceLock<Regex> = OnceLock::new();
    static ISO: OnceLock<Regex> = OnceLock::new();
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static NAMED_NO_YEAR: OnceLock<Regex> = OnceLock::new();
    static REL: OnceLock<Regex> = OnceLock::new();
    static CLOCK: OnceLock<Regex> = OnceLock::new();
    static CYCLE: OnceLock<Regex> = OnceLock::new();

    let hint = |(ms, exact): (i64, bool)| ResetHint {
        resets_at_ms: Some(ms),
        source: if exact {
            ResetSource::Exact
        } else {
            ResetSource::Estimated
        },
        next_cycle: false,
    };

    if let Some(c) = re(&EPOCH, r"\|\s*(\d{10}|\d{13})\b").captures(text) {
        let v: i64 = c[1].parse().ok()?;
        let secs = if c[1].len() == 13 { v / 1000 } else { v };
        if EPOCH_RANGE_SECS.contains(&secs) {
            return Some(hint((if c[1].len() == 13 { v } else { v * 1000 }, true)));
        }
    }
    let context = re(
        &CONTEXT,
        r"(?i)\b(reset|resets|try again|retry|available again|available at|until|renew|renews)\b",
    );
    if !context.is_match(text) {
        return None;
    }
    let iso = format!(
        r"(?i)\b(\d{{4}})-(\d{{2}})-(\d{{2}})[T ](\d{{1,2}}):(\d{{2}})(?::(\d{{2}}))?(?:\.\d+)?{ZONE}"
    );
    if let Some(c) = re(&ISO, &iso).captures(text) {
        let wall = civil_ms(
            num(c.get(1))?,
            num(c.get(2))?,
            num(c.get(3))?,
            num(c.get(4))?,
            num(c.get(5))?,
            num(c.get(6)).unwrap_or(0),
        )?;
        return with_zone(wall, c.get(7).map(|z| z.as_str()), local_ms).map(hint);
    }
    let named = format!(
        r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.?\s+(\d{{1,2}})(?:st|nd|rd|th)?,?\s+(\d{{4}})(?:,?\s+(?:at\s+)?(\d{{1,2}})(?::(\d{{2}}))?\s*(am|pm)?{ZONE})?"
    );
    if let Some(c) = re(&NAMED, &named).captures(text) {
        let hour = match c.get(4) {
            Some(h) => to_24h(h.as_str().parse().ok()?, c.get(6).map(|m| m.as_str()))?,
            None => 0,
        };
        let wall = civil_ms(
            num(c.get(3))?,
            month_index(&c[1])?,
            num(c.get(2))?,
            hour,
            num(c.get(5)).unwrap_or(0),
            0,
        )?;
        // A named date is how the tool shows it to a person: never more exact than estimated.
        return with_zone(wall, c.get(7).map(|z| z.as_str()), local_ms)
            .map(|(ms, _)| hint((ms, false)));
    }
    // Claude Code's weekly limit: `resets Dec 5, 4:59am (America/New_York)` — no year, so the
    // next such date: this year's, or next year's only across a real Dec → Jan rollover (within
    // 60 days). A date just past (clock skew) or months away is not a reset time.
    let named_no_year = format!(
        r"(?i)\b(?:resets?|try again|available again|until)\s+(?:on\s+)?(jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\.?\s+(\d{{1,2}})(?:st|nd|rd|th)?(?:,?\s+(?:at\s+)?(\d{{1,2}})(?::(\d{{2}}))?\s*(am|pm)?)?\b{ZONE}"
    );
    if let Some(c) = re(&NAMED_NO_YEAR, &named_no_year).captures(text) {
        let hour = match c.get(3) {
            Some(h) => to_24h(h.as_str().parse().ok()?, c.get(5).map(|m| m.as_str()))?,
            None => 0,
        };
        let (month, day, minute) = (
            month_index(&c[1])?,
            num(c.get(2))?,
            num(c.get(4)).unwrap_or(0),
        );
        let zone = c.get(6).map(|z| z.as_str());
        let off = match zone {
            Some(z) => zone_offset(z, local_ms)?.0 * 1000,
            None => local_ms,
        };
        let this_year = civil_year(now_ms + off);
        let at = |year| civil_ms(year, month, day, hour, minute, 0).map(|wall| wall - off);
        if let Some(at) = at(this_year).filter(|at| *at > now_ms) {
            return Some(hint((at, false)));
        }
        return at(this_year + 1)
            .filter(|at| *at > now_ms && *at - now_ms <= 60 * DAY_MS)
            .map(|at| hint((at, false)));
    }
    let rel = re(
        &REL,
        &format!(
            r"(?i)\b(?:resets?|try\s+again|retry|available\s+again|wait)\s+(?:in|after)\s+{DURATION}"
        ),
    );
    if let Some(total) = wait_after(rel, text).filter(|ms| *ms < 400.0 * DAY_MS as f64) {
        return Some(hint((now_ms + total as i64, true)));
    }
    let clock = format!(
        r"(?i)\b(?:resets?|try again|available again|until)\s+(?:at\s+)?(\d{{1,2}})(?::(\d{{2}}))?\s*(am|pm)?\b{ZONE}"
    );
    if let Some(c) = re(&CLOCK, &clock).captures(text) {
        let ampm = c.get(3).map(|m| m.as_str());
        // A bare number is a clock time only with a minute part or am/pm.
        if ampm.is_some() || c.get(2).is_some() {
            let hour = to_24h(c[1].parse().ok()?, ampm)?;
            let minute = num(c.get(2)).unwrap_or(0);
            if (0..=59).contains(&minute) {
                let off = match c.get(4) {
                    Some(z) => zone_offset(z.as_str(), local_ms)?.0 * 1000,
                    None => local_ms,
                };
                // The next such time on the clock of that zone.
                let wall_now = now_ms + off;
                let mut wall = wall_now.div_euclid(DAY_MS) * DAY_MS + (hour * 60 + minute) * 60_000;
                if wall <= wall_now {
                    wall += DAY_MS;
                }
                return Some(hint((wall - off, false)));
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

/// One or more duration parts ("2 days 3 hours", "45 seconds", "7m 12s"), captured. Digits
/// are ASCII only (`[0-9]`, never `\d`, which matches any Unicode digit): [`decimal`] reads
/// exactly that shape.
const DURATION: &str = r"((?:[0-9]+(?:\.[0-9]+)?\s*(?:days?|d|hours?|hrs?|hr|h|minutes?|mins?|min|m|seconds?|secs?|sec|s)\b[\s,]*(?:and\s+)?)+)";

/// The wait in milliseconds that `rel` (a pattern ending in [`DURATION`]) finds first in
/// `text`. A compact duration ("7m12s", "12m52.8s", "1h2m3s") reads as its spaced form.
fn wait_after(rel: &Regex, text: &str) -> Option<f64> {
    static COMPACT: OnceLock<Regex> = OnceLock::new();
    static PART: OnceLock<Regex> = OnceLock::new();
    let mut spaced = std::borrow::Cow::Borrowed(text);
    for _ in 0..2 {
        let next = re(&COMPACT, r"([0-9][dhms])([0-9])").replace_all(&spaced, "$1 $2");
        if let std::borrow::Cow::Owned(next) = next {
            spaced = std::borrow::Cow::Owned(next);
        }
    }
    let c = rel.captures(&spaced)?;
    let part = re(
        &PART,
        r"(?i)([0-9]+(?:\.[0-9]+)?)\s*(days?|d|hours?|hrs?|hr|h|minutes?|mins?|min|m|seconds?|secs?|sec|s)\b",
    );
    let mut total = 0f64;
    for p in part.captures_iter(&c[1]) {
        let v = decimal(&p[1]);
        let unit = p[2].to_ascii_lowercase();
        total += v * match unit.as_bytes().first() {
            Some(b'd') => 86_400_000.0,
            Some(b'h') => 3_600_000.0,
            Some(b'm') => 60_000.0,
            _ => 1_000.0,
        };
    }
    // A wait too long for f64 is infinite: a long wait, not a missing one.
    (total > 0.0).then_some(total)
}

/// The value of ASCII `digits[.digits]` (the only shape [`DURATION`] captures), read without a
/// fallible parse. Fraction digits past the 15th add nothing an f64 can hold.
fn decimal(text: &str) -> f64 {
    let (int, frac) = text.split_once('.').unwrap_or((text, ""));
    let frac = &frac[..frac.len().min(15)];
    let digits = |d: &str| d.bytes().fold(0f64, |n, b| n * 10.0 + f64::from(b - b'0'));
    digits(int) + digits(frac) / 10f64.powi(frac.len() as i32)
}

/// How long an error asks to wait before a retry, in milliseconds: "try again in 20s",
/// "retry after 86400 seconds", or Google's `"retryDelay": "36s"`.
pub(crate) fn retry_wait_ms(text: &str) -> Option<f64> {
    static RETRY: OnceLock<Regex> = OnceLock::new();
    static DELAY: OnceLock<Regex> = OnceLock::new();
    let retry = re(
        &RETRY,
        &format!(r"(?i)\b(?:try\s+again|retry)\s+(?:in|after)\s+~?{DURATION}"),
    );
    wait_after(retry, text).or_else(|| {
        wait_after(
            re(&DELAY, &format!(r#"(?i)\bretrydelay[\\":\s]*{DURATION}"#)),
            text,
        )
    })
}

/// One reset header value: seconds from now, an epoch (seconds or milliseconds), a Go-style
/// duration, RFC 3339 or an HTTP date. Negative or unparsable values are `None`.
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

/// The reset instant carried by limit-response headers: `retry-after-ms`, `retry-after`,
/// then Anthropic's unified reset, then the `x-ratelimit-reset*` / `ratelimit-reset` family
/// (the latest one whose remaining count is zero, else the latest one). A value at or before
/// `now_ms` (`retry-after: 0`) says nothing about when the limit comes back and is skipped.
pub fn reset_from_headers(headers: &[(String, String)], now_ms: i64) -> Option<i64> {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let future = |at: i64| (at > now_ms).then_some(at);
    if let Some(at) = get("retry-after-ms")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0 && *v < 1e11)
        .and_then(|v| future(now_ms + v as i64))
    {
        return Some(at);
    }
    for name in [
        "retry-after",
        "anthropic-ratelimit-unified-reset",
        "x-ratelimit-reset",
        "ratelimit-reset",
    ] {
        if let Some(at) = get(name)
            .and_then(|v| parse_reset_value(v, now_ms))
            .and_then(future)
        {
            return Some(at);
        }
    }
    let mut exhausted = None::<i64>;
    let mut any = None::<i64>;
    for (k, v) in headers {
        let k = k.to_ascii_lowercase();
        let Some(at) = (k.starts_with("x-ratelimit-reset-")
            || (k.starts_with("anthropic-ratelimit-") && k.ends_with("-reset")))
        .then(|| parse_reset_value(v, now_ms).and_then(future))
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
    /// Tamma can find out by itself when the account is back: it has a quiet usage read, or
    /// it is out with a known reset time. When `false` (out, no read, no time) only the
    /// person's Try again can tell.
    #[serde(default = "yes")]
    pub can_auto_check: bool,
}

fn yes() -> bool {
    true
}

/// At most one Try again per account in this span.
pub const MANUAL_TRY_GAP_MS: i64 = 60_000;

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
    if let Some(b) = u.hard_block.as_ref().filter(|b| b.model.is_none()) {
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
        let used_pct = if b.source == "upstream_probe" {
            Some(window.map_or(100.0, |w| w.used_percent))
        } else {
            window.map(|w| w.used_percent)
        };
        return LimitStatus {
            state: LimitState::Out,
            used_pct,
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
            can_auto_check: u.probe_supported != Some(false) || b.resets_at_ms.is_some(),
        };
    }
    if let Some(r) = u
        .rejected_windows
        .values()
        .filter(|r| r.model_scope.is_none() && r.resets_at_ms.is_none_or(|t| t > now_ms))
        .max_by_key(|r| r.resets_at_ms.unwrap_or(i64::MAX))
    {
        let name = window_name(r.kind, None);
        let seen = r.observed_at_ms.max(checked.unwrap_or(i64::MIN));
        let stale = u.stale || now_ms - seen > STALE_AFTER_MS;
        return LimitStatus {
            state: LimitState::Out,
            used_pct: None,
            window: (name != "other").then(|| name.to_owned()),
            window_id: Some(r.window_id.clone()),
            resets_at_ms: r.resets_at_ms,
            source: if r.resets_at_ms.is_some() {
                ResetSource::Exact
            } else {
                ResetSource::Unknown
            },
            checked_at_ms: Some(seen),
            stale,
            recheck_due: stale || r.resets_at_ms.is_none(),
            can_auto_check: u.probe_supported != Some(false) || r.resets_at_ms.is_some(),
        };
    }
    // A window whose reset has passed no longer says anything about now.
    let mut expired = false;
    let live: Vec<UsageWindow> = u
        .all_windows(limits, now_ms)
        .into_iter()
        .filter(|w| w.model_scope.is_none())
        .filter(|w| {
            let live = w.resets_at_ms.is_none_or(|r| r > now_ms)
                || w.provenance == Provenance::LocalPlanLimit;
            expired |= !live;
            live
        })
        .collect();
    let binding = binding_window(live);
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
            can_auto_check: true,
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
        can_auto_check: true,
    }
}

/// The window that decides how much of the account is left: the fullest window that counts
/// for every model, or the fullest window of the model group with the most room, whichever is
/// fuller. So one group running out leaves the account running on its other models.
fn binding_window(live: Vec<UsageWindow>) -> Option<UsageWindow> {
    let fuller = |a: &UsageWindow, b: &UsageWindow| a.used_percent.total_cmp(&b.used_percent);
    // On equal shares, the window that resets last binds: it holds the account back longest.
    let binds = |a: &UsageWindow, b: &UsageWindow| {
        fuller(a, b).then_with(|| {
            a.resets_at_ms
                .unwrap_or(i64::MAX)
                .cmp(&b.resets_at_ms.unwrap_or(i64::MAX))
        })
    };
    let mut every: Option<UsageWindow> = None;
    let mut groups: std::collections::BTreeMap<String, UsageWindow> = Default::default();
    for w in live {
        let slot = match &w.group {
            Some(g) if !w.counts_for_every_model() => groups.get_mut(&g.name),
            _ => every.as_mut(),
        };
        match slot {
            Some(s) if binds(&w, s).is_le() => {}
            Some(s) => *s = w,
            None => match &w.group {
                Some(g) if !w.counts_for_every_model() => {
                    groups.insert(g.name.clone(), w);
                }
                _ => every = Some(w),
            },
        }
    }
    // The group with the most room; on a tie, the one that resets first.
    let best_group = groups.into_values().min_by(|a, b| {
        fuller(a, b).then_with(|| {
            a.resets_at_ms
                .unwrap_or(i64::MAX)
                .cmp(&b.resets_at_ms.unwrap_or(i64::MAX))
        })
    });
    match (every, best_group) {
        (Some(e), Some(g)) => Some(if binds(&g, &e).is_gt() { g } else { e }),
        (e, g) => e.or(g),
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
    // r20 security review: `\d` matches any Unicode digit, so a wait in Arabic-Indic or
    // full-width digits reached `decimal`, which reads ASCII bytes only (a subtraction
    // overflow). The duration patterns take ASCII digits only, so such a wait is no wait.
    #[test]
    fn a_wait_in_non_ascii_digits_is_no_wait_and_no_panic() {
        for text in [
            "try again in \u{663}\u{660}s",
            "try again in \u{ff13}\u{ff10}s",
            "retryDelay: \"\u{663}.\u{665}s\"",
            "try again in 3\u{660}s",
        ] {
            assert_eq!(super::retry_wait_ms(text), None, "{text}");
            assert!(super::reset_from_text(text, 0).is_none(), "{text}");
        }
        assert_eq!(super::retry_wait_ms("try again in 30s"), Some(30_000.0));
    }

    #[test]
    fn decimals_are_read_whole_fractional_and_past_f64_digits() {
        assert_eq!(super::decimal("20"), 20.0);
        assert_eq!(super::decimal("36.5"), 36.5);
        // Hundreds of fraction digits would overflow both halves of the division to
        // infinity; only the first 15 count.
        let long = format!("1.{}", "9".repeat(400));
        let v = super::decimal(&long);
        assert!(v.is_finite() && (v - 2.0).abs() < 1e-12, "{v}");
    }

    use super::*;

    const NOW: i64 = 1_764_630_000_000; // 2025-12-01T23:00:00Z

    fn at(s: &str) -> i64 {
        let t =
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).unwrap();
        (t.unix_timestamp_nanos() / 1_000_000) as i64
    }

    #[test]
    fn a_named_date_without_a_year_is_the_next_such_date() {
        set_local_zone_name(Some("America/New_York"));
        // Claude Code's weekly limit, read on this machine's clock (UTC here).
        let hint = reset_from_text_at(
            "You've hit your weekly limit · resets Dec 5, 4:59am",
            NOW,
            0,
        )
        .unwrap();
        assert_eq!(hint.resets_at_ms, Some(at("2025-12-05T04:59:00Z")));
        assert_eq!(hint.source, ResetSource::Estimated);
        let hint = reset_from_text_at(
            "resets Dec 5 at 4:59 AM (America/New_York)",
            NOW,
            -5 * 3_600_000,
        )
        .unwrap();
        assert_eq!(hint.resets_at_ms, Some(at("2025-12-05T09:59:00Z")));
        // Across a real Dec → Jan rollover it is next year's.
        let hint = reset_from_text_at("resets Jan 3, 10:00am", NOW, 0).unwrap();
        assert_eq!(hint.resets_at_ms, Some(at("2026-01-03T10:00:00Z")));
    }

    #[test]
    fn a_yearless_date_already_past_is_not_next_years() {
        // Eleven months away is not a reset time.
        assert_eq!(reset_from_text_at("resets Nov 2, 10:00am", NOW, 0), None);
        // A notice read a few seconds after its own reset (clock skew) is not a year away.
        let skewed = at("2025-12-05T04:59:05Z");
        assert_eq!(
            reset_from_text_at(
                "You've hit your weekly limit · resets Dec 5, 4:59am",
                skewed,
                0
            ),
            None
        );
    }

    #[test]
    fn zone_names_are_utc_this_machine_or_unread() {
        set_local_zone_name(Some("America/New_York"));
        let now = at("2026-12-02T04:10:00Z");
        for z in ["(UTC)", "(GMT)", "(UT)", "(Etc/UTC)", "(Etc/GMT)"] {
            let t = format!("resets 3pm {z}");
            // UTC, whatever this machine's offset.
            assert_eq!(
                reset_from_text_at(&t, now, -5 * 3_600_000)
                    .unwrap()
                    .resets_at_ms,
                Some(at("2026-12-02T15:00:00Z")),
                "{z}"
            );
            let t = format!("resets Dec 5, 4:59am {z}");
            assert_eq!(
                reset_from_text_at(&t, now, 8 * 3_600_000)
                    .unwrap()
                    .resets_at_ms,
                Some(at("2026-12-05T04:59:00Z")),
                "{z}"
            );
        }
        // Another machine's zone is never read with this machine's offset.
        for t in [
            "resets 3pm (Asia/Tokyo)",
            "resets Dec 5, 4:59am (Europe/Berlin)",
            "resets at Dec 5, 2026 4:59am (Asia/Tokyo)",
        ] {
            assert_eq!(reset_from_text_at(t, now, -5 * 3_600_000), None, "{t}");
        }
        // This machine's own zone is.
        assert_eq!(
            reset_from_text_at("resets 3pm (America/New_York)", now, -5 * 3_600_000)
                .unwrap()
                .resets_at_ms,
            Some(at("2026-12-02T20:00:00Z"))
        );
    }

    #[test]
    fn the_out_of_usage_sentence_names_the_window_and_the_reset_time() {
        let resets = at("2025-12-05T04:59:00Z");
        assert_eq!(
            out_of_usage_sentence_at(
                "Claude",
                Some("weekly"),
                Some(WindowKind::Weekly),
                Some(resets),
                NOW,
                0
            ),
            "Claude is out of weekly usage until Dec 5 04:59."
        );
        assert_eq!(
            out_of_usage_sentence_at("Codex", Some("session"), None, Some(resets), NOW, 3_600_000),
            "Codex is out of 5-hour usage until Dec 5 05:59."
        );
        assert_eq!(
            out_of_usage_sentence_at("Antigravity", None, Some(WindowKind::Other), None, NOW, 0),
            "Antigravity is out of usage; it did not say when it resets."
        );
        // A reset time already past is not shown as one.
        assert_eq!(
            out_of_usage_sentence_at("Claude", Some("weekly"), None, Some(NOW - 1), NOW, 0),
            "Claude is out of weekly usage; it did not say when it resets."
        );
        assert_eq!(
            local_time_label_at(at("2027-01-01T00:05:00Z"), 0),
            "Jan 1 00:05"
        );
        assert_eq!(
            local_time_label_at(at("2027-01-01T00:05:00Z"), -3_600_000),
            "Dec 31 23:05"
        );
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
            // Compact durations (OpenAI and Groq per-day limits).
            (
                "Rate limit reached for gpt-4o-mini in organization org-1 on requests per day (RPD): Limit 10000, Used 10000. Please try again in 7m12s.",
                Some(NOW + (7 * 60 + 12) * 1_000),
                ResetSource::Exact,
            ),
            (
                "Rate limit reached for model `llama-3.3-70b` on tokens per day (TPD): Limit 100000, Used 99990. Please try again in 12m52.8s.",
                Some(NOW + (12 * 60 + 52) * 1_000 + 800),
                ResetSource::Exact,
            ),
            (
                "Weekly limit reached, resets in 1h2m3s",
                Some(NOW + (3600 + 2 * 60 + 3) * 1_000),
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
    fn zone_less_times_are_local_time_and_past_times_are_ignored() {
        const H: i64 = 3_600_000;
        let glm = "Usage limit reached for 5 hour. Your limit will reset at 2026-12-01 23:39:25";
        // UTC-5 at 23:10 local (04:10Z): 29 minutes away, not hours in the past.
        let now = at("2026-12-02T04:10:00Z");
        let r = reset_from_text_at(glm, now, -5 * H).unwrap();
        assert_eq!(r.resets_at_ms, Some(at("2026-12-02T04:39:25Z")));
        assert_eq!(r.source, ResetSource::Estimated);
        // UTC+8 at 18:39 local (10:39Z): five hours away, not thirteen.
        let r = reset_from_text_at(glm, at("2026-12-01T10:39:00Z"), 8 * H).unwrap();
        assert_eq!(r.resets_at_ms, Some(at("2026-12-01T15:39:25Z")));
        // Read in the wrong zone it would be in the past: ignored, never "back now".
        assert_eq!(reset_from_text_at(glm, now, 0), None);

        // Trailing zones win over the local offset.
        let t = "Try again at Dec 3rd, 2026 5:31 PM EST";
        assert_eq!(
            reset_from_text_at(t, now, 8 * H).unwrap().resets_at_ms,
            Some(at("2026-12-03T22:31:00Z"))
        );
        let t = "limit reached, resets at 2026-12-03 23:39 PDT";
        let r = reset_from_text_at(t, now, 0).unwrap();
        assert_eq!(
            (r.resets_at_ms, r.source),
            (Some(at("2026-12-04T06:39:00Z")), ResetSource::Exact)
        );
        // Claude prints the machine's own zone in parentheses: the next 3pm there.
        set_local_zone_name(Some("America/New_York"));
        let t = "5-hour limit reached ∙ resets 3pm (America/New_York)";
        let r = reset_from_text_at(t, now, -5 * H).unwrap();
        assert_eq!(r.resets_at_ms, Some(at("2026-12-02T20:00:00Z")));
        assert_eq!(r.source, ResetSource::Estimated);
        let t = "resets 11:30pm UTC";
        assert_eq!(
            reset_from_text_at(t, now, -5 * H).unwrap().resets_at_ms,
            Some(at("2026-12-02T23:30:00Z"))
        );
    }

    #[test]
    fn loose_matches_are_not_reset_times() {
        // "in 5 hours" not after a reset or retry verb is not a reset time.
        let t = "You hit your limit in 5 hours. Resets in the next cycle";
        let r = reset_from_text(t, NOW).unwrap();
        assert!(r.next_cycle && r.resets_at_ms.is_none(), "{r:?}");
        // An implausible epoch after `|` is not a timestamp.
        assert_eq!(reset_from_text("limit reached| 0000000001", NOW), None);
        // Invalid calendar dates and offsets are rejected.
        assert_eq!(reset_from_text("resets at 2026-02-31 10:00 UTC", NOW), None);
        assert_eq!(
            reset_from_text("resets at 2026-12-31 10:00 +99:99", NOW),
            None
        );
        assert_eq!(
            reset_from_text("resets at 2026-12-31 10:00 +09:00", NOW).map(|r| r.source),
            Some(ResetSource::Exact)
        );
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
        // "Retry now" says nothing about when the limit comes back; negatives are invalid.
        assert_eq!(reset_from_headers(&h(&[("retry-after", "0")]), NOW), None);
        assert_eq!(reset_from_headers(&h(&[("retry-after", "-5")]), NOW), None);
        assert_eq!(
            reset_from_headers(&h(&[("retry-after-ms", "1500"), ("retry-after", "9")]), NOW),
            Some(NOW + 1_500)
        );
        assert_eq!(crate::usage::parse_reset(" 30 ", NOW), Some(NOW + 30_000));
        assert_eq!(crate::usage::parse_reset("-3", NOW), None);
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
            group: None,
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
        // A rejected event without a utilization percentage does not invent a 100% passive window.
        assert!(!u.passive.contains_key("seven_day"));
        let weekly = &u.rejected_windows["seven_day"];
        assert_eq!(weekly.kind, WindowKind::Weekly);
        assert_eq!(weekly.model_scope, None);
        let s = status(&u, &[], NOW + 2);
        assert_eq!(s.state, LimitState::Out);
        assert_eq!(s.used_pct, None);
        assert_eq!(s.window.as_deref(), Some("weekly"));
        assert_eq!(s.resets_at_ms, Some(NOW + 2 * DAY_MS));
    }

    #[test]
    fn expired_observed_windows_stop_counting_and_are_pruned() {
        let mut u = UsageState::new(1);
        let seen = |util: f64, resets: i64| crate::driver::ObservedRateLimit {
            status: "allowed_warning".into(),
            window_id: Some("five_hour".into()),
            resets_at_ms: Some(resets),
            utilization: Some(util),
        };
        u.observe_rate_limits(&[seen(0.95, NOW + 1_000)], NOW);
        assert_eq!(u.max_pct(&[], None, NOW + 500).map(f64::round), Some(95.0));
        // Past its reset it no longer holds the account back, and it is dropped.
        assert_eq!(u.max_pct(&[], None, NOW + 2_000), None);
        u.prune_passive(NOW + 2_000);
        assert!(u.passive.is_empty());
        // At most MAX_PASSIVE observed windows are kept.
        let many: Vec<_> = (0..40)
            .map(|i| crate::driver::ObservedRateLimit {
                status: "allowed".into(),
                window_id: Some(format!("w{i}")),
                resets_at_ms: Some(NOW + 10_000 + i),
                utilization: Some(0.1),
            })
            .collect();
        u.observe_rate_limits(&many, NOW);
        assert_eq!(u.passive.len(), crate::usage::MAX_PASSIVE);
    }

    #[test]
    fn a_block_from_an_unnamed_error_adopts_the_full_window_a_probe_reports() {
        let mut u = UsageState::new(1);
        u.record_quota_error(None, Some(WindowKind::Other), None, Some(NOW + 1_000), NOW);
        let mut snap = crate::usage::UsageSnapshot::new(NOW + 5_000);
        snap.windows = vec![
            window("weekly", WindowKind::Weekly, 40.0, Some(NOW + 5 * DAY_MS)),
            window(
                "session",
                WindowKind::Session,
                100.0,
                Some(NOW + 3 * 3_600_000),
            ),
        ];
        u.apply_probe(snap, 1).unwrap();
        let b = u.hard_block.as_ref().unwrap();
        assert_eq!(b.window_id.as_deref(), Some("session"));
        assert_eq!(b.resets_at_ms, Some(NOW + 3 * 3_600_000));
        assert_eq!(b.reset_source, Some(ResetSource::Exact));
    }

    #[test]
    fn a_window_wobbling_around_the_line_is_not_a_reset() {
        let mut u = UsageState::new(1);
        let resets = NOW + 3_600_000;
        for (i, pct) in [90.2, 89.7, 90.4, 89.8].into_iter().enumerate() {
            let mut snap = crate::usage::UsageSnapshot::new(NOW + i as i64 * 60_000);
            snap.windows = vec![window("session", WindowKind::Session, pct, Some(resets))];
            let (_, effects) = u.apply_probe(snap, 1).unwrap();
            assert_eq!(effects.reset, None, "{pct}");
        }
        // A real drop is one.
        let mut snap = crate::usage::UsageSnapshot::new(NOW + 10 * 60_000);
        snap.windows = vec![window("session", WindowKind::Session, 91.0, Some(resets))];
        u.apply_probe(snap, 1).unwrap();
        let mut snap = crate::usage::UsageSnapshot::new(NOW + 11 * 60_000);
        snap.windows = vec![window(
            "session",
            WindowKind::Session,
            3.0,
            Some(resets + 5 * 3_600_000),
        )];
        let (_, effects) = u.apply_probe(snap, 1).unwrap();
        assert_eq!(effects.reset, Some(ResetDetection::Early));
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
