//! Daemon-less CLI contracts: argument parsing, help/version, exit codes and `--json` errors.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::*;

#[test]
fn version_and_help() {
    let home = Home::new();
    let out = tamma(home.path(), &["--version"]);
    assert_eq!(code(&out), 0);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("tamma {}", env!("CARGO_PKG_VERSION"))
    );
    let out = tamma(home.path(), &["--help"]);
    assert_eq!(code(&out), 0);
    let help = String::from_utf8_lossy(&out.stdout);
    for cmd in [
        "status",
        "daemon",
        "inbox",
        "dial",
        "accounts",
        "threads",
        "replay",
        "definitions",
        "run",
        "start",
        "desktop",
    ] {
        assert!(help.contains(cmd), "help is missing `{cmd}`:\n{help}");
    }
    let out = tamma(home.path(), &["run", "--help"]);
    let run_help = String::from_utf8_lossy(&out.stdout);
    assert!(run_help.contains("--list-definitions"), "{run_help}");
    assert!(run_help.contains("--no-wait"), "{run_help}");
    assert!(run_help.contains("tamma definitions"), "{run_help}");
    let out = tamma(home.path(), &["replay", "--help"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("--after-seq"));
}

#[test]
fn usage_errors_exit_2() {
    let home = Home::new();
    for args in [
        &["dial", "-1"][..],
        &["dial", "101"],
        &["status", "--bogus"],
        &["replay"],
        &["start", "-i", "--mode", "service"],
        &["daemon"],
        &["nonsense"],
    ] {
        let out = tamma(home.path(), args);
        assert_eq!(
            code(&out),
            2,
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    // `tamma dial 0` is valid CLI syntax (passes argument parsing and hits the interactive-TTY
    // governance gate before contacting the daemon -> exit 9, not usage error 2).
    let out = tamma(home.path(), &["dial", "0"]);
    assert_eq!(code(&out), 9, "{}", String::from_utf8_lossy(&out.stderr));
    // Read-only `tamma dial` (no value) bypasses the governance gate and reaches the daemon check -> exit 5.
    let out = tamma(home.path(), &["dial"]);
    assert_eq!(code(&out), 5, "{}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn daemon_unavailable_is_exit_5_with_json_error() {
    let home = Home::new();
    let out = tamma(home.path(), &["status"]);
    assert_eq!(code(&out), 5);
    assert!(String::from_utf8_lossy(&out.stderr).contains("tammad is not running"));
    assert!(out.stdout.is_empty(), "human errors go to stderr");

    let out = tamma(home.path(), &["inbox", "--json"]);
    assert_eq!(code(&out), 5);
    let v = stdout_json(&out);
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], 5);
    assert_eq!(v["error"]["category"], "daemon_unavailable");
    assert_eq!(v["error"]["retryable"], true);

    let out = tamma(home.path(), &["daemon", "ping"]);
    assert_eq!(code(&out), 5);
}

#[test]
fn daemon_status_and_stop_when_stopped() {
    let home = Home::new();
    let out = tamma(home.path(), &["daemon", "status", "--json"]);
    assert_eq!(code(&out), 5);
    let v = stdout_json(&out);
    assert_eq!(v["command"], "daemon.status");
    assert_eq!(v["daemon"]["running"], false);

    let out = tamma(home.path(), &["daemon", "stop", "--json"]);
    assert_eq!(code(&out), 0, "stop is idempotent");
    assert_eq!(stdout_json(&out)["stopped"], false);
}

#[test]
fn desktop_route_without_launch() {
    let home = Home::new();
    let out = tamma(
        home.path(),
        &["desktop", "--workflow", "wf 1", "--no-launch", "--json"],
    );
    assert_eq!(code(&out), 0);
    let v = stdout_json(&out);
    assert_eq!(v["route"], "tamma://workflow/wf%201");
    assert_eq!(v["launched"], false);
    assert_eq!(v["workflowId"], "wf 1");
    let out = tamma(home.path(), &["desktop", "--no-launch"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "tamma://inbox");
}

#[test]
fn interactive_mode_refuses_redirected_io() {
    let home = Home::new();
    for args in [&[][..], &["start"], &["start", "-i"]] {
        let out = tamma(home.path(), args);
        assert_eq!(code(&out), 2, "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("needs a terminal"));
    }
}

#[test]
fn relative_home_is_a_config_error() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_tamma"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .args(["--home", "relative/dir", "status", "--json"])
        .env("TAMMA_NO_BOOTSTRAP", "1")
        .output()
        .unwrap();
    assert_eq!(code(&out), 3);
    assert_eq!(stdout_json(&out)["error"]["category"], "config");
}

/// Smoke check of the cold-start path (the 15 ms budget is measured on release builds; this
/// guards against accidentally doing runtime/socket/state work before argument parsing).
#[test]
fn version_cold_start_is_fast() {
    let home = Home::new();
    let _ = tamma(home.path(), &["--version"]); // warm the page cache
    let mut samples: Vec<Duration> = (0..15)
        .map(|_| {
            let t = Instant::now();
            let out = tamma(home.path(), &["--version"]);
            assert_eq!(code(&out), 0);
            t.elapsed()
        })
        .collect();
    samples.sort();
    let p50 = samples[samples.len() / 2];
    eprintln!("tamma --version p50 = {p50:?} (debug build)");
    assert!(p50 < Duration::from_millis(250), "p50 {p50:?}");
}

#[test]
fn mcp_stdio_serves_jsonrpc_without_a_daemon() {
    use std::io::Write;
    use std::process::Stdio;

    let home = Home::new();
    let mut child = tamma_cmd(home.path(), &["mcp", "--tools", "tamma_thread_list"])
        .env_remove("TAMMA_MCP_TOOLS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for msg in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tamma_thread_list","arguments":{}}}"#,
        ] {
            writeln!(stdin, "{msg}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("stdout carries JSON-RPC only"))
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "tamma");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(
        lines[2]["result"]["isError"], true,
        "no daemon → tool error"
    );
    assert!(
        !home.root.pid_path().exists(),
        "mcp never bootstraps the daemon"
    );

    let bad = tamma(home.path(), &["mcp", "--tools", "tamma_shell"]);
    assert_ne!(code(&bad), 0);
}

#[test]
fn mcp_agent_profile_honors_the_token_and_environment_allowlist() {
    use std::io::Write;
    use std::process::Stdio;
    let home = Home::new();
    for (args, token) in [
        (&["mcp", "--tools", "agent"][..], None),
        (
            &["mcp", "--tools", "agent"][..],
            Some("stdio-credential-fixture"),
        ),
        (&["mcp"][..], None),
        (&["mcp"][..], Some("stdio-credential-fixture")),
    ] {
        let mut cmd = tamma_cmd(home.path(), args);
        cmd.env("TAMMA_MCP_TOOLS", "tamma_thread_send,tamma_thread_messages")
            .env_remove("TAMMA_AGENT_TOKEN")
            .env_remove("TAMMA_AGENT_CONFIG");
        if let Some(token) = token {
            cmd.env("TAMMA_AGENT_TOKEN", token);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for method in ["initialize", "tools/list"] {
            writeln!(
                input,
                "{}",
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":method})
            )
            .unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(!stdout.contains("stdio-credential-fixture"));
        let reply: serde_json::Value =
            serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        let tools = reply["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1 + usize::from(token.is_some()));
        assert_eq!(
            tools.iter().any(|d| d["name"] == "tamma_thread_send"),
            token.is_some()
        );
    }
}

#[cfg(unix)]
#[test]
fn desktop_opener_receives_one_url_and_reports_its_exit_status() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let tools = home.tools();
    let exe = tools.join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    let captured = tools.join("received");
    std::fs::write(&exe,"#!/bin/sh\n[ \"$#\" = 1 ] || exit 2\nprintf '%s' \"$1\" > \"$CAPTURE\"\nexit \"$RESULT\"\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (result, expected) in [("0", 0), ("1", 1)] {
        let output = tamma_cmd(home.path(), &["--json", "desktop", "--workflow", "wf-1"])
            .env("PATH", &tools)
            .env("CAPTURE", &captured)
            .env("RESULT", result)
            .output()
            .unwrap();
        assert_eq!(
            code(&output),
            expected,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&captured).unwrap(),
            "tamma://workflow/wf-1"
        );
    }
}
