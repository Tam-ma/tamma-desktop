//! Operator-visible output driven by deterministic replies over the normal IPC transport.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;

use serde_json::{json, Value};
#[path = "common/scripted.rs"]
mod scripted;
/// Exercise the real executable. The fake checks selected public arguments before replying.
async fn invoke(args: &[&str], method: &str, params: Value, reply: Value) -> (i32, String) {
    invoke_sequence(args, vec![(method, params, reply)]).await
}

async fn invoke_sequence(args: &[&str], calls: Vec<(&str, Value, Value)>) -> (i32, String) {
    scripted::run(
        args,
        calls
            .into_iter()
            .map(|(method, params, result)| (method, params, Ok(result)))
            .collect(),
    )
    .await
}

#[tokio::test]
async fn thread_and_comment_output_uses_the_daemons_returned_identifiers() {
    for (args, method, params, reply, fragment) in [
        (
            vec!["threads", "send", "p", "hi", "--mode", "queue"],
            "thread.send",
            json!({"thread_id":"p","text":"hi","mode":"queue"}),
            json!({"outcome":"accepted for later"}),
            "accepted for later",
        ),
        (
            vec!["threads", "wait", "p", "--timeout", "1051"],
            "thread.wait",
            json!({"thread_id":"p","timeout_ms":1051}),
            json!({"state":"completed"}),
            "completed",
        ),
        (
            vec!["threads", "tree", "p"],
            "thread.tree",
            json!({"thread_id":"p"}),
            json!({"root":{"thread_id":"p","status":"open","title":"Parent","children":[{"thread_id":"c","work_state":"closed","role_id":"tester"}]}}),
            "└ c [closed] tester",
        ),
        (
            vec![
                "threads",
                "delegate",
                "p",
                "--role",
                "developer",
                "--task",
                "build",
                "--title",
                "Fix",
                "--isolation",
                "worktree",
            ],
            "thread.delegate",
            json!({"parent_thread_id":"p","role":"developer","task":"build","title":"Fix","isolation":"worktree"}),
            json!({"child_thread_id":"child-42"}),
            "delegated to child-42",
        ),
        (
            vec!["threads", "steer", "p", "revise"],
            "thread.steer",
            json!({"thread_id":"p","text":"revise"}),
            json!({"accepted":true}),
            "steer queued for p",
        ),
        (
            vec!["lawh", "comments", "page", "--workspace", "book"],
            "lawh.comments",
            json!({"page":"page","workspace":"book"}),
            json!({"threads":[{"threadId":"thread-1","section":"intro","text":"needs review"}]}),
            "needs review",
        ),
        (
            vec!["lawh", "comments", "page"],
            "lawh.comments",
            json!({"page":"page"}),
            json!({"comments":[{"commentId":"comment-1","body":"legacy comment"}]}),
            "legacy comment",
        ),
    ] {
        let (code, text) = invoke(&args, method, params, reply).await;
        assert_eq!(code, 0, "{method}");
        assert!(text.contains(fragment), "{method}");
    }
}

#[tokio::test]
async fn run_start_maps_workflow_states_to_shell_exit_codes_and_next_steps() {
    for (state, code) in [
        ("running", 0),
        ("awaiting_children", 0),
        ("awaiting_human", 0),
        ("awaiting_test_command", 0),
        ("completed", 0),
        ("escalated", 9),
        ("suspended", 5),
        ("cancelled", 130),
        ("halted", 8),
    ] {
        let (exit,text)=invoke(&["ai","run","start","issue","--title","Verify","--label","review","--summary","Check","--wait"],"brain.run.start",
            json!({"workflow_id":"issue","issue":{"title":"Verify","summary":"Check","labels":["review"]},"wait":true}),
            json!({"status":state,"run_id":"root","test_command":{"task_id":"confirm-42"},"failed_checks":["test_command"],"last_error_code":"BRAIN.NO_WORKSPACE","children":[{"run_id":"child-17","status":"running"}]})).await;
        assert_eq!(exit, code, "{state}");
        assert!(
            text.contains("child-17")
                && text.contains("Choose a project folder")
                && text.contains("no confirmed test command")
        );
        assert!(text.contains(if state == "awaiting_test_command" {
            "confirm-42"
        } else {
            state
        }));
    }
}

#[tokio::test]
async fn account_model_catalog_and_login_status_render_empty_and_populated_replies() {
    for (state, code) in [("completed", 0), ("pending", 0), ("failed", 4)] {
        let (exit, text) = invoke(
            &["accounts", "login", "work", "--status"],
            "provider.account.login.status",
            json!({"instance_id":"work"}),
            json!({"login":{"status":state,"login_id":"attempt-2","detail":"fixture detail"}}),
        )
        .await;
        assert_eq!(exit, code);
        assert!(text.contains(state) && text.contains("fixture detail"));
    }
    let (exit, text) = invoke(
        &["accounts", "login", "work", "--status"],
        "provider.account.login.status",
        json!({"instance_id":"work"}),
        json!({"login":null}),
    )
    .await;
    assert_eq!(exit, 6);
    assert!(text.contains("no sign-in attempt"));
    for (args, method, reply, expected) in [
        (
            vec!["accounts", "models", "work"],
            "provider.account.status",
            json!({"account":{"models":[]}}),
            "no models recorded",
        ),
        (
            vec!["accounts", "models", "work", "--refresh"],
            "provider.account.models.refresh",
            json!({"models":["tiny","large"],"changed":true}),
            "tiny\nlarge\n(catalog updated)",
        ),
    ] {
        let (exit, text) = invoke(&args, method, json!({"instance_id":"work"}), reply).await;
        assert_eq!(exit, 0);
        assert!(text.contains(expected));
    }
}

#[tokio::test]
async fn cost_preserves_legacy_budget_shapes_and_distinguishes_unknown_from_zero() {
    let (exit,text)=invoke(&["cost","--scope","project"],"provider.budget.status",json!({"scope":"project"}),json!({
        "spend":{"actual":{"usd":"0.00"}}, "estimated":{"usd":"$1.25"},
        "budgets":[{"budget":{},"scope":"team","window":"month","limit_usd":"20.00","status":"paused"},
        {"scope":"project","period":"day","cap_usd":"10.00","state":"open"},{"budget":{}}]
    })).await;
    assert_eq!(exit, 0);
    let words: Vec<_> = text.split_whitespace().collect();
    for fragment in [
        "$0.00",
        "$1.25",
        "unavailable",
        "team",
        "month",
        "20.00",
        "paused",
        "project",
        "day",
        "10.00",
        "open",
        "-",
    ] {
        assert!(words.contains(&fragment), "{fragment}");
    }
}

#[tokio::test]
async fn setup_probe_and_configuration_report_provider_and_repository_details() {
    for (args, method, params, response, code, words) in [
        (
            vec!["accounts", "setup", "a"],
            "provider.account.setup.check",
            json!({"instance_id":"a"}),
            json!({"instance_id":"a","provider":"cli","ready":false,
          "binary":{"program":"fixture","version":"1.2"},"endpoint":{"base_url":"http://localhost"},"auth":{"state":"offline"},
          "steps":[{"done":true,"title":"installed"},{"done":false,"title":"connected"}]}),
            0,
            vec![
                "needs setup",
                "http://localhost",
                "[x] installed",
                "[ ] connected",
            ],
        ),
        (
            vec!["accounts", "probe", "a"],
            "provider.quota.probe",
            json!({"instance_id":"a"}),
            json!({"usage":{"instance_id":"a","probe_supported":false,"windows":[
          {"provenance":"passive_telemetry","label":"observed-window","used_percent":42.2},{"provenance":"local_plan_limit","label":"monthly"}],"runtime":{"driver":"fixture"}}}),
            0,
            vec![
                "Tier 1 unsupported",
                "42%",
                "observed-window",
                "monthly",
                "fixture",
            ],
        ),
        (
            vec!["config", "layers"],
            "config.layers",
            json!({}),
            json!({"layers":{"site":{"source":"admin.toml","status":"present"},"unused":{"layer":"custom","path":"other.toml"}}}),
            0,
            vec!["site", "admin.toml", "custom", "other.toml"],
        ),
        (
            vec!["config", "validate"],
            "config.validate",
            json!({}),
            json!({"valid":false,"diagnostics":[{"level":"error","detail":"unknown setting"}]}),
            3,
            vec!["INVALID", "unknown setting"],
        ),
        (
            vec!["ai", "run", "pending", "wf"],
            "brain.run.pending",
            json!({"run_id":"wf"}),
            json!({"pending":[{"run_id":"wf","wait_id":"wait-1","kind":"question","question":"Continue?","options":[{"id":"yes","label":"Proceed"}]}]}),
            0,
            vec!["wait-1", "Continue?", "Proceed"],
        ),
    ] {
        let (exit, text) = invoke(&args, method, params, response).await;
        assert_eq!(exit, code, "{method}");
        for word in words {
            assert!(text.contains(word), "{method}: {word}");
        }
    }
}

#[tokio::test]
async fn sign_in_status_names_the_next_step_for_each_plan() {
    for (status, registered, enabled, exit, fragment) in [
        ("completed", true, true, 0, "device registered"),
        ("completed", false, false, 0, "does not include"),
        ("completed", false, true, 0, "ai enable"),
        ("pending", false, false, 0, "waiting for approval"),
        ("denied", false, false, 4, "operator declined"),
    ] {
        let (actual,text)=invoke(&["ai","login","--status"],"brain.login.status",json!({}),json!({
            "status":status,"seat_tier":"pro","device_registered":registered,"tamma_ai_enabled":enabled,"reason":"operator declined"
        })).await;
        assert_eq!(actual, exit);
        assert!(text.contains(fragment));
    }
}

#[test]
fn local_io_failure_has_the_same_message_in_human_and_machine_output() {
    use tamma_cli::exit::{CliError, Exit};
    let error = CliError::from(std::io::Error::other("fixture file unavailable"));
    assert_eq!(error.exit, Exit::Internal);
    assert!(error.to_string() == "fixture file unavailable");
    assert!(error.to_json()["error"]["message"] == error.to_string());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_the_interactive_view_restores_the_terminal_and_keeps_the_daemon_available() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let (status, screen) = common::tamma_pty_async(
        home.path(),
        &["start", "--mode", "interactive", "--attach", "fixture"],
        &[],
        "Tamma",
        "/quit\r",
    )
    .await;
    assert_eq!(status, 0);
    let enter = screen.find("\x1b[?1049h").unwrap();
    let leave = screen.rfind("\x1b[?1049l").unwrap();
    assert!(leave > enter);
    let probe = common::tamma_async(home.path(), &["daemon", "ping"]).await;
    assert!(probe.status.success());
    daemon.shutdown().await;
}

#[tokio::test]
async fn workflow_start_passes_literal_arguments_and_reports_pending_decisions() {
    for (state, tasks, code) in [
        ("completed", json!([]), 0),
        ("waiting", json!([]), 0),
        ("waiting", json!([{"id":"review"}]), 0),
        ("failed", json!([]), 8),
        ("rejected", json!([]), 8),
    ] {
        let has_pending = tasks.as_array().is_some_and(|a| !a.is_empty());
        let (exit, text) = invoke(
            &[
                "run",
                "--definition",
                "fixture",
                "--title",
                "Plan",
                "--brief",
                "Do work",
                "--issue",
                "issue-7",
                "--dry-run",
                "--no-person",
                "--test-command",
                "test 'two words'",
                "--lint-command",
                "lint",
                "file",
            ],
            "workflow.start",
            json!({"definition_id":"fixture","title":"Plan","brief":"Do work","issue_id":"issue-7","dry_run":true,"person":false,
            "test_command":["test","two words"],"lint_command":["lint","file"]}),
            json!({"workflow_id":"wf","status":state,"stages":[{"stage_id":"review","state":"open"}],"pending_tasks":tasks}),
        )
        .await;
        assert_eq!(exit, code, "state={state} has_pending={has_pending}");
        assert!(text.contains("review") && text.contains(state));
        assert_eq!(text.contains("decision(s) waiting"), has_pending);
        if has_pending {
            assert!(text.contains("tamma inbox --state pending"), "{text}");
            assert!(text.contains("tamma unattended approvals list"), "{text}");
        }
    }

    // Waiting on a person's decision returns exit 0 (`ok: true`) with `state: "waiting_for_decision"`
    // and `pending_tasks` in `--json` mode (never exit 9 / `ok: false`).
    let (exit, text) = invoke(
        &["--json", "run", "-d", "fixture"],
        "workflow.start",
        json!({"definition_id":"fixture"}),
        json!({"workflow_id":"wf-wait","status":"waiting","stages":[{"stage_id":"plan","state":"waiting"}],"pending_tasks":["task-1"]}),
    )
    .await;
    assert_eq!(exit, 0);
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["workflowId"], "wf-wait");
    assert_eq!(body["state"], "waiting_for_decision");
    assert_eq!(body["pending_tasks"], json!(["task-1"]));

    // `--no-wait` and `--detach` pass `wait: false` so `workflow.start` returns immediately.
    for flag in ["--no-wait", "--detach"] {
        let (exit, text) = invoke(
            &["--json", "run", "-d", "fixture", flag],
            "workflow.start",
            json!({"definition_id":"fixture","wait":false}),
            json!({"workflow_id":"wf-bg","status":"running","stages":[],"pending_tasks":[]}),
        )
        .await;
        assert_eq!(exit, 0, "{flag}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["ok"], true);
        assert_eq!(body["workflowId"], "wf-bg");
    }

    // `tamma definitions` and `tamma run --list-definitions` list catalog definitions in both modes.
    let defs_reply = json!({
        "workflows": [],
        "definitions": [
            {
                "id": "adl.issue-to-pr",
                "version": 1,
                "title": "Fix and merge",
                "description": "End-to-end issue flow",
                "stages": ["research", "plan", "implement"]
            }
        ]
    });
    for args in [vec!["definitions"], vec!["run", "--list-definitions"]] {
        let (exit, text) = invoke(&args, "workflow.list", json!({}), defs_reply.clone()).await;
        assert_eq!(exit, 0, "{args:?}");
        for word in [
            "ID",
            "TITLE",
            "STAGES",
            "DESCRIPTION",
            "adl.issue-to-pr",
            "Fix and merge",
            "research, plan, implement",
        ] {
            assert!(text.contains(word), "{args:?}: missing {word} in:\n{text}");
        }
    }
    let (exit, text) = invoke(
        &["definitions", "--json"],
        "workflow.list",
        json!({}),
        defs_reply,
    )
    .await;
    assert_eq!(exit, 0);
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["command"], "definitions");
    assert_eq!(body["count"], 1);
    assert_eq!(body["definitions"][0]["id"], "adl.issue-to-pr");
}

#[tokio::test]
async fn cancellation_import_and_quota_output_show_the_received_receipt_or_window() {
    let (exit, text) = invoke(
        &["stop", "wf", "--yes", "--reason", "finished"],
        "workflow.cancel",
        json!({"workflow_id":"wf","reason":"finished"}),
        json!({"receipt":"cancel-17"}),
    )
    .await;
    assert_eq!(exit, 0);
    assert!(text.contains("wf") && text.contains("cancel-17"));
    let archive = tempfile::NamedTempFile::new().unwrap();
    let path = archive.path().to_str().unwrap();
    for (args, dry, mode) in [
        (vec!["import", path, "--dry-run"], true, "dry-run"),
        (vec!["import", path], false, "committed"),
    ] {
        let (exit, text) = invoke(
            &args,
            "import.legacy_v1",
            json!({"archive_path":path,"dry_run":dry}),
            json!({"importId":"i1","status":"done","exportId":"e2"}),
        )
        .await;
        assert_eq!(exit, 0);
        assert!(text.contains(mode) && text.contains("i1") && text.contains("e2"));
    }
    let (exit,text)=invoke(&["quotas","--instance","a"],"provider.quota.snapshot",json!({"instance_id":"a"}),json!({
        "accounts":[{"instance_id":"a","windows":[{"name":"burst","used_pct":40},{"name":"daily","percent":50}]}],
        "instances":[{"instance_id":"b","probe_status":"offline"}]
    })).await;
    assert_eq!(exit, 0);
    for word in ["burst", "40", "daily", "50", "offline"] {
        assert!(text.contains(word));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn following_a_workflow_starts_with_committed_history_in_both_output_modes() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let home = common::Home::new();
    let daemon = home.start().await;
    common::seed(&mut common::client(&daemon).await).await;
    for json_mode in [false, true] {
        let mut args = vec!["logs", "--workflow", "wf-1", "--follow", "--after-seq", "0"];
        if json_mode {
            args.push("--json");
        }
        let mut child = common::tamma_cmd(home.path(), &args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let _ = tx.send(BufReader::new(stdout).lines().next());
        });
        let line = rx.recv_timeout(std::time::Duration::from_secs(10));
        let _ = child.kill();
        child.wait().unwrap();
        reader.join().unwrap();
        let first = line.unwrap().unwrap().unwrap();
        if json_mode {
            let event: Value = serde_json::from_str(&first).unwrap();
            assert!(
                event["event"] == "daemon.event"
                    && event["data"]["type"] == "WORKFLOW.START.COMPLETED"
            );
        } else {
            assert!(first.contains("WORKFLOW.START.COMPLETED"));
        }
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn invalid_local_inputs_report_usage_or_configuration_errors_before_submission() {
    let home = common::Home::new();
    let daemon = home.start().await;
    let path = home.path().join("missing-input");
    let file = path.to_str().unwrap();
    for (args, code, message) in [
        (vec!["config", "validate", "--file", file], 3, "cannot read"),
        (
            vec![
                "run",
                "--definition",
                "fixture",
                "--test-command",
                "test 'unfinished",
            ],
            2,
            "unbalanced quoting in test_command",
        ),
        (
            vec![
                "run",
                "--definition",
                "fixture",
                "--lint-command",
                "lint 'unfinished",
            ],
            2,
            "unbalanced quoting in lint_command",
        ),
        (
            vec![
                "inbox", "respond", "task-1", "--option", "revise", "-m", "  ",
            ],
            2,
            "requires feedback",
        ),
    ] {
        let mut args = args;
        args.insert(0, "--json");
        let out = common::tamma_async(home.path(), &args).await;
        assert_eq!(common::code(&out), code, "{message}");
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains(message)),
            "{message}"
        );
    }
    daemon.shutdown().await;
}

#[test]
fn invalid_operation_selections_never_produce_a_partial_dataset() {
    let home = common::Home::new();
    let record = json!({"operation_id":"a","run":1,"project":1,"generation":0,"phase":1,"heldout":true,"point":"P4"});
    let path = home.path().join("selection.json");
    for (changes, message) in [
        (json!({}), "Duplicate operation"),
        (
            json!({"operation_id":"b","project":2}),
            "Inconsistent project or split",
        ),
        (
            json!({"operation_id":"b","run":2,"heldout":false}),
            "Inconsistent project or split",
        ),
        (
            json!({"operation_id":"b","candidate":{"event_id":"e","action":"ask","probability":1.1}}),
            "unknown label",
        ),
        (
            json!({"operation_id":"b","candidate":{"event_id":"e","action":"unknown","probability":1.0}}),
            "unknown label",
        ),
        (
            json!({"operation_id":"b","point":"P8"}),
            "Unknown decision point",
        ),
    ] {
        let mut other = record.clone();
        for (k, v) in changes.as_object().unwrap() {
            other[k] = v.clone();
        }
        std::fs::write(&path, serde_json::to_vec(&json!([record, other])).unwrap()).unwrap();
        let out = common::tamma(
            home.path(),
            &[
                "--json",
                "export-decisions",
                "--consent",
                "--index",
                path.to_str().unwrap(),
            ],
        );
        assert_eq!(common::code(&out), 2);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains(message)),
            "{message}"
        );
        assert!(body.get("dataset").is_none());
    }
}

#[tokio::test]
async fn a_file_answer_is_trimmed_for_the_wait_consumer_and_omitted_when_blank() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("answer");
    for (contents, answer) in [("  proceed\n", json!("proceed")), ("\n  ", Value::Null)] {
        std::fs::write(&file, contents).unwrap();
        let (exit, human) = invoke(
            &["ai", "run", "respond", "run-1", "wait-2", "ok", "--answered-by","auto","--answer-file",file.to_str().unwrap()],
            "brain.run.respond",
            json!({"run_id":"run-1","wait_id":"wait-2","choice":"ok","answered_by":"auto","answer":answer}),
            json!({"accepted":true}),
        ).await;
        assert_eq!(exit, 0);
        assert!(human.contains("answered wait-2 on run-1 with ok"));
    }
}

#[tokio::test]
async fn pairing_invitation_payload_requires_the_explicit_output_flag() {
    for show in [false, true] {
        let mut args = vec!["pair", "--json"];
        if show {
            args.push("--show-payload");
        }
        let (code,text) = invoke(&args, "device.pair.start", json!({}), json!({
            "invitationId":"invite-1","expiresAt":"soon","hostId":"h1",
            "signingFingerprint":"public-fingerprint","noiseFingerprint":"public-noise","uri":"fixture-invitation"
        })).await;
        assert_eq!(code, 0);
        let result: Value = serde_json::from_str(&text).unwrap();
        assert!(result["sessionId"] == "invite-1" && result["hostId"] == "h1");
        assert_eq!(result.get("payload").is_some(), show);
        assert!(
            show == text.contains("fixture-invitation"),
            "invitation visibility disagrees with flag"
        );
    }
}

#[tokio::test]
async fn device_list_combines_the_registry_with_pending_requests_and_revoke_names_its_target() {
    for populated in [true, false] {
        let (devices, pending) = if populated {
            (
                json!([{"deviceId":"paired-id","label":"Phone","platform":"iOS","status":"active"}]),
                json!([{"requestId":"request-42","deviceId":"new-id","label":"Tablet","sas":"WXYZ"}]),
            )
        } else {
            (json!([]), json!([]))
        };
        let (code, text) = invoke_sequence(
            &["devices", "list"],
            vec![
                ("device.list", json!({}), json!({"devices":devices})),
                ("device.pair.pending", json!({}), json!({"pending":pending})),
            ],
        )
        .await;
        assert_eq!(code, 0);
        if populated {
            for field in ["paired-id", "Phone", "request-42", "Tablet", "WXYZ"] {
                assert!(text.contains(field), "device information missing");
            }
        } else {
            assert!(text.contains("no paired devices") && !text.contains("pending approval"));
        }
    }
    let (code, text) = invoke(
        &["devices", "revoke", "old-id"],
        "device.revoke",
        json!({"deviceId":"old-id"}),
        json!({"status":"revoked"}),
    )
    .await;
    assert_eq!(code, 0);
    assert!(text.contains("revoked old-id"));
}

#[tokio::test]
async fn storage_lists_sizes_and_clears_one_row_after_its_preview() {
    let report = json!({"measuring": false, "report": {
    "measured_at": "2026-12-06T10:00:00Z", "took_ms": 12, "total_bytes": 3_221_225_472u64,
    "sections": [
        {"id": "event_store", "status": "measured", "kept_forever": true, "bytes": 2_147_483_648u64,
         "rows": [{"id": "database", "kind": "event_database", "bytes": 2_147_483_648u64, "files": 3, "durable": true}]},
        {"id": "worktrees", "status": "measured", "kept_forever": false, "bytes": 1_073_741_824u64,
         "rows": [{"id": "worktree:wt-1", "kind": "worktree", "group": "app", "label": "tamma/wt-1",
                   "bytes": 1_073_741_824u64, "files": 9, "durable": false,
                   "clear_action": "storage.clear.worktree", "note": "run_finished"}]},
        {"id": "checkpoints", "status": "unavailable", "kept_forever": false, "bytes": 0, "rows": []},
        {"id": "provider_tools", "status": "measured", "kept_forever": false, "bytes": 12,
         "rows": [{"id": "account:work", "kind": "provider_account", "label": "work", "bytes": 12, "files": 1, "durable": true}]},
        {"id": "context_store", "status": "planned", "kept_forever": false, "bytes": 0, "rows": []}
    ]}});
    let (exit, text) = invoke(&["storage"], "storage.report", json!({}), report).await;
    assert_eq!(exit, 0);
    for fragment in [
        "Total 3.0 GB",
        "kept forever",
        "app · tamma/wt-1",
        "1.0 GB",
        "tamma storage clear worktrees worktree:wt-1",
        "(run_finished)",
        "(planned)",
        "(unavailable)",
        "provider_account work",
        "12 B",
        "kept",
    ] {
        assert!(text.contains(fragment), "{fragment}: {text}");
    }

    let (exit, text) = invoke(
        &["storage"],
        "storage.report",
        json!({}),
        json!({"report": null, "measuring": true}),
    )
    .await;
    assert_eq!(exit, 0);
    assert!(text.contains("Measuring now"));

    let (exit, text) = invoke(
        &["storage", "refresh"],
        "storage.refresh",
        json!({}),
        json!({"measuring": true}),
    )
    .await;
    assert_eq!(exit, 0);
    assert!(text.contains("Measuring in the background"));

    let target = json!({"section": "logs", "row": "old_logs"});
    let (exit, text) = invoke_sequence(
        &["storage", "clear", "logs", "old_logs", "--yes"],
        vec![
            ("storage.clear.preview", target,
             json!({"token": "t-1", "action": "storage.clear.logs", "paths": ["/x/logs/tammad.jsonl.1"], "bytes": 2048, "files": 1})),
            // The clear names the preview it confirms.
            ("storage.clear", json!({"section": "logs", "row": "old_logs", "token": "t-1"}),
             json!({"action": "storage.clear.logs", "bytes_freed": 2048, "items_removed": 1, "items_failed": 0, "errors": []})),
        ],
    )
    .await;
    assert_eq!(exit, 0);
    assert!(text.contains("storage.clear.logs: freed 2.0 KB"), "{text}");
    assert!(!text.contains("couldn't"), "{text}");

    // Items that couldn't be removed are named.
    let (exit, text) = invoke_sequence(
        &["storage", "clear", "evidence", "run_evidence", "--yes"],
        vec![
            ("storage.clear.preview", json!({"section": "evidence", "row": "run_evidence"}),
             json!({"token": "t-2", "action": "storage.clear.evidence", "paths": ["/a", "/b"], "bytes": 4096, "files": 2})),
            ("storage.clear", json!({"section": "evidence", "row": "run_evidence", "token": "t-2"}),
             json!({"action": "storage.clear.evidence", "bytes_freed": 2048, "items_removed": 1, "items_failed": 1, "errors": ["/b: permission denied"]})),
        ],
    )
    .await;
    assert_eq!(exit, 0);
    assert!(
        text.contains("freed 2.0 KB; 1 couldn't be removed:"),
        "{text}"
    );
    assert!(text.contains("/b: permission denied"), "{text}");
}

#[tokio::test]
async fn storage_clear_without_yes_refuses_in_scripts() {
    let target = json!({"section": "logs", "row": "old_logs"});
    let (exit, _) = invoke(
        &["storage", "clear", "logs", "old_logs"],
        "storage.clear.preview",
        target,
        json!({"action": "storage.clear.logs", "paths": [], "bytes": 0, "files": 0}),
    )
    .await;
    assert_eq!(exit, 2);
}
