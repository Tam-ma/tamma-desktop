//! Exercise the native operation boundary and socket client against a temporary daemon.
use super::*;
use crate::daemon_client::{discover_endpoint, DaemonClient};
use std::time::Duration;
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};

async fn invoke(client: &DaemonClient, op: Value) -> Value {
    let op = serde_json::from_value(op).unwrap();
    let (method, params) = prepare(&op, native_consent::read_current).unwrap();
    client.call(method, params).await.unwrap()
}

/// Runs `chat` to its end, trying `step` every 20 ms until it reports done. Returns the reply and
/// whether `step` got done before the chat ended. No wall-clock budget of its own: the turn's own
/// waits (the approval timeout, the scripted driver's steer wait) end every turn, so the chat
/// always returns, and a busy runner only makes it slower.
async fn while_chat_runs<F, Fut>(
    chat: impl std::future::Future<Output = Value>,
    mut step: F,
) -> (Value, bool)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    tokio::pin!(chat);
    let mut done = false;
    loop {
        tokio::select! {
            reply = &mut chat => return (reply, done),
            () = tokio::time::sleep(Duration::from_millis(20)), if !done => done = step().await,
        }
    }
}

/// How long the plan test waits for the run to reach a point. The daemon calls themselves only
/// record a change (`wait: false`): driving the run inside one would race the client's 10 s
/// call limit on a busy runner, where several daemons start at once.
const RUN_WAIT: Duration = Duration::from_secs(60);

/// A daemon call that, if it fails, says how long it took and what the daemon had recorded by
/// then, so a stall on a slow runner shows where the run was.
async fn call_or_explain(client: &DaemonClient, method: &str, params: Value) -> Value {
    let started = std::time::Instant::now();
    match client.call(method, params).await {
        Ok(v) => v,
        Err(e) => {
            let took = started.elapsed();
            panic!(
                "{method} failed after {took:?}: {e:?}\n{}",
                daemon_record(client).await
            );
        }
    }
}

/// [`invoke`] through [`call_or_explain`].
async fn invoke_or_explain(client: &DaemonClient, op: Value) -> Value {
    let op = serde_json::from_value(op).unwrap();
    let (method, params) = prepare(&op, native_consent::read_current).unwrap();
    call_or_explain(client, method, params).await
}

/// The runs and the events the daemon has recorded, for a failure message.
async fn daemon_record(client: &DaemonClient) -> String {
    let runs = match client.call("workflow.list", json!({})).await {
        Ok(list) => list["workflows"].to_string(),
        Err(e) => format!("{e:?}"),
    };
    let events = match client.replay(0, 512).await {
        Ok(page) => page
            .events
            .iter()
            .map(|e| format!("{} {} {}", e["seq"], e["recorded_at"], e["type"]))
            .collect::<Vec<_>>()
            .join("\n"),
        Err(e) => format!("{e:?}"),
    };
    format!("runs: {runs}\nevents:\n{events}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn desktop_user_session_can_change_dial_and_unauthenticated_client_cannot() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(home.path()).unwrap();
    seed_finished_tutorial(home.path());
    let mut config = tammad::DaemonConfig::new(root);
    config.inject_tamma_mcp = false;
    let daemon = tammad::start(config).await.unwrap();
    let endpoint = discover_endpoint(home.path()).unwrap();

    // Unauthenticated client cannot change the dial.
    let (unauth, _notes) = DaemonClient::connect(&endpoint, "0.1.0", Duration::from_secs(5))
        .await
        .unwrap();
    let op: DaemonOp =
        serde_json::from_value(json!({"op": "governance_dial_set", "value": 100})).unwrap();
    let err = execute_with_client(&unauth, &op)
        .await
        .expect_err("unauthenticated desktop client must be refused");
    assert_eq!(err.code, "GOVERNANCE.USER_SESSION_REQUIRED");
    assert_eq!(
        invoke(&unauth, json!({"op": "governance_dial_get"})).await["value"],
        75
    );

    // Desktop session holding the per-launch capability secret CAN change the dial.
    let (desktop, _notes2) = DaemonClient::connect_with_user_session(
        &endpoint,
        "0.1.0",
        Duration::from_secs(5),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();
    let set = invoke(&desktop, json!({"op": "governance_dial_set", "value": 90})).await;
    assert_eq!(set["value"], 90);
    let record = daemon_record(&desktop).await;
    let page = desktop.replay(0, 512).await.unwrap();
    let event = page
        .events
        .last()
        .expect("setting the dial recorded an event");
    assert!(record.contains(&format!(
        "{} {} {}",
        event["seq"], event["recorded_at"], event["type"]
    )));
    assert!(record.starts_with("runs: "));
    assert_eq!(
        invoke(&desktop, json!({"op": "governance_dial_get"})).await["value"],
        90
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn composer_reaches_model_and_running_driver_receives_answers_and_input() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(home.path()).unwrap();
    seed_finished_tutorial(home.path());
    let mut config = tammad::DaemonConfig::new(root);
    let factory = ScriptedFactory::new();
    config.providers.factory = factory.clone();
    config.inject_tamma_mcp = false;
    let daemon = tammad::start(config).await.unwrap();
    let endpoint = discover_endpoint(home.path()).unwrap();
    let (client, _notifications) = DaemonClient::connect_with_user_session(
        &endpoint,
        "0.1.0",
        Duration::from_secs(5),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();
    let unavailable = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"First message"}),
    )
    .await;
    assert!(unavailable["reply"]
        .as_str()
        .unwrap()
        .contains("No AI provider is ready"));
    invoke(&client, json!({"op":"provider_account_register","instance_id":"work","driver":"claude","models":["claude-opus-5-5"]})).await;
    // An account exists but nobody chose it for Chat: Tamma asks instead of choosing.
    let op: DaemonOp =
        serde_json::from_value(json!({"op":"orc_chat","project_id":"work","text":"Plan it"}))
            .unwrap();
    let asked = execute_with_client(&client, &op)
        .await
        .expect_err("no Chat ranking yet");
    assert_eq!(asked.code, "ROLES.NEEDS_RANKING", "{asked:?}");
    let every_role: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": [{"instance_id": "work", "model": ""}]}))
        .collect();
    invoke(&client, json!({"op":"roles_set","roles":every_role})).await;
    let driver = factory.account("work");
    // The chat of a project outside Git runs in a folder of its own and decides its asks
    // against it, so a command in that folder runs at the dial; a change of user always
    // reaches the person.
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Model reply".into(),
        approval_tool: Some("Bash".into()),
        approval_input: Some(json!({"command": "sudo true"})),
        wait_for_steer: true,
        text_after: " done".into(),
        ..Default::default()
    });
    let chat = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"Plan it"}),
    );
    let polling = &client;
    let (reply, answered) = while_chat_runs(chat, move || async move {
        let client = polling;
        let list = invoke(client, json!({"op":"provider_turn_list"})).await;
        let Some(turn) = list["turns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["pending_approvals"] == 1)
            .cloned()
        else {
            return false;
        };
        assert_eq!(turn["workflow_id"], "orc-work");
        let id = &turn["turn_id"];
        let page = invoke(client, json!({"op":"provider_turn_events","turn_id":id})).await;
        let request = &page["pending_approvals"][0]["request"]["request_id"];
        invoke(client, json!({"op":"provider_approval_respond","turn_id":id,"request_id":request,"decision":"allow_once"})).await;
        invoke(
            client,
            json!({"op":"provider_turn_steer","turn_id":id,"input":"Use cents"}),
        )
        .await;
        true
    })
    .await;
    assert!(
        answered,
        "the chat ended before its approval was answered: {reply}"
    );
    assert!(reply["reply"].as_str().unwrap().contains("Model reply"));
    assert!(driver.decisions()[0].is_allow());
    assert_eq!(driver.steers(), ["Use cents"]);
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Looking at the request".into(),
        approval_tool: None,
        wait_for_steer: true,
        text_after: "unreachable".into(),
        ..Default::default()
    });
    let chat = invoke(
        &client,
        json!({"op":"orc_chat","project_id":"work","text":"Check progress"}),
    );
    let polling = &client;
    let (stopped, cancelled) = while_chat_runs(chat, move || async move {
        let client = polling;
        let list = invoke(client, json!({"op":"provider_turn_list"})).await;
        let Some(turn) = list["turns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["workflow_id"] == "orc-work" && t["status"] == "running")
            .cloned()
        else {
            return false;
        };
        let id = &turn["turn_id"];
        let page = invoke(client, json!({"op":"provider_turn_events","turn_id":id})).await;
        if !page["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["event"]["text"] == "Looking at the request")
        {
            return false;
        }
        assert_eq!(
            invoke(client, json!({"op":"provider_turn_cancel","turn_id":id})).await["cancelled"],
            true
        );
        true
    })
    .await;
    assert!(
        cancelled,
        "the chat ended before its turn was stopped: {stopped}"
    );
    assert!(stopped["tool_results"].as_array().unwrap().is_empty());
    assert!(!stopped["reply"].as_str().unwrap().contains("unreachable"));
    let parent = client
        .call("thread.create", json!({"title":"Team","project_id":"work"}))
        .await
        .unwrap();
    // The child is a `scratch` thread working in a folder of its own, where a read (the
    // scripted `echo`) runs without asking. A change of user asks the person at every dial.
    driver.next_interactive_turn(InteractiveTurn {
        text_before: "Working".into(),
        approval_tool: Some("Bash".into()),
        approval_input: Some(json!({"command": "sudo true"})),
        wait_for_steer: true,
        text_after: "done".into(),
        ..Default::default()
    });
    let child = client
        .call(
            "thread.delegate",
            json!({"parent_thread_id":parent["thread_id"],"role":"planner","task":"Plan"}),
        )
        .await
        .unwrap();
    let child_id = &child["thread"]["thread_id"];
    let child_turn = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = invoke(&client, json!({"op":"provider_turn_list"})).await;
            if let Some(t) = list["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| &t["sub_thread_id"] == child_id && t["pending_approvals"] == 1)
            {
                break t["turn_id"].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let sent = invoke(
        &client,
        json!({"op":"thread_send","thread_id":child_id,"text":"Include tax"}),
    )
    .await;
    assert_eq!(sent["delivery"], "mid_turn");
    let mirror = invoke(&client, json!({"op":"orc_steer_mirror","project_id":"work","sub_thread_id":child_id,"source_message_id":sent["message_id"],"text":"Include tax"})).await;
    assert_eq!(mirror["mirrored"], true);
    let page = invoke(
        &client,
        json!({"op":"provider_turn_events","turn_id":child_turn}),
    )
    .await;
    invoke(&client, json!({"op":"provider_approval_respond","turn_id":child_turn,"request_id":page["pending_approvals"][0]["request"]["request_id"],"decision":"allow_once"})).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !driver.steers().iter().any(|s| s.contains("Include tax")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let events = client.replay(0, 512).await.unwrap().events;
    for (kind, text) in [
        ("ORC.MESSAGE.SUBMITTED", "Plan it"),
        ("ORC.MESSAGE.APPENDED", "Model reply"),
        ("SUBTHREAD.STEER.SUBMITTED", "Include tax"),
    ] {
        assert!(
            events.iter().any(|e| e["type"] == kind
                && e["payload"]["text"]
                    .as_str()
                    .is_some_and(|s| s.contains(text))),
            "missing {kind}"
        );
    }
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_approval_via_host_task_ops_resumes_workflow_and_carries_plan_text() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(home.path()).unwrap();
    seed_finished_tutorial(home.path());
    let mut config = tammad::DaemonConfig::new(root);
    config.workflows.ports.agent = tamma_workflows::ports::ScriptedAgent::new();
    config.workflow_ports_injected = true;
    config.inject_tamma_mcp = false;
    let daemon = tammad::start(config).await.unwrap();
    let endpoint = discover_endpoint(home.path()).unwrap();
    let (client, _notifications) = DaemonClient::connect_with_user_session(
        &endpoint,
        "0.1.0",
        Duration::from_secs(5),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();

    // Start `adl.plan` at dial 40 (< v2 doc.accept.plan 45) so it pauses at "Accept Plan r1".
    client
        .call("governance.dial.set", json!({"value": 40}))
        .await
        .unwrap();
    let started = call_or_explain(
        &client,
        "workflow.start",
        json!({"definition_id": "adl.plan", "issue_id": "SHOP-1", "project_id": "shop-utils",
               "wait": false}),
    )
    .await;
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

    // Poll `task_inbox` through the desktop host op boundary until the plan acceptance gate appears.
    let task = tokio::time::timeout(RUN_WAIT, async {
        loop {
            let inbox = invoke(
                &client,
                json!({"op": "task_inbox", "state": "pending", "workflow_id": wf_id}),
            )
            .await;
            if let Some(t) = inbox["tasks"]
                .as_array()
                .and_then(|arr| arr.iter().find(|t| t["kind"] == "acceptance"))
            {
                break t.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let Ok(task) = task else {
        panic!(
            "no plan acceptance task within {RUN_WAIT:?}\n{}",
            daemon_record(&client).await
        );
    };
    let task_id = task["task_id"].as_str().unwrap();
    let doc_id = task["subject"]["id"].as_str().unwrap();

    // `LAWH.DECISION.PUBLISHED` carries `source: "task"` and the plan document body for the UI.
    // It is recorded after the task itself, so it may follow the inbox by a moment.
    let published = tokio::time::timeout(RUN_WAIT, async {
        loop {
            let events = client.replay(0, 512).await.unwrap().events;
            if let Some(e) = events.into_iter().find(|e| {
                e["type"] == "LAWH.DECISION.PUBLISHED" && e["payload"]["decisionId"] == task_id
            }) {
                break e;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let Ok(published) = published else {
        panic!(
            "no LAWH.DECISION.PUBLISHED for the plan task within {RUN_WAIT:?}\n{}",
            daemon_record(&client).await
        );
    };
    assert_eq!(published["payload"]["source"], "task");
    assert_eq!(published["payload"]["taskKind"], "acceptance");
    assert_eq!(published["payload"]["document"]["type"], "plan");
    assert!(published["payload"]["document"]["body"]["tasks"]
        .as_array()
        .is_some_and(|t| !t.is_empty()));

    // `document_get` host op also retrieves the plan body on demand.
    let doc = invoke(
        &client,
        json!({"op": "document_get", "document_id": doc_id}),
    )
    .await;
    assert_eq!(doc["envelope"]["documentType"], "plan");
    assert!(doc["envelope"]["body"]["summary"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    // Approving through the desktop host op `task_respond` locks the task and resumes the run.
    let responded = invoke_or_explain(
        &client,
        json!({
            "op": "task_respond",
            "task_id": task_id,
            "expected_revision": task["revision"],
            "response": "accept",
            "wait": false
        }),
    )
    .await;
    assert_eq!(responded["resumed"], true);
    // The run ends: completed when Tamma's own completion check finds everything done,
    // otherwise held as not done for the person (never reported as completed).
    let ended = tokio::time::timeout(RUN_WAIT, async {
        loop {
            let run =
                call_or_explain(&client, "workflow.status", json!({"workflow_id": wf_id})).await;
            if !matches!(run["status"].as_str(), Some("running" | "waiting")) {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let Ok(run) = &ended else {
        panic!(
            "the run had not ended {RUN_WAIT:?} after the plan was accepted\n{}",
            daemon_record(&client).await
        );
    };
    let verdict = &run["completion_check"]["verdict"];
    if verdict.is_null() || verdict == "all_done" {
        assert_eq!(run["status"], "completed", "{run}");
    } else {
        assert_eq!(run["status"], "escalated", "{run}");
        assert_eq!(run["escalation"]["code"], "not_done", "{run}");
    }

    let after_events = client.replay(0, 512).await.unwrap().events;
    assert!(
        after_events.iter().any(|e| {
            e["type"] == "LAWH.DECISION.LOCKED"
                && e["payload"]["decisionId"] == task_id
                && e["payload"]["optionId"] == "accept"
        }),
        "missing LAWH.DECISION.LOCKED after task_respond"
    );

    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_model_usage_event_and_budget_totals_reported_on_real_daemon() {
    #[cfg(unix)]
    let home = tempfile::tempdir_in("/tmp").unwrap();
    #[cfg(windows)]
    let home = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(home.path()).unwrap();
    seed_finished_tutorial(home.path());
    let mut config = tammad::DaemonConfig::new(root);
    let factory = ScriptedFactory::new();
    config.providers.factory = factory.clone();
    config.inject_tamma_mcp = false;
    let daemon = tammad::start(config).await.unwrap();
    let endpoint = discover_endpoint(home.path()).unwrap();
    let (client, _notifications) = DaemonClient::connect_with_user_session(
        &endpoint,
        "0.1.0",
        Duration::from_secs(5),
        Some(daemon.user_session_secret()),
    )
    .await
    .unwrap();

    // Register a subscription account with an empty model list (default model = "").
    invoke(
        &client,
        json!({
            "op": "provider_account_register",
            "instance_id": "claude-sub",
            "driver": "claude",
            "billing": "subscription",
            "models": []
        }),
    )
    .await;
    invoke(
        &client,
        json!({"op":"roles_set","roles":[{"role":"orchestrator","entries":[{"instance_id":"claude-sub","model":""}]}]}),
    )
    .await;
    let driver = factory.account("claude-sub");
    driver.next_turn(tamma_providers::driver::TurnOutcome {
        output: "Done checking.".into(),
        native_thread_id: Some("sess-1".into()),
        usage: tamma_providers::driver::TokenUsage {
            input_tokens: 28,
            output_tokens: 4520,
            cached_input_tokens: 334_000,
            reasoning_tokens: 0,
            cache_write_input_tokens: 61_000,
        },
        reported_cost_micros: Some(250_000),
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: Some("u-empty-model-1".into()),
        model: None,
        launched_model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: None,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    });

    let reply = invoke(
        &client,
        json!({"op": "orc_chat", "project_id": "work", "text": "Hello"}),
    )
    .await;
    assert!(reply["reply"].as_str().unwrap().contains("Done checking."));

    let events = client.replay(0, 512).await.unwrap().events;
    let finish = events
        .iter()
        .find(|e| e["type"] == "PROVIDER_RUN.FINISH.SUCCEEDED")
        .expect("PROVIDER_RUN.FINISH.SUCCEEDED emitted");
    assert_eq!(finish["payload"]["accountId"], "claude-sub");
    assert_eq!(finish["payload"]["model"], "");
    assert_eq!(finish["payload"]["usage"]["input_tokens"], 28);
    assert_eq!(finish["payload"]["usage"]["output_tokens"], 4520);
    assert_eq!(finish["payload"]["usage"]["cached_input_tokens"], 334_000);
    assert_eq!(
        finish["payload"]["usage"]["cache_write_input_tokens"],
        61_000
    );

    let budget = invoke(&client, json!({"op": "budget_status"})).await;
    assert_eq!(
        budget["totals"]["imputed_subscription_value_usd"]["micros"],
        250_000
    );
    assert_eq!(
        budget["totals"]["imputed_subscription_value_usd"]["usd"],
        "0.250000"
    );

    daemon.shutdown().await;
}

/// Records the automation tutorial as finished, so automation follows the level these tests
/// set (nothing runs by itself until it is), and writes each role's system prompt, which a
/// step will not run without. The workflow database's migrations create every other table on
/// first start.
fn seed_finished_tutorial(home: &std::path::Path) {
    tamma_workflows::tutorial::testing::seed_finished(&home.join("workflows")).unwrap();
    tamma_workflows::role_prompts::testing::seed_system_prompts(home).unwrap();
}
