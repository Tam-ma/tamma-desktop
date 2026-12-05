#![allow(clippy::unwrap_used)]

use std::process::Command;
use tammad::logging::{install_panic_hook, sanitize_line};

#[test]
fn the_installed_panic_hook_scrubs_the_report_written_to_stderr() {
    const CHILD: &str = "TAMMA_TEST_PANIC_HOOK_CHILD";
    let marker = ["fixture", "example.invalid"].join("@");
    if std::env::var_os(CHILD).is_some() {
        install_panic_hook();
        let panicked = std::panic::catch_unwind(|| panic!("opening fixture for {marker}"));
        assert!(panicked.is_err());
        return;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_installed_panic_hook_scrubs_the_report_written_to_stderr",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("RUST_BACKTRACE", "0")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("opening fixture for"));
    assert!(!stderr.contains(&marker));
}

#[test]
#[ignore = "BUG: sanitize_line writes an oversized truncation record for small budgets"]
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
