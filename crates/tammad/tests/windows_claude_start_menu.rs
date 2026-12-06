//! The real Claude Code, installed the official way on a Windows runner, found by the built
//! `tammad` started the way Desktop starts it from the Start menu: a bare environment whose
//! `PATH` holds only the system folders, never the folder Claude Code is in. Run explicitly by
//! the "Provider detection (Windows)" job after it installs Claude Code (`CLAUDE_INSTALL_DIR`
//! names the folder the installer used).
//!
//! It checks what the person sees: Settings' check by tool and by account finds `claude` and
//! reads its version, and writes one `provider lookup` entry to the daemon's log naming each
//! place tried. Then a real turn on the account: the daemon starts Claude Code exactly as for
//! any run (the Claude driver's `spawn_peer`, with the account's environment built from the
//! daemon's), and Claude Code answers. The runner isn't signed in, so its answer is its own
//! "Not logged in · Please run /login" (`auth_expired`), which only a started Claude Code gives.
//!
//! What each install leg proves: `native` and `npm` are found through the install folders
//! Tamma knows (`%USERPROFILE%\.local\bin`, `%APPDATA%\npm`) even with no `PATH` read at all;
//! `npm-custom-prefix` and `native-registry-only` are in a folder only the user `Path` in the
//! registry names, so they are found only if the registry is read.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(clippy::disallowed_types)]

mod start_menu;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

fn install_dir() -> PathBuf {
    PathBuf::from(std::env::var("CLAUDE_INSTALL_DIR").expect("CLAUDE_INSTALL_DIR"))
}

/// `detection` found `claude` in the install folder and read its version.
fn assert_found(what: &str, detection: &Value) {
    println!("{what}: {detection}");
    assert_eq!(detection["installed"], true, "{what}: {detection}");
    let path = detection["binary_path"].as_str().expect("a path");
    assert!(
        start_menu::is_under(Path::new(path), &install_dir()),
        "{what}: found {path}, not in {}",
        install_dir().display()
    );
    let version = detection["version"].as_str().expect("a version");
    assert!(
        version.chars().next().is_some_and(|c| c.is_ascii_digit()),
        "{what}: version {version}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Claude Code installed by the Windows CI job"]
async fn claude_is_found_and_runs_from_a_start_menu_environment() {
    let env = start_menu::start_menu_env(&install_dir());
    let (daemon, mut c) = start_menu::start(&env).await;

    // Settings checks the tool before any account exists...
    let by_tool = c
        .call("provider.detect", json!({"driver": "claudeAgent"}))
        .await
        .unwrap();
    assert_found("by tool", &by_tool);

    // ...and each account (its own restricted environment).
    c.call(
        "provider.account.register",
        json!({"instance_id": "win", "driver": "claudeAgent", "models": ["sonnet"]}),
    )
    .await
    .unwrap();
    let by_account = c
        .call("provider.detect", json!({"instance_id": "win"}))
        .await
        .unwrap();
    assert_found("by account", &by_account);

    // The log has where it looked: the places tried, as an array, the last one the program.
    let entries = daemon.log_entries("provider lookup");
    let entry = entries
        .iter()
        .find(|e| e["fields"]["driver"] == "claudeAgent")
        .unwrap_or_else(|| panic!("no provider lookup entry for claudeAgent: {entries:?}"));
    println!("log entry: {entry}");
    let outcome = entry["fields"]["outcome"].as_str().unwrap();
    assert!(outcome.starts_with("found; version "), "{entry}");
    let tried = entry["fields"]["tried"]
        .as_array()
        .expect("tried is an array");
    let last = tried.last().expect("a place tried");
    assert_eq!(last["result"], "found", "{entry}");
    assert!(
        last["path"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("claude"),
        "{entry}"
    );
    assert!(tried
        .iter()
        .all(|t| t["program"].is_string() && t["result"].is_string()));

    // A real turn on the account: the daemon starts Claude Code as for any run.
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "implementer", "scope": {"role": "implementer"},
            "entries": [{"instance_id": "win", "model": "sonnet"}]}}),
    )
    .await
    .unwrap();
    let turn = tokio::time::timeout(
        Duration::from_secs(180),
        c.call(
            "provider.turn.run",
            json!({"workflow_id": "start-menu", "role": "implementer", "input": "Say hello."}),
        ),
    )
    .await
    .expect("the turn ended");
    let turn = turn.unwrap_or_else(|e| panic!("the turn wasn't run: {e}"));
    println!("turn: {turn}");
    // Claude Code started and answered for itself: signed out, its own "Not logged in · Please
    // run /login", which the driver reports as `auth_expired`. A start that failed would be
    // `unavailable` ("not installed on the isolated PATH", "could not start the Claude peer").
    let attempt = turn["attempts"]
        .as_array()
        .and_then(|a| a.iter().find(|a| a["instance_id"] == "win"))
        .unwrap_or_else(|| panic!("no attempt on the account: {turn}"));
    let error = &attempt["error"];
    assert_eq!(error["kind"], "auth_expired", "{turn}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|m| m.to_ascii_lowercase().contains("/login")),
        "not Claude Code's own answer: {turn}"
    );
}
