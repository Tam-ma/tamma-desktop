//! Exercise the operator's error handling when the daemon refuses a request mid-command.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
#[path = "common/scripted.rs"]
mod scripted;

use scripted::Call;
use serde_json::{json, Value};

fn ok(method: &'static str, result: Value) -> Call<'static> {
    (method, json!({}), Ok(result))
}

fn denied(method: &'static str) -> Call<'static> {
    (
        method,
        json!({}),
        Err(json!({"code":-32603,"message":"fixture refusal","data":{"code":"BRAIN.UNAVAILABLE"}})),
    )
}

#[tokio::test]
async fn unattended_setup_returns_the_classified_error_from_the_step_that_failed() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), b"test.fixture.value").unwrap();
    let path = file.path().to_str().unwrap();
    for (args, calls) in [
        (vec!["decisions-consent"], vec![denied("config.set_local")]),
        (
            vec!["automation-level", "40"],
            vec![denied("governance.dial.set")],
        ),
        (
            vec!["brain-configure", "--tamma-ai", "off"],
            vec![denied("brain.configure")],
        ),
        (vec!["engine", "lite"], vec![denied("brain.configure")]),
        (
            vec!["workflow-consent"],
            vec![denied("brain.workflow_consent")],
        ),
        (
            vec!["workflow-consent"],
            vec![
                ok("brain.workflow_consent", json!({})),
                denied("brain.status"),
            ],
        ),
        (
            vec!["ranking", "--accept-suggested"],
            vec![denied("provider.roles.get")],
        ),
        (
            vec!["ranking", "--accept-suggested"],
            vec![
                ok(
                    "provider.roles.get",
                    json!({"suggested":[{"instance_id":"provider"}],"roles":[{"id":"review"}]}),
                ),
                denied("provider.roles.set"),
            ],
        ),
        (
            vec!["tutorial", "--complete"],
            vec![denied("governance.dial.get")],
        ),
        (
            vec!["tutorial", "--complete", "--level", "40"],
            vec![denied("governance.tutorial.complete")],
        ),
        (
            vec!["signin", "--token-file", path],
            vec![denied("brain.auth.set_session")],
        ),
        (
            vec!["decisions-key", "--key-file", path],
            vec![
                ok("decision.key.set", json!({"present":true})),
                denied("decision.key.verify"),
            ],
        ),
        (
            vec!["approvals", "list"],
            vec![ok("task.inbox", json!({})), denied("provider.turn.list")],
        ),
        (
            vec!["approvals", "list"],
            vec![
                ok("task.inbox", json!({})),
                ok(
                    "provider.turn.list",
                    json!({"turns":[{"turn_id":"turn","pending_approvals":1}]}),
                ),
                denied("provider.turn.events"),
            ],
        ),
        (
            vec!["approvals", "answer", "turn:request", "allow"],
            vec![
                ok("task.inbox", json!({})),
                ok(
                    "provider.turn.list",
                    json!({"turns":[{"turn_id":"turn","pending_approvals":1}]}),
                ),
                ok(
                    "provider.turn.events",
                    json!({"pending_approvals":[{"request":{"request_id":"request"}}]}),
                ),
                denied("provider.turn.approval.respond"),
            ],
        ),
    ] {
        let mut command = vec!["--json", "unattended"];
        command.extend(args);
        let (exit, output) = scripted::run(&command, calls).await;
        assert_eq!(exit, 13, "{}", command[2]);
        let body: Value = serde_json::from_str(&output).unwrap();
        assert!(body["error"]["daemonCode"] == "BRAIN.UNAVAILABLE");
        assert!(body["error"]["category"] == "network");
        assert!(
            !output.contains("test.fixture.value"),
            "error contained private input"
        );
    }
}

#[tokio::test]
async fn unexpected_daemon_data_never_reports_a_successful_tutorial_or_registration() {
    let (exit, text) = scripted::run(
        &["--json", "unattended", "tutorial", "--complete"],
        vec![ok("governance.dial.get", json!({"value":500}))],
    )
    .await;
    assert_eq!(exit, 1);
    let error: Value = serde_json::from_str(&text).unwrap();
    assert!(error["error"]["message"] == "the daemon sent no automation level");

    let (exit,text)=scripted::run(&["--json","unattended","workflow-consent"],vec![
        ok("brain.workflow_consent",json!({})),
        ok("brain.status",json!({"seat_tier":"pro","signed_in":true,"tamma_ai_enabled":true,"tamma_ai_entitled":true})),
        ("brain.device.register",json!({}),Err(json!({"code":-32603,"message":"offline"}))),
    ]).await;
    assert_eq!(exit, 0);
    let receipt: Value = serde_json::from_str(&text).unwrap();
    assert!(receipt["accepted"] == true && receipt["auto_register_error"] == "BRAIN.UNAVAILABLE");
    assert!(receipt.get("device_registered").is_none());
}

#[tokio::test]
async fn approval_listing_supplies_usable_test_commands_and_skips_malformed_suggestions() {
    let (exit, text) = scripted::run(
        &["--json", "unattended", "approvals", "list"],
        vec![
            ok(
                "task.inbox",
                json!({"tasks":[{"task_id":"t","kind":"test_command","subject":{
                    "candidates":[42,["cargo","test","two words"]]
                }}]}),
            ),
            ok("provider.turn.list", json!({})),
        ],
    )
    .await;
    assert_eq!(exit, 0);
    let list: Value = serde_json::from_str(&text).unwrap();
    let options = list["approvals"][0]["suggested"].as_array().unwrap();
    assert_eq!(options.len(), 1);
    let suggested = list["approvals"][0]["suggestion"].as_str().unwrap();
    assert!(options[0] == suggested);
    assert_eq!(
        shell_words::split(suggested).unwrap(),
        ["cargo", "test", "two words"]
    );
}

fn page(events: &[Value]) -> Value {
    json!({"events":events,"next_after_seq":"1","has_more":false,"head":"1"})
}

fn event(kind: &str, payload: Value) -> Value {
    json!({"seq":"1","type":kind,"schema_version":1,"recorded_at":"2026-01-01T00:00:00Z",
        "event_id":"0190f5e2-0000-7000-8000-000000000001","correlation_id":"0190f5e2-0000-7000-8000-000000000002",
        "tags":[],"payload":payload})
}

fn table(name: &str, id: &str, state: Value) -> Value {
    json!({"name":name,"truncated":false,"rows":[{"id":id,"status":"pending","state":state,
        "created_seq":"1","last_seq":"1","updated_at":"2026-01-01T00:00:00Z"}]})
}

fn snapshot(tables: &[Value]) -> Value {
    json!({"sync":{"mode":"snapshot","reason":"gap_exceeds_window","high_water":"1","snapshot":{"head":"1","tables":tables}}})
}

#[tokio::test]
async fn inbox_retains_one_authoritative_live_task_and_accepts_legacy_response_shapes() {
    let (code,text) = scripted::run(&["--json","inbox","--state","all"], vec![
        ok("events.subscribe",snapshot(&[table("tasks_inbox","task-1",json!({"title":"old"}))])),
        ok("task.inbox",json!({"tasks":[{"task_id":"task-1","title":"authoritative","state":"resolved","response":"accept"}]})),
    ]).await;
    assert_eq!(code, 0);
    let data: Value = serde_json::from_str(&text).unwrap();
    let items = data["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert!(items[0]["title"] == "authoritative" && items[0]["state"] == "accepted");
}

#[tokio::test]
async fn provider_usage_reads_the_legacy_percentage_and_uses_the_window_id() {
    let (code, text) = scripted::run(
        &["accounts", "--usage"],
        vec![ok(
            "events.subscribe",
            snapshot(&[
                table("provider_instances", "p1", json!({})),
                table(
                    "usage_windows",
                    "week",
                    json!({"provider_instance_id":"p1","percent":27}),
                ),
            ]),
        )],
    )
    .await;
    assert_eq!(code, 0);
    assert!(text.contains("week 27%") && text.contains("p1") && text.contains('-'));
}

#[tokio::test]
async fn dial_reads_legacy_override_names_and_floors_and_can_recover_from_old_daemons() {
    for floors in [json!({}), json!({"always_escalate":["merge"]})] {
        let (code,text)=scripted::run(&["--json","dial","--document-type","plan"],vec![
            ok("governance.dial.get",json!({"value":60,"policy":{"document_overrides":[{"document_type":"plan","autonomy":42}]}})),
            ok("governance.dial.get",json!({"policy":floors})),
        ]).await;
        assert_eq!(code, 0);
        let data: Value = serde_json::from_str(&text).unwrap();
        assert!(data["autonomy"]["value"] == 42);
        assert_eq!(
            data["floors"].as_array().unwrap().len(),
            usize::from(floors.get("always_escalate").is_some())
        );
    }
    let update = event("POLICY.AUTONOMY.CHANGED", json!({"value":68}));
    let (exit, text) = scripted::run(
        &["--json", "dial"],
        vec![
            denied("governance.dial.get"),
            ok("events.replay", page(&[update])),
            denied("governance.dial.get"),
        ],
    )
    .await;
    assert_eq!(exit, 0);
    assert!(serde_json::from_str::<Value>(&text).unwrap()["autonomy"]["value"] == 68);
}

#[tokio::test]
async fn setting_a_legacy_document_override_preserves_other_overrides_and_falls_back_to_events() {
    let other = json!({"documentType":"design","autonomy":50});
    let before = json!({"document_type":"custom","autonomy":40});
    let after = json!({"document_type":"custom","autonomy":59});
    let calls = vec![
        ok(
            "governance.dial.get",
            json!({"policy":{"document_overrides":[other,before]}}),
        ),
        (
            "governance.dial.set",
            json!({"document_overrides":[other,after]}),
            Err(json!({"code":-32602,"message":"unknown legacy type"})),
        ),
        ok("command.submit", json!({"accepted":"fixture receipt"})),
    ];
    let receipt = scripted::with_server(false, calls, |root| async move {
        let mut session = tamma_cli::session::try_attach(&root).await.unwrap();
        tamma_cli::model::set_dial(&mut session.client, 59, Some("custom"))
            .await
            .unwrap()
    })
    .await;
    assert!(receipt["accepted"] == "fixture receipt");
}

#[tokio::test]
async fn malformed_replay_and_sync_fail_without_emitting_a_partial_view() {
    for (args, method, reason) in [
        (
            vec!["--json", "inbox"],
            "events.subscribe",
            "unexpected sync response",
        ),
        (
            vec!["--json", "replay", "wf"],
            "events.replay",
            "unexpected replay page",
        ),
    ] {
        let (exit, text) = scripted::run(&args, vec![ok(method, Value::Null)]).await;
        assert_eq!(exit, 1);
        let data: Value = serde_json::from_str(&text).unwrap();
        assert!(data["error"]["message"].as_str().unwrap().contains(reason));
        assert!(data["items"].is_null() && data["events"].is_null());
    }
}

#[tokio::test]
async fn decision_export_rejects_malformed_indices_batches_and_missing_measurements() {
    let index = tempfile::NamedTempFile::new().unwrap();
    let args = [
        "--json",
        "export-decisions",
        "--index",
        index.path().to_str().unwrap(),
        "--consent",
    ];
    let home = common::Home::new();
    std::fs::write(index.path(), b"not an index").unwrap();
    let out = common::tamma(home.path(), &args);
    assert_eq!(common::code(&out), 2);
    let parse_error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(parse_error["error"]["message"] == "Invalid local operation index");

    let valid = json!({"mode":"observe","point_id":"P4","chosen_action":"baseline","input_tokens":5,"latency_ms":7,"answers":{}});
    for (key, value, candidate, message) in [
        ("answers", Value::Null, false, "Malformed decision answers"),
        (
            "answers",
            json!({"q":{"type":"score","probabilities":{"bad":1.0}}}),
            false,
            "Malformed decision answers",
        ),
        (
            "answers",
            json!({}),
            true,
            "Candidate does not match the recorded evidence",
        ),
        ("latency_ms", Value::Null, false, "Invalid latency"),
        ("input_tokens", Value::Null, false, "Invalid token count"),
    ] {
        let mut payload = valid.clone();
        payload[key] = value;
        let batch = event("DECISION.EVALUATE.COMPLETED", payload);
        let mut entry = json!({"operation_id":batch["correlation_id"],"point":"P4","run":1,"project":1,"generation":1,"phase":1,"heldout":true});
        if candidate {
            entry["candidate"] =
                json!({"event_id":batch["event_id"],"action":"run","probability":1.0});
        }
        std::fs::write(index.path(), serde_json::to_vec(&json!([entry])).unwrap()).unwrap();
        let (exit, text) = scripted::run(
            &args,
            vec![
                ok("daemon.status", json!({"head":"1"})),
                ok("events.replay", page(&[batch])),
            ],
        )
        .await;
        assert_eq!(exit, 2);
        let data: Value = serde_json::from_str(&text).unwrap();
        assert!(data["error"]["message"] == message, "{message}");
        assert!(data["dataset"].is_null());
    }
    let (exit, text) =
        scripted::run(&args, vec![ok("daemon.status", json!({"head":"invalid"}))]).await;
    assert_eq!(exit, 1);
    assert!(
        serde_json::from_str::<Value>(&text).unwrap()["error"]["message"] == "Invalid replay head"
    );
}

#[tokio::test]
async fn workflow_commands_keep_the_existing_lint_configuration_and_identify_failed_cancellations()
{
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().to_str().unwrap();
    let (exit, text) = scripted::run(
        &[
            "--json",
            "run",
            "--definition",
            "adl.issue-to-pr",
            "--repo",
            path,
        ],
        vec![
            ok(
                "config.resolve",
                json!({"value":{"lint_command":["cargo","fmt"]}}),
            ),
            (
                "workflow.start",
                json!({"lint_command":null,"repo_path":path}),
                Ok(json!({"workflow_id":"wf","status":"running"})),
            ),
        ],
    )
    .await;
    assert_eq!(exit, 0);
    assert!(serde_json::from_str::<Value>(&text).unwrap()["workflowId"] == "wf");
    let (exit, text) = scripted::run(
        &["--json", "stop", "wf", "--yes"],
        vec![denied("workflow.cancel")],
    )
    .await;
    assert_ne!(exit, 0);
    let error = &serde_json::from_str::<Value>(&text).unwrap()["error"];
    assert!(
        error["workflowId"] == "wf"
            && error["message"]
                .as_str()
                .unwrap()
                .contains("fixture refusal")
    );
}

#[tokio::test]
async fn followed_log_emits_the_new_subscription_events_once_before_disconnect() {
    let newest = event("WORKFLOW.STEP.COMPLETED", json!({"message":"fixture step"}));
    let mut old = newest.clone();
    old["seq"] = json!("0");
    let (exit, text) = scripted::run(
        &["--json", "logs", "--follow"],
        vec![
            ok("events.replay", page(&[])),
            ok(
                "events.subscribe",
                json!({"sync":{"mode":"delta","events":[old,newest],"high_water":"1"}}),
            ),
        ],
    )
    .await;
    assert_ne!(exit, 0);
    let lines = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["event"] == "daemon.event")
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0]["data"]["seq"] == "1" && lines[0]["data"]["type"] == "WORKFLOW.STEP.COMPLETED"
    );
}

#[tokio::test]
async fn tui_replays_snapshot_history_and_surfaces_invalid_subscription_data() {
    use tamma_cli::tui::net::{self, NetConfig, NetEvent};
    use tokio::sync::mpsc;
    for valid in [false, true] {
        let mut calls = vec![ok(
            "events.subscribe",
            if valid { snapshot(&[]) } else { Value::Null },
        )];
        if valid {
            calls.push(ok(
                "events.replay",
                page(&[event(
                    "WORKFLOW.STEP.COMPLETED",
                    json!({"message":"backfilled"}),
                )]),
            ));
            calls.push(denied("daemon.status"));
        }
        scripted::with_server(false, calls, |root| async move {
            let (_commands, receiver) = mpsc::channel(1);
            let (sender, mut updates) = mpsc::channel(8);
            let task = tokio::spawn(net::run(root, None, NetConfig::default(), receiver, sender));
            assert!(matches!(updates.recv().await, Some(NetEvent::Connected{..})));
            if valid {
                assert!(matches!(updates.recv().await, Some(NetEvent::Sync(_))));
                let Some(NetEvent::Tail(events)) = updates.recv().await else { panic!("missing replay history") };
                assert!(events.len()==1 && events[0].payload["message"]=="backfilled");
            } else {
                assert!(matches!(updates.recv().await, Some(NetEvent::Reconnecting{reason,..}) if reason.contains("unexpected sync response")));
            }
            task.abort();
            let _ = task.await;
        }).await;
    }
}
