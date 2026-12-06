#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use std::process::Command;
use tammad::logging::{install_panic_hook, sanitize_line};

#[test]
fn path_diagnostics_report_ordered_entries_and_only_the_shell_outcome() {
    use std::io::{Read, Seek};
    use tamma_core::tool_path::{LoginShell, Refreshed, ToolPath};

    let mut capture = tempfile::tempfile().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_env_filter("tammad::tool_path=info")
        .with_writer(std::sync::Mutex::new(capture.try_clone().unwrap()))
        .finish();
    let mut expected = Vec::new();
    tracing::subscriber::with_default(subscriber, || {
        tammad::tool_path::log_state(None);
        for login_shell in [
            LoginShell::Found("fixture-shell-output".into()),
            LoginShell::Skipped,
            LoginShell::TimedOut,
            LoginShell::Failed("fixture-shell-error"),
        ] {
            expected.push(match &login_shell {
                LoginShell::Found(_) => "found",
                LoginShell::Skipped => "skipped",
                LoginShell::TimedOut => "timed_out",
                LoginShell::Failed(_) => "failed",
            });
            tammad::tool_path::log_state(Some(&Refreshed {
                path: ToolPath {
                    entries: vec!["fixture-first".into(), "fixture-second".into()],
                    login_shell,
                },
                fresh: true,
                changed: true,
            }));
        }
    });
    capture.rewind().unwrap();
    let mut output = String::new();
    capture.read_to_string(&mut output).unwrap();
    assert!(!output.contains("fixture-shell-"));
    let mut outcomes = Vec::new();
    for line in output.lines() {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        let fields = &record["fields"];
        assert_eq!(fields["message"], "tool PATH resolved");
        let delimiter = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(
            fields["path"],
            format!("fixture-first{delimiter}fixture-second")
        );
        outcomes.push(fields["login_shell"].as_str().unwrap().to_owned());
    }
    assert_eq!(outcomes, expected);
}

#[test]
fn the_installed_panic_hook_scrubs_the_report_written_to_stderr() {
    const CHILD: &str = "TAMMA_TEST_PANIC_HOOK_CHILD";
    let marker = ["fixture", "example.invalid"].join("@");
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let root = tamma_core::StateRoot::open(dir.path()).unwrap();
        tammad::logging::init(&root, true).unwrap();
        assert!(tammad::logging::init(&root, true).is_err());
        install_panic_hook();
        let panicked = std::panic::catch_unwind(|| panic!("opening fixture for {marker}"));
        assert!(panicked.is_err());
        let record = std::fs::read_to_string(root.log_path()).unwrap();
        assert!(record.contains("opening fixture for"));
        assert!(!record.contains(&marker));
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_installed_panic_hook_scrubs_the_report_written_to_stderr",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("RUST_BACKTRACE", "1")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("opening fixture for"));
    assert!(!stderr.contains(&marker));
}

#[test]
fn a_truncated_log_record_and_its_newline_fit_the_requested_budget() {
    let budget = 48;
    let raw = serde_json::json!({"message": "x".repeat(300)}).to_string();
    let line = sanitize_line(&raw, budget);
    let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(parsed["truncated"], true);
    assert!(
        line.len() < budget,
        "{} bytes plus newline for a {budget}-byte budget",
        line.len()
    );
}

#[test]
fn diagnostics_buffer_the_whole_line_until_it_can_be_redacted() {
    use std::io::{Read, Seek, Write};
    use tracing_subscriber::fmt::MakeWriter;
    let mut capture = tempfile::tempfile().unwrap();
    let sink = tammad::logging::RedactingMakeWriter::new(capture.try_clone().unwrap(), 1024);
    let mut line = sink.make_writer();
    let address = ["fixture", "example.invalid"].join("@");
    write!(&mut line, "checking {address}").unwrap();
    line.flush().unwrap();
    assert_eq!(capture.metadata().unwrap().len(), 0);
    assert!(format!("{sink:?}").contains("1024"));
    let diagnostic = format!("{line:?}");
    assert!(diagnostic.contains(&("checking ".len() + address.len()).to_string()));
    assert!(!diagnostic.contains(&address));
    drop(line);
    capture.rewind().unwrap();
    let mut recorded = String::new();
    capture.read_to_string(&mut recorded).unwrap();
    assert!(recorded.starts_with("checking "));
    assert!(!recorded.contains(&address));
    assert!(recorded.ends_with('\n'));
}
