//! Structured JSON logs with secret redaction and a 64 KiB per-line budget.
//!
//! `tracing-subscriber`'s JSON formatter renders each event into one buffer and writes it
//! through a writer obtained from [`MakeWriter`]. [`RedactingMakeWriter`] hands out a per-event
//! buffer that, when dropped, scrubs secrets ([`tamma_core::redact`]) and enforces the byte
//! budget *before* anything reaches the log file. A line that is still too large is replaced by
//! a valid JSON stub carrying a redacted prefix, so the file stays one JSON object per line.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use tamma_core::redact::{self, DEFAULT_LOG_BUDGET};
use tamma_core::StateRoot;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Rotate `tammad.jsonl` to `tammad.jsonl.1` above this size at startup.
const ROTATE_BYTES: u64 = 16 * 1024 * 1024;

/// Shared sink.
type Sink = Arc<Mutex<Box<dyn Write + Send>>>;

/// [`MakeWriter`] that redacts and budgets every log line.
#[derive(Clone)]
pub struct RedactingMakeWriter {
    sink: Sink,
    budget: usize,
}

impl std::fmt::Debug for RedactingMakeWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedactingMakeWriter")
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl RedactingMakeWriter {
    pub fn new(sink: impl Write + Send + 'static, budget: usize) -> Self {
        RedactingMakeWriter {
            sink: Arc::new(Mutex::new(Box::new(sink))),
            budget: budget.max(256),
        }
    }
}

/// Per-event buffer; flushed (redacted + budgeted) on drop.
pub struct RedactingLine {
    buf: Vec<u8>,
    sink: Sink,
    budget: usize,
}

impl std::fmt::Debug for RedactingLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedactingLine")
            .field("len", &self.buf.len())
            .finish_non_exhaustive()
    }
}

impl Write for RedactingLine {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        // Never buffer unboundedly: anything past 4x the budget is dropped (it would be
        // truncated anyway).
        let room = (self.budget * 4).saturating_sub(self.buf.len());
        self.buf.extend_from_slice(&data[..data.len().min(room)]);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Redacts one rendered log line and fits it into `budget` bytes (including the newline).
pub fn sanitize_line(raw: &str, budget: usize) -> String {
    // Secret values Tamma holds are hidden first (last line of defence), then shape-based rules.
    let raw = raw.trim_end_matches('\n');
    // JSON lines: scrub the decoded strings (an escaped value is still found), then the text.
    let decoded = serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .map(|mut v| {
            tamma_secrets::guard::scrub_json(&mut v);
            v.to_string()
        });
    let line = redact::redact(&tamma_secrets::guard::scrub(
        decoded.as_deref().unwrap_or(raw),
    ));
    if line.len() < budget {
        return line;
    }
    // Too large: emit a valid JSON stub with a redacted, clipped prefix.
    let original_bytes = line.len();
    let mut prefix_budget = budget / 2;
    loop {
        let prefix = redact::truncate_to_budget(&line, prefix_budget);
        let stub = serde_json::json!({
            "level": "WARN",
            "truncated": true,
            "original_bytes": original_bytes,
            "prefix": prefix,
        })
        .to_string();
        if stub.len() < budget || prefix_budget == 0 {
            return stub;
        }
        prefix_budget /= 2;
    }
}

impl Drop for RedactingLine {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let raw = String::from_utf8_lossy(&self.buf);
        let mut line = sanitize_line(&raw, self.budget);
        line.push('\n');
        if let Ok(mut sink) = self.sink.lock() {
            let _ = sink.write_all(line.as_bytes());
            let _ = sink.flush();
        }
    }
}

impl<'a> MakeWriter<'a> for RedactingMakeWriter {
    type Writer = RedactingLine;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingLine {
            buf: Vec::with_capacity(512),
            sink: self.sink.clone(),
            budget: self.budget,
        }
    }
}

fn open_log(path: &Path) -> io::Result<File> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("jsonl.1"));
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Installs the global subscriber: JSON lines to `<root>/logs/tammad.jsonl`, plus optional
/// human-readable stderr. Filter via `TAMMAD_LOG` (default `info`).
pub fn init(root: &StateRoot, stderr: bool) -> io::Result<()> {
    let file = open_log(&root.log_path())?;
    let filter =
        || EnvFilter::try_from_env("TAMMAD_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let json = tracing_subscriber::fmt::layer()
        .json()
        .with_current_span(false)
        .with_target(true)
        .with_writer(RedactingMakeWriter::new(file, DEFAULT_LOG_BUDGET))
        .with_filter(filter());
    let human = stderr.then(|| {
        tracing_subscriber::fmt::layer()
            .with_writer(RedactingMakeWriter::new(io::stderr(), DEFAULT_LOG_BUDGET))
            .with_filter(filter())
    });
    tracing_subscriber::registry()
        .with(json)
        .with(human)
        .try_init()
        .map_err(|e| io::Error::other(e.to_string()))
}

use tracing_subscriber::Layer as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs(budget: usize, f: impl FnOnce()) -> Vec<String> {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(RedactingMakeWriter::new(capture.clone(), budget))
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = capture.0.lock().unwrap().clone();
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn log_lines_are_redacted_json() {
        let token = ["gh", "p_", &"Zz9".repeat(12)].concat();
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::info!(api_key = "xxxx-xxxx-xxxx", "provider token {token} loaded");
        });
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(!line.contains(&token), "{line}");
        assert!(!line.contains("xxxx-xxxx-xxxx"), "{line}");
        assert!(line.contains("[REDACTED]"));
        serde_json::from_str::<serde_json::Value>(line).expect("still valid JSON");
    }

    #[test]
    fn held_secret_values_never_reach_the_log() {
        let _held = tamma_secrets::SecretValue::new("plain words held as secret 77").unwrap();
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::warn!(detail = "plain words held as secret 77", "oops");
        });
        assert!(!lines[0].contains("held as secret"), "{}", lines[0]);
    }

    #[test]
    fn escaped_values_and_saved_fingerprints_never_reach_the_log() {
        let _held = tamma_secrets::SecretValue::new("log\"quoted\nmulti-line-held-91").unwrap();
        tamma_secrets::guard::add_fingerprint("log-fingerprint-only-92");
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::warn!(
                detail = "log\"quoted\nmulti-line-held-91",
                other = "x log-fingerprint-only-92 y",
                "oops"
            );
        });
        assert!(!lines[0].contains("multi-line-held"), "{}", lines[0]);
        assert!(!lines[0].contains("log-fingerprint-only"), "{}", lines[0]);
        serde_json::from_str::<serde_json::Value>(&lines[0]).expect("still valid JSON");
    }

    #[test]
    fn oversized_lines_are_capped_at_64_kib_and_stay_valid_json() {
        let huge = "x".repeat(200 * 1024);
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::warn!(blob = %huge, "giant diagnostic");
        });
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() < DEFAULT_LOG_BUDGET);
        let v: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(v["truncated"], true);
        assert!(v["original_bytes"].as_u64().unwrap() > 200 * 1024);
    }
}
