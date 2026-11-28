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

/// Truncates to `max` characters with an ellipsis.
pub fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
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
    fn clip_and_time() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(
            short_time("2026-11-28T10:11:12.123Z"),
            "2026-11-28 10:11:12"
        );
    }
}
