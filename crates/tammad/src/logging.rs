//! Structured JSON logs with secret redaction and a 64 KiB per-line budget.
//!
//! `tracing-subscriber`'s JSON formatter renders each event into one buffer and writes it
//! through a writer obtained from [`MakeWriter`]. [`RedactingMakeWriter`] hands out a per-event
//! buffer that, when dropped, scrubs secrets and personal details (emails, home folder names,
//! pairing codes; [`tamma_core::redact`]) and enforces the byte budget *before* anything
//! reaches the log file. A line that is still too large is replaced by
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
            budget,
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
        let room = self.budget.saturating_mul(4).saturating_sub(self.buf.len());
        self.buf.extend_from_slice(&data[..data.len().min(room)]);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Secrets and personal details removed from free text this process prints outside the log
/// file: errors on stderr and panic reports.
pub fn scrub_text(text: &str) -> String {
    let scrubbed = tamma_secrets::guard::scrub(text);
    // A single-use handle (`secret-ref:<32 hex>`) spends a secret: never in a log either.
    let redacted = redact::redact(&tamma_secrets::guard::hide_secret_refs(&scrubbed));
    redact::redact_personal(&redacted).into_owned()
}

/// What the panic hook prints: the scrubbed panic and, when one was captured, the scrubbed
/// backtrace (its frames name source paths, which may sit in a home folder).
fn panic_report(panic: &str, backtrace: Option<&str>) -> String {
    match backtrace {
        Some(trace) => format!("{}\n{}", scrub_text(panic), scrub_text(trace)),
        None => scrub_text(panic),
    }
}

/// Prints panics scrubbed like log lines (the default hook prints the raw message), and logs
/// them too. `RUST_BACKTRACE` still adds a backtrace.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let trace = std::backtrace::Backtrace::capture();
        let trace = (trace.status() == std::backtrace::BacktraceStatus::Captured)
            .then(|| trace.to_string());
        let report = panic_report(&info.to_string(), trace.as_deref());
        eprintln!("{report}");
        tracing::error!(panic = %scrub_text(&info.to_string()), "panic");
    }));
}

fn redact_json_strings(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::String(s) => {
            let redacted = redact::redact(s);
            *s = redact::redact_personal(&redacted).into_owned();
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_strings(item);
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                redact_json_strings(val);
            }
        }
        _ => {}
    }
}

/// Redacts secrets and personal details in one rendered log line and fits it into `budget`
/// bytes, reserving space for the newline. Returns an empty string if even `{}\n` cannot fit.
pub fn sanitize_line(raw: &str, budget: usize) -> String {
    if budget < 3 {
        return String::new();
    }
    // Secret values Tamma holds are hidden first (last line of defence), then shape-based rules.
    let raw = raw.trim_end_matches('\n');
    // JSON lines: scrub decoded strings first (so JSON-escaped backslashes like `\\'` inside
    // ANSI-C `$'...'` shell strings are decoded before pattern redaction), then the serialized text.
    let decoded = serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .map(|mut v| {
            tamma_secrets::guard::scrub_json(&mut v);
            tamma_secrets::guard::hide_secret_refs_json(&mut v);
            redact_json_strings(&mut v);
            v.to_string()
        });
    let scrubbed = tamma_secrets::guard::scrub(decoded.as_deref().unwrap_or(raw));
    // A single-use handle (`secret-ref:<32 hex>`) spends a secret: never in a log either.
    let redacted = redact::redact(&tamma_secrets::guard::hide_secret_refs(&scrubbed));
    let line = redact::redact_personal(&redacted).into_owned();
    if line.len() < budget {
        return line;
    }
    // Too large: emit a valid JSON stub with a redacted, clipped prefix.
    let original_bytes = line.len();
    let mut prefix_budget = budget / 2;
    loop {
        let prefix = if prefix_budget == 0 {
            "".into()
        } else {
            redact::truncate_to_budget(&line, prefix_budget)
        };
        let stub = serde_json::json!({
            "level": "WARN",
            "truncated": true,
            "original_bytes": original_bytes,
            "prefix": prefix,
        })
        .to_string();
        if stub.len() < budget {
            return stub;
        }
        if prefix_budget == 0 {
            let marker = r#"{"truncated":true}"#;
            return if marker.len() < budget { marker } else { "{}" }.into();
        }
        prefix_budget /= 2;
    }
}

/// Fields an event can only carry as text (a `tracing` field is a string or a number) that are
/// JSON: written into the line as that JSON. The places a `provider lookup` tried
/// ([`tamma_core::lookup_log`]) are then an array, not a string holding one.
const JSON_FIELDS: &[&str] = &["tried"];

/// `raw` with each of [`JSON_FIELDS`] holding an array or object written as it; unchanged when
/// there is none, or the line or the field isn't JSON.
fn expand_json_fields(raw: &str) -> std::borrow::Cow<'_, str> {
    use serde_json::Value;
    use std::borrow::Cow;
    if !JSON_FIELDS
        .iter()
        .any(|f| raw.contains(&format!("\"{f}\":\"")))
    {
        return Cow::Borrowed(raw);
    }
    let Ok(mut line) = serde_json::from_str::<Value>(raw.trim_end()) else {
        return Cow::Borrowed(raw);
    };
    let mut changed = false;
    if let Some(fields) = line.get_mut("fields").and_then(Value::as_object_mut) {
        for name in JSON_FIELDS {
            let parsed = match fields.get(*name) {
                Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
                _ => None,
            };
            if let Some(value) = parsed.filter(|v| v.is_array() || v.is_object()) {
                fields.insert((*name).to_owned(), value);
                changed = true;
            }
        }
    }
    if changed {
        Cow::Owned(line.to_string())
    } else {
        Cow::Borrowed(raw)
    }
}

impl Drop for RedactingLine {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let raw = String::from_utf8_lossy(&self.buf);
        let raw = expand_json_fields(&raw);
        let mut line = sanitize_line(&raw, self.budget);
        if line.is_empty() {
            return;
        }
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
    fn the_places_a_lookup_tried_are_an_array_and_still_redacted() {
        let token = ["gh", "p_", &"Zz9".repeat(12)].concat();
        let tried = serde_json::json!([
            {"program": "claude", "path": "/usr/bin", "result": "not found"},
            {"program": "claude", "path": format!("/opt/{token}"), "result": "folder missing"},
        ])
        .to_string();
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::warn!(driver = "claudeAgent", outcome = "not found", tried = %tried, "provider lookup");
        });
        assert_eq!(lines.len(), 1);
        let line: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        let steps = line["fields"]["tried"].as_array().expect("an array");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["path"], "/usr/bin");
        assert_eq!(steps[0]["result"], "not found");
        assert!(!lines[0].contains(&token), "{}", lines[0]);
        // Any other field stays as it was written.
        assert_eq!(line["fields"]["outcome"], "not found");
    }

    #[test]
    fn a_field_that_is_not_json_is_left_as_text() {
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::info!(tried = "[not json", "provider lookup");
        });
        let line: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(line["fields"]["tried"], "[not json");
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
    fn single_use_secret_handles_never_reach_the_log() {
        let handle = format!("secret-ref:{}", "c0ffee42".repeat(4));
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::warn!(detail = %format!("spent {handle}"), "oops");
            tracing::warn!("message carries {handle} too");
        });
        for line in &lines {
            assert!(!line.contains("c0ffee42"), "a handle reached the log");
            assert!(line.contains("secret-ref:[hidden]"));
        }
        assert!(!scrub_text(&format!("panicked: {handle}")).contains("c0ffee42"));
    }

    #[test]
    fn stderr_and_panic_reports_are_scrubbed() {
        let users = "Users";
        let email = ["sam", "example.org"].join("@");
        let panic =
            format!("panicked at src/x.rs:1:1:\nopen /{users}/sam/.tamma/seat for {email}: denied");
        let trace = format!("   0: tammad::run\n             at /{users}/sam/src/main.rs:9:5");
        for out in [scrub_text(&panic), panic_report(&panic, Some(&trace))] {
            assert!(!out.contains("sam"), "{out}");
            assert!(out.contains("~/.tamma/seat"), "{out}");
        }
    }

    #[test]
    fn log_lines_carry_no_email_home_path_or_pairing_code() {
        let email = ["sam", "example.org"].join("@");
        // Home paths are built at runtime so no literal one sits in the source.
        let users = "Users";
        let repo = format!("/{users}/sam/Code/app");
        let win = format!(r"C:\{users}\Sam\app");
        let lines = capture_logs(DEFAULT_LOG_BUDGET, || {
            tracing::info!(
                account = %email,
                repo = %repo,
                win = %win,
                "paired with code TM-7K3QX-M9P2R for {email}"
            );
        });
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        for leaked in ["sam", "Sam", "7K3QX"] {
            assert!(!line.contains(leaked), "{line}");
        }
        let v: serde_json::Value = serde_json::from_str(line).expect("still valid JSON");
        assert_eq!(v["fields"]["repo"], "~/Code/app");
        assert_eq!(v["fields"]["account"], "[EMAIL]");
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

    #[test]
    fn tight_budgets_leave_room_for_the_newline() {
        let raw = serde_json::json!({"message": "🦀\"".repeat(100)}).to_string();
        for budget in 0..=80 {
            let line = sanitize_line(&raw, budget);
            if budget < 3 {
                assert!(line.is_empty());
            } else {
                assert!(line.len() < budget, "{budget}-byte budget: {line}");
                let record: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert!(record.is_object());
                if budget > r#"{"truncated":true}"#.len() {
                    assert_eq!(record["truncated"], true);
                }
            }
        }

        let capture = Capture::default();
        let writer = RedactingMakeWriter::new(capture.clone(), 48);
        writer.make_writer().write_all(raw.as_bytes()).unwrap();
        let bytes = capture.0.lock().unwrap();
        assert!(bytes.len() <= 48);
        assert_eq!(bytes.last(), Some(&b'\n'));
        let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(record["truncated"], true);
    }

    #[test]
    fn json_log_sanitizer_scrubs_ansi_c_quoted_escaped_apostrophe() {
        let raw = serde_json::json!({
            "level": "INFO",
            "fields": {
                "command": "export API_TOKEN=$'sample\\' private value'; npm test"
            }
        })
        .to_string();
        let line = sanitize_line(&raw, DEFAULT_LOG_BUDGET);
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        let cmd = parsed["fields"]["command"].as_str().unwrap();
        assert!(!cmd.contains("sample"), "{cmd}");
        assert!(!cmd.contains("private value"), "{cmd}");
        assert!(cmd.contains("npm test"), "{cmd}");
        assert_eq!(cmd, "export API_TOKEN=$'[REDACTED]'; npm test");
    }
}
