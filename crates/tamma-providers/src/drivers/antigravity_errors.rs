//! Antigravity (`agy`) limit errors: when an account ran out and when it comes back.
//!
//! `agy` names no usage method in `initialize`, so the only signal that an account is out is
//! the failed turn itself. It arrives in three shapes:
//!
//! * a JSON-RPC error whose message or `data` carries the Google API error;
//! * a `refusal` stop reason: the agent maps only the model SDK's `QUOTA_EXHAUSTED` stop to it;
//! * an `end_turn` whose last session-log step is an error step (the agent shows upstream API
//!   failures as a chat message). [`SessionLog`] reads that step, read-only.
//!
//! The Google API error is rendered either as a Go map
//! (`Error 429, Message: …, Status: RESOURCE_EXHAUSTED, Details: [map[… reason:QUOTA_EXHAUSTED
//! metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:2026-…Z]]]`), as
//! `RESOURCE_EXHAUSTED (code 429): … Resets in 4m42s.`, or as the HTTP JSON body. The patterns
//! below accept all three. `reason: QUOTA_EXHAUSTED` means out for the period; a plain rate limit
//! carries `google.rpc.RetryInfo` (`retryDelay`) instead. With no reset time in the error the
//! reset stays unknown: nothing here invents one.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use crate::driver::{ErrorKind, ProviderError};
use crate::limits::ResetSource;
use crate::usage::WindowKind;

/// The session-log step type of an error message (`CORTEX_STEP_TYPE_ERROR_MESSAGE`).
pub const ERROR_STEP_TYPE: i64 = 17;
/// The error text leads an error step's payload; a stack trace may follow.
const MAX_ERROR_PAYLOAD_BYTES: i64 = 16 * 1024;
/// A plain sentence for the account card; the raw error stays out of events.
pub const QUOTA_MESSAGE: &str = "Antigravity is out of quota for this period.";
pub const RATE_LIMIT_MESSAGE: &str = "Antigravity is receiving too many requests right now.";

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static Antigravity pattern"))
}

/// One Go duration (`1h2m3.5s`, `500ms`, `250µs`), as text.
const GO_DURATION: &str = r"(?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+";

/// Parses a Go duration (`1h2m3.5s`, `42s`, `500ms`, `250us` / `µs` / `μs`, `10ns`) into whole
/// milliseconds, rounding a positive remainder up so a short delay never becomes zero.
pub fn go_duration_ms(text: &str) -> Option<i64> {
    static PART: OnceLock<Regex> = OnceLock::new();
    let part = re(&PART, r"(\d+(?:\.\d+)?)(ns|us|µs|μs|ms|h|m|s)");
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut total_ms = 0.0_f64;
    let mut end = 0;
    for c in part.captures_iter(text) {
        let whole = c.get(0)?;
        if whole.start() != end {
            return None;
        }
        end = whole.end();
        let amount: f64 = c[1].parse().ok()?;
        let unit_ms = match &c[2] {
            "ns" => 1e-6,
            "us" | "µs" | "μs" => 1e-3,
            "ms" => 1.0,
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            _ => return None,
        };
        total_ms += amount * unit_ms;
    }
    if end != text.len() || !total_ms.is_finite() || total_ms > 1e13 {
        return None;
    }
    Some(total_ms.ceil() as i64)
}

fn quota_reason(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#"\breason"?\s*[:=]\s*"?QUOTA_EXHAUSTED\b"#).is_match(text)
}

fn rate_limit_reason(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r#"\breason"?\s*[:=]\s*"?RATE_LIMIT_EXCEEDED\b"#).is_match(text)
}

/// HTTP 429 or the gRPC `RESOURCE_EXHAUSTED` status, in any of the three renderings.
fn limit_status(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"\bRESOURCE_EXHAUSTED\b|\bError 429\b|\(code 429\)|"code"\s*:\s*429\b|\bHTTP(?:/[\d.]+)? 429\b|\b429 Too Many Requests\b"#,
    )
    .is_match(text)
}

fn quota_phrase(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)\bquota (?:reached|exhausted|exceeded|used up)\b").is_match(text)
}

fn keyed_duration(cell: &'static OnceLock<Regex>, key: &str, text: &str) -> Option<i64> {
    let pattern = format!(r#"\b{key}"?\s*[:=]\s*"?({GO_DURATION})(?:[\s"\],}}]|$)"#);
    let c = re(cell, &pattern).captures(text)?;
    go_duration_ms(&c[1]).filter(|ms| *ms > 0)
}

fn quota_reset_delay(text: &str) -> Option<i64> {
    static R: OnceLock<Regex> = OnceLock::new();
    keyed_duration(&R, "quotaResetDelay", text)
}

fn retry_delay(text: &str) -> Option<i64> {
    static R: OnceLock<Regex> = OnceLock::new();
    keyed_duration(&R, "retryDelay", text)
}

/// `Resets in 4m42s.` (Antigravity 1.5 with a Google account).
fn resets_in(text: &str) -> Option<i64> {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = format!(r"(?i)\bresets in ({GO_DURATION})(?:[^\w.]|\.(?:\D|$)|$)");
    let c = re(&R, &pattern).captures(text)?;
    go_duration_ms(&c[1]).filter(|ms| *ms > 0)
}

/// `quotaResetTimeStamp:<RFC 3339>`; a value that does not parse is ignored.
fn quota_reset_timestamp(text: &str) -> Option<i64> {
    static R: OnceLock<Regex> = OnceLock::new();
    let c = re(&R, r#"\bquotaResetTimeStamp"?\s*[:=]\s*"?([^\s"\],}]+)"#).captures(text)?;
    let at =
        time::OffsetDateTime::parse(&c[1], &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

/// When a used-up quota comes back: the provider's timestamp, else its delay from `now_ms`.
/// A time already past is skipped, so a usable delay still counts when this computer's clock
/// runs ahead of the provider's.
fn quota_reset_at(text: &str, now_ms: i64) -> Option<i64> {
    let future = |at: &i64| *at > now_ms;
    quota_reset_timestamp(text)
        .filter(future)
        .or_else(|| {
            quota_reset_delay(text)
                .map(|d| now_ms.saturating_add(d))
                .filter(future)
        })
        .or_else(|| {
            resets_in(text)
                .map(|d| now_ms.saturating_add(d))
                .filter(future)
        })
}

fn quota_error(text: &str, now_ms: i64) -> ProviderError {
    let mut e = ProviderError::new(ErrorKind::QuotaExhausted, QUOTA_MESSAGE);
    // Antigravity names no window; the hub treats it as the account's only known limit.
    e.window_kind = Some(WindowKind::Other);
    if let Some(at) = quota_reset_at(text, now_ms) {
        e.resets_at_ms = Some(at);
        e.reset_source = Some(ResetSource::Exact);
    }
    e.retry_after_ms = retry_delay(text);
    e
}

fn rate_limit_error(text: &str, now_ms: i64) -> ProviderError {
    let mut e = ProviderError::new(ErrorKind::RateLimited, RATE_LIMIT_MESSAGE);
    if let Some(d) = retry_delay(text).or_else(|| resets_in(text)) {
        e.retry_after_ms = Some(d);
        e.resets_at_ms = Some(now_ms.saturating_add(d));
        e.reset_source = Some(ResetSource::Exact);
    }
    e
}

/// Recognises an Antigravity limit error in raw error text (an RPC error's message and data, the
/// agent's stderr, or a session-log error step). `None` for anything else, so the caller's
/// general classification still applies.
pub fn limit_error(text: &str, now_ms: i64) -> Option<ProviderError> {
    if quota_reason(text) {
        return Some(quota_error(text, now_ms));
    }
    if rate_limit_reason(text) || retry_delay(text).is_some() {
        return Some(rate_limit_error(text, now_ms));
    }
    if !limit_status(text) {
        return None;
    }
    let names_a_quota = quota_reset_timestamp(text).is_some()
        || quota_reset_delay(text).is_some()
        || resets_in(text).is_some()
        || quota_phrase(text);
    Some(if names_a_quota {
        quota_error(text, now_ms)
    } else {
        rate_limit_error(text, now_ms)
    })
}

/// A `refusal` stop reason: the agent sends it only when its model SDK stopped on
/// `QUOTA_EXHAUSTED`. `evidence` (the session log's error step, if any) may carry the reset time.
pub fn refusal_error(evidence: &str, now_ms: i64) -> ProviderError {
    quota_error(evidence, now_ms)
}

/// The Gemini home `agy` runs with for this account, mirroring
/// [`crate::drivers::acp::antigravity_launch_env`].
pub fn gemini_home(ctx: &crate::driver::DriverContext) -> Option<PathBuf> {
    let set = ctx
        .env
        .get("GEMINI_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if ctx.instance.account_home == crate::registry::AccountHome::Isolated {
        return Some(set.unwrap_or_else(|| ctx.profile_root.join("driver-home")));
    }
    set.or_else(|| {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        ctx.env
            .get(var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|h| h.join(".gemini"))
    })
}

/// One ACP session's own conversation log, `<conversations>/<id>.db`, where `conversations` is
/// the folder [`crate::drivers::antigravity_layout::conversations_dir`] gives for the installed
/// `agy`. Read only, never through a link, and quietly: any failure reads as "nothing there".
#[derive(Debug, Clone)]
pub struct SessionLog {
    dir: PathBuf,
    path: PathBuf,
}

impl SessionLog {
    pub fn locate(conversations: &Path, session_id: &str) -> Option<SessionLog> {
        let safe = !session_id.is_empty()
            && session_id.len() <= 128
            && session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !safe {
            return None;
        }
        let dir = conversations.to_path_buf();
        let path = dir.join(format!("{session_id}.db"));
        Some(SessionLog { dir, path })
    }

    /// Whether anything (even a link) is at the log's path.
    pub fn exists(&self) -> bool {
        std::fs::symlink_metadata(&self.path).is_ok()
    }

    /// The log's path, when the folders holding it and the log itself are real, not links.
    pub fn checked_path(&self) -> Option<&Path> {
        self.file()
    }

    /// The file, when `conversations`, the folder holding it and the file are real, not links.
    fn file(&self) -> Option<&Path> {
        let parent = self.dir.parent()?;
        for (p, want_dir) in [
            (parent, true),
            (self.dir.as_path(), true),
            (&self.path, false),
        ] {
            let m = std::fs::symlink_metadata(p).ok()?;
            let ok = if want_dir { m.is_dir() } else { m.is_file() };
            if !ok || m.file_type().is_symlink() {
                return None;
            }
        }
        Some(&self.path)
    }

    fn open(&self) -> Option<rusqlite::Connection> {
        use rusqlite::OpenFlags;
        let conn = rusqlite::Connection::open_with_flags(
            self.file()?,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        conn.busy_timeout(std::time::Duration::from_millis(100))
            .ok()?;
        let has_steps: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'",
                [],
                |_| Ok(true),
            )
            .unwrap_or(false);
        has_steps.then_some(conn)
    }

    /// The last step index before a prompt: `-1` when the log or its steps do not exist yet,
    /// `None` when it exists but cannot be read (the check is then skipped).
    pub fn last_index(&self) -> Option<i64> {
        if std::fs::symlink_metadata(&self.path).is_err() {
            return Some(-1);
        }
        let conn = self.open()?;
        conn.query_row("SELECT coalesce(max(idx), -1) FROM steps", [], |r| {
            r.get::<_, i64>(0)
        })
        .ok()
    }

    /// The error text of the last step after `index`, when that step is an error step.
    pub fn error_after(&self, index: i64) -> Option<String> {
        let conn = self.open()?;
        let (step_type, payload): (i64, Vec<u8>) = conn
            .query_row(
                "SELECT step_type, substr(step_payload, 1, ?1) FROM steps \
                 WHERE idx > ?2 ORDER BY idx DESC LIMIT 1",
                rusqlite::params![MAX_ERROR_PAYLOAD_BYTES, index],
                |r| {
                    use rusqlite::types::ValueRef;
                    let payload = match r.get_ref(1)? {
                        ValueRef::Blob(b) | ValueRef::Text(b) => b.to_vec(),
                        _ => Vec::new(),
                    };
                    Ok((r.get(0)?, payload))
                },
            )
            .ok()?;
        (step_type == ERROR_STEP_TYPE).then(|| String::from_utf8_lossy(&payload).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000_000;
    const SEC: i64 = 1_000;

    fn at(s: &str) -> i64 {
        let t =
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).unwrap();
        (t.unix_timestamp_nanos() / 1_000_000) as i64
    }

    #[test]
    fn go_durations() {
        let cases: &[(&str, Option<i64>)] = &[
            ("1h2m3.5s", Some(3_723_500)),
            ("42s", Some(42_000)),
            ("3600s", Some(3_600_000)),
            ("500ms", Some(500)),
            ("1.5ms", Some(2)),
            ("250µs", Some(1)),
            ("250μs", Some(1)),
            ("250us", Some(1)),
            ("10ns", Some(1)),
            ("4m42s", Some(282_000)),
            ("0s", Some(0)),
            ("", None),
            ("42", None),
            ("1d", None),
            ("1h 2m", None),
            ("soon", None),
            ("-5s", None),
        ];
        for (text, want) in cases {
            assert_eq!(go_duration_ms(text), *want, "{text}");
        }
    }

    #[test]
    fn a_past_reset_timestamp_falls_back_to_the_delay() {
        let now = at("2027-01-15T10:05:00Z");
        let text =
            "reason:QUOTA_EXHAUSTED quotaResetTimeStamp:2027-01-15T10:00:00Z quotaResetDelay:5m";
        assert_eq!(quota_reset_at(text, now), Some(now + 300_000));
        let only_past = "reason:QUOTA_EXHAUSTED quotaResetTimeStamp:2027-01-15T10:00:00Z";
        assert_eq!(quota_reset_at(only_past, now), None);
    }

    struct Case {
        name: &'static str,
        text: &'static str,
        kind: Option<ErrorKind>,
        resets_at_ms: Option<i64>,
        retry_after_ms: Option<i64>,
    }

    #[test]
    fn limit_errors_from_real_looking_text() {
        let reset = at("2027-01-15T10:00:00Z");
        let cases = [
            Case {
                name: "quota with a reset timestamp (Go map rendering)",
                text: "Error 429, Message: Quota exhausted for this model., Status: RESOURCE_EXHAUSTED, \
                       Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com \
                       metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:2027-01-15T10:00:00Z] \
                       reason:QUOTA_EXHAUSTED]]",
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: Some(reset),
                retry_after_ms: None,
            },
            Case {
                name: "quota with only a delay, plus RetryInfo",
                text: "Error 429, Message: Quota exhausted for this model., Status: RESOURCE_EXHAUSTED, \
                       Details: [map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s] \
                       map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com \
                       metadata:map[quotaResetDelay:1h2m3.5s quotaResetTimeStamp:soon] reason:QUOTA_EXHAUSTED]]",
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: Some(NOW + 3_723_500),
                retry_after_ms: Some(42 * SEC),
            },
            Case {
                name: "quota as an HTTP JSON body",
                text: r#"{"error":{"code":429,"message":"Quota exhausted.","status":"RESOURCE_EXHAUSTED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"QUOTA_EXHAUSTED","metadata":{"quotaResetDelay":"500ms"}}]}}"#,
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: Some(NOW + 500),
                retry_after_ms: None,
            },
            Case {
                name: "quota stated only in the message (Antigravity 1.5)",
                text: "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your \
                       subscription to increase your limits. Resets in 4m42s.",
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: Some(NOW + 282 * SEC),
                retry_after_ms: None,
            },
            Case {
                name: "quota with no reset time stays unknown",
                text: "Error 429, Message: Quota exhausted., Status: RESOURCE_EXHAUSTED, \
                       Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo reason:QUOTA_EXHAUSTED]]",
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "a reset time already past is dropped",
                text: "reason:QUOTA_EXHAUSTED metadata:map[quotaResetTimeStamp:2020-01-01T00:00:00Z]",
                kind: Some(ErrorKind::QuotaExhausted),
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "plain 429 with RetryInfo is a rate limit",
                text: "Error 429, Message: Resource has been exhausted (e.g. check quota)., Status: \
                       RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo \
                       domain:cloudcode-pa.googleapis.com reason:RATE_LIMIT_EXCEEDED] \
                       map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s]]",
                kind: Some(ErrorKind::RateLimited),
                resets_at_ms: Some(NOW + 42 * SEC),
                retry_after_ms: Some(42 * SEC),
            },
            Case {
                name: "bare 429 is a rate limit with no time",
                text: "HTTP 429 Too Many Requests",
                kind: Some(ErrorKind::RateLimited),
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "server error",
                text: "Error 503, Message: The service is currently unavailable., Status: UNAVAILABLE",
                kind: None,
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "permission denied",
                text: "PERMISSION_DENIED (code 403): Verify your account to continue.",
                kind: None,
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "context too long",
                text: "Error 400, Message: The input token count exceeds the maximum, Status: INVALID_ARGUMENT",
                kind: None,
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "a reply that talks about quotas",
                text: "Your disk quota exhausted? Check line 429 of quota.rs; the request id is 4290.",
                kind: None,
                resets_at_ms: None,
                retry_after_ms: None,
            },
            Case {
                name: "auth failure",
                text: "Authentication required",
                kind: None,
                resets_at_ms: None,
                retry_after_ms: None,
            },
        ];
        for c in cases {
            let got = limit_error(c.text, NOW);
            assert_eq!(got.as_ref().map(|e| e.kind), c.kind, "{}", c.name);
            let Some(e) = got else { continue };
            assert_eq!(e.resets_at_ms, c.resets_at_ms, "{}", c.name);
            assert_eq!(e.retry_after_ms, c.retry_after_ms, "{}", c.name);
            assert_eq!(
                e.reset_source,
                c.resets_at_ms.map(|_| ResetSource::Exact),
                "{}",
                c.name
            );
            assert!(!e.message.contains("googleapis"), "{}", c.name);
        }
    }

    #[test]
    fn a_refusal_is_a_used_up_quota_with_the_reset_it_can_find() {
        let e = refusal_error("", NOW);
        assert_eq!(e.kind, ErrorKind::QuotaExhausted);
        assert_eq!(e.resets_at_ms, None);
        assert_eq!(e.reset_source, None);
        let e = refusal_error("quotaResetDelay:30m]", NOW);
        assert_eq!(e.resets_at_ms, Some(NOW + 30 * 60 * SEC));
    }

    #[test]
    fn session_log_reads_only_the_new_last_error_step() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("antigravity-acp/conversations");
        let log = SessionLog::locate(&dir, "s-1").unwrap();
        assert!(SessionLog::locate(&dir, "../x").is_none());
        assert_eq!(log.last_index(), Some(-1), "no log yet");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = rusqlite::Connection::open(dir.join("s-1.db")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB);
             INSERT INTO steps VALUES (0, 14, x'00'), (1, 15, x'0102');",
        )
        .unwrap();
        let before = log.last_index().unwrap();
        assert_eq!(before, 1);
        assert_eq!(log.error_after(before), None);
        let mut payload = vec![0x0a, 0x80];
        payload.extend_from_slice(
            b"Error 429, Message: x, Status: RESOURCE_EXHAUSTED reason:QUOTA_EXHAUSTED",
        );
        conn.execute(
            "INSERT INTO steps VALUES (2, 17, ?1)",
            rusqlite::params![payload],
        )
        .unwrap();
        // Read while the writer still holds the WAL open.
        let text = log.error_after(before).unwrap();
        assert!(limit_error(&text, NOW).is_some());
        assert_eq!(log.error_after(2), None, "nothing after the baseline");
    }

    #[cfg(unix)]
    #[test]
    fn session_log_never_follows_a_link() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join("antigravity-acp")).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path(),
            home.path().join("antigravity-acp/conversations"),
        )
        .unwrap();
        let conn = rusqlite::Connection::open(elsewhere.path().join("s-1.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB);
             INSERT INTO steps VALUES (0, 17, CAST('reason:QUOTA_EXHAUSTED' AS BLOB));",
        )
        .unwrap();
        let log =
            SessionLog::locate(&home.path().join("antigravity-acp/conversations"), "s-1").unwrap();
        assert_eq!(log.error_after(-1), None);
    }
}
