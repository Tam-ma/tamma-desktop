//! Human-readable rendering helpers shared by commands and the TUI.

use serde_json::Value;
use tamma_core::StoredEvent;

/// `{"major":1,"minor":0}` → `1.0`.
pub fn protocol(v: &Value) -> String {
    match (v["major"].as_u64(), v["minor"].as_u64()) {
        (Some(a), Some(b)) => format!("{a}.{b}"),
        _ => "?".into(),
    }
}

/// Milliseconds → `3h 04m`, `12m 08s` or `7s`.
pub fn uptime(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {sec:02}s")
    } else {
        format!("{sec}s")
    }
}

/// RFC 3339 → `YYYY-MM-DD HH:MM:SS` (best effort, no clock reads).
pub fn short_time(rfc3339: &str) -> String {
    let t: String = rfc3339.chars().take(19).collect();
    t.replacen('T', " ", 1)
}

/// Replaces C0/C1 control characters (ESC, CR, BEL, CSI, …) so daemon-supplied text can never
/// drive the terminal. `keep_newlines` preserves `\n` for multi-line human output.
pub fn sanitize(s: &str, keep_newlines: bool) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && !(keep_newlines && c == '\n') {
                '\u{FFFD}'
            } else {
                c
            }
        })
        .collect()
}

/// Single-line terminal-safe text.
pub fn clean(s: &str) -> String {
    sanitize(s, false)
}

/// Scrubs secrets from any JSON value structurally before it leaves the process (design §11),
/// preserving valid JSON shape (redacted values are always JSON strings `"[REDACTED]"`).
pub fn redacted(value: &serde_json::Value) -> serde_json::Value {
    match value {
        Value::String(s) => Value::String(tamma_core::redact::redact(s)),
        Value::Array(items) => Value::Array(items.iter().map(redacted).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let scrubbed = match v {
                        Value::Object(_) | Value::Array(_) => redacted(v),
                        _ if tamma_core::redact::is_sensitive_key(k) => {
                            Value::String(tamma_core::redact::REDACTED.to_owned())
                        }
                        _ => redacted(v),
                    };
                    (k.clone(), scrubbed)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Like [`redacted`], but scrubs each string leaf in place, so structured responses that
/// carry numeric fields with sensitive-looking names (`credential_generation`) keep their
/// shape instead of collapsing into one redacted string.
pub fn redacted_leaves(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(s) => Value::String(tamma_core::redact::redact(s)),
        Value::Array(items) => Value::Array(items.iter().map(redacted_leaves).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redacted_leaves(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// A stored event with its payload redacted, ready for `--json` / service output.
pub fn redacted_event(e: &StoredEvent) -> serde_json::Value {
    let mut v = serde_json::to_value(e).unwrap_or(serde_json::Value::Null);
    if let Some(payload) = v.get_mut("payload") {
        *payload = redacted(payload);
    }
    v
}

/// Truncates to `max` characters with an ellipsis; control characters are replaced.
pub fn clip(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let s = &clean(s);
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

/// Compact `key=value` summary of the most informative payload fields.
pub fn event_summary(e: &StoredEvent) -> String {
    const KEYS: &[&str] = &[
        "message",
        "title",
        "summary",
        "status",
        "line",
        "workflow_id",
        "approval_id",
        "task_id",
        "value",
    ];
    let Some(obj) = e.payload.as_object() else {
        return String::new();
    };
    let parts: Vec<String> = KEYS
        .iter()
        .filter_map(|k| {
            obj.get(*k).and_then(|v| match v {
                Value::String(s) if !s.is_empty() => Some(format!("{k}={}", clip(s, 60))),
                Value::Number(n) => Some(format!("{k}={n}")),
                Value::Bool(b) => Some(format!("{k}={b}")),
                _ => None,
            })
        })
        .take(3)
        .collect();
    tamma_core::redact::redact(&parts.join(" "))
}

/// One replay / stream line: `   42  2026-11-28 10:00:00  WORKFLOW.START.COMPLETED  title=…`.
pub fn event_line(e: &StoredEvent) -> String {
    format!(
        "{:>6}  {}  {:<30} {}",
        e.seq.to_string(),
        short_time(&e.recorded_at),
        e.event_type.as_str(),
        event_summary(e)
    )
    .trim_end()
    .to_owned()
}

/// Left-aligned plain-text table sized to its content.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(cols) {
            widths[i] = widths[i].max(cell.chars().count().min(60));
        }
    }
    let render = |cells: Vec<String>| -> String {
        cells
            .iter()
            .take(cols)
            .enumerate()
            .map(|(i, c)| {
                let c = clip(c, 60);
                if i + 1 == cols {
                    c
                } else {
                    format!("{c:<w$}", w = widths[i])
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    let mut lines = vec![render(headers.iter().map(|h| (*h).to_owned()).collect())];
    lines.extend(rows.iter().map(|r| render(r.clone())));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uptime_and_protocol() {
        assert_eq!(uptime(7_000), "7s");
        assert_eq!(uptime(728_000), "12m 08s");
        assert_eq!(uptime(3_840_000), "1h 04m");
        assert_eq!(protocol(&json!({"major": 1, "minor": 0})), "1.0");
        assert_eq!(protocol(&json!(null)), "?");
    }

    #[test]
    fn table_aligns_columns() {
        let t = table(
            &["ID", "STATE"],
            &[
                vec!["a".into(), "pending".into()],
                vec!["long-id".into(), "x".into()],
            ],
        );
        assert_eq!(t, "ID       STATE\na        pending\nlong-id  x");
    }

    #[test]
    fn clip_respects_very_small_widths() {
        assert_eq!(clip("éx", 0), "");
        assert_eq!(clip("éx", 1), "…");
        assert_eq!(clip("éx", 2), "éx");
    }

    #[test]
    fn table_only_displays_columns_with_headers() {
        assert_eq!(
            table(&["Name"], &[vec!["First".into(), "ignored cell".into()]]),
            "Name\nFirst"
        );
    }

    #[test]
    fn escapes_and_secrets_are_neutralized() {
        assert_eq!(
            clean("a\u{1b}[2Jb\rc\u{9b}d"),
            "a\u{FFFD}[2Jb\u{FFFD}c\u{FFFD}d"
        );
        assert_eq!(sanitize("x\ny\u{7}", true), "x\ny\u{FFFD}");
        let t = table(&["ID"], &[vec!["evil\u{1b}]0;pwned\u{7}".into()]]);
        assert!(!t.contains('\u{1b}') && !t.contains('\u{7}'));
        let v = redacted(&json!({"access_token": "abc123secretvalue", "ok": 1}));
        assert!(!v.to_string().contains("abc123secretvalue"));
        assert_eq!(v["ok"], 1);
    }

    #[test]
    fn redacted_preserves_valid_json_structure_with_token_fields() {
        let payload = json!({
            "workflowId": "wf-1",
            "accountId": "claude:default",
            "model": "",
            "usage": {
                "input_tokens": 28,
                "output_tokens": 4520,
                "cached_input_tokens": 334000,
                "cache_write_input_tokens": 61000
            },
            "credentials": {"api_key": "hunter2", "active": true}
        });
        let scrubbed = redacted(&payload);
        assert!(
            scrubbed.is_object(),
            "must stay structured JSON: {scrubbed}"
        );
        let serialized = scrubbed.to_string();
        let reparsed: Value = serde_json::from_str(&serialized).expect("must be valid JSON");
        assert_eq!(reparsed["usage"]["input_tokens"], "[REDACTED]");
        assert_eq!(reparsed["usage"]["output_tokens"], "[REDACTED]");
        assert_eq!(reparsed["credentials"]["api_key"], "[REDACTED]");
        assert_eq!(reparsed["credentials"]["active"], true);
        assert_eq!(reparsed["workflowId"], "wf-1");
    }

    #[test]
    fn clip_and_time() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(
            short_time("2026-11-28T10:11:12.123Z"),
            "2026-11-28 10:11:12"
        );
    }
}
