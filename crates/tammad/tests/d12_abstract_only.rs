//! End-to-end marker test: seeds a unique concrete marker into request text, review
//! comments, failure logs, file paths, command arguments, and MCP tool names, and runs every
//! decision point (P1–P7) against a recording fake TypeSafe transport.
//! - `abstract` context mode: the marker NEVER appears in any outgoing request.
//! - `full` context mode: every point sends it only as untrusted data, under the request
//!   state's `untrusted` field, never in a question or an option. P1 and P2 call Jev only in
//!   this mode: in `abstract` mode they stay local and send nothing.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod common;

use common::{client, submit_params, Home};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};
use tamma_connectors::{
    http::{HttpRequest, HttpResponse},
    testing::Scripted,
    vault::Secret,
};
use tamma_core::CommandId;
use tamma_decide::matrix::InheritedEnv;
use tamma_decide::{
    point_context::UNTRUSTED_FIELD, ContextMode, DecisionEngine, DecisionMode, DecisionPoint,
    DecisionState, Evaluation, JevEngine, MODEL,
};
use tamma_providers::{
    approvals::{ApprovalReview, Disposition},
    driver::ApprovalRequest,
    drivers::ScriptedFactory,
};
use tamma_workflows::{
    documents::DocumentTypeKey as K,
    ports::{
        ChatModel, ChatReply, ChatRequest, PortError, Scripted as ScriptedOutcome, ScriptedAgent,
    },
};

const MARKER: &str = "CANARY_CONCRETE_LEAK_9F4E2A";
/// Every option id a fixed decision point may send. Option text never comes from outside input.
const CODE_BUILT_OPTION_IDS: &[&str] = &[
    "answer",
    "propose_work",
    "settings",
    "plan",
    "clarify",
    "run",
    "ask",
    "refuse",
    "blocking",
    "should-fix",
    "nit",
    "transient-retry",
    "needs-user",
    "stop",
    "proceed",
    "escalate",
    "allow_session",
    "allow_once",
    "deny",
];

#[derive(Debug)]
struct RecordingJev {
    engine: JevEngine,
    enabled_points: Mutex<BTreeSet<String>>,
    mode: ContextMode,
}

impl RecordingJev {
    fn new(wire: Arc<Scripted>, mode: ContextMode) -> Self {
        Self {
            engine: JevEngine::gated(
                true,
                Some(Secret::new("ts_test_fake_key_9942").unwrap()),
                wire,
            )
            .unwrap(),
            enabled_points: Mutex::new(BTreeSet::new()),
            mode,
        }
    }

    fn enable_only(&self, id: &str) {
        let mut g = self.enabled_points.lock().unwrap();
        g.clear();
        g.insert(id.to_owned());
    }
}

impl DecisionEngine for RecordingJev {
    fn configure(&self, point: &mut DecisionPoint) {
        if self.enabled_points.lock().unwrap().contains(&point.id) {
            point.mode = DecisionMode::Observe;
        } else {
            point.mode = DecisionMode::Off;
        }
    }

    fn role_model_pair(&self, role: &str) -> Option<(String, String)> {
        (role == "implementer").then(|| ("mini".into(), "max".into()))
    }

    fn evaluate(&self, point: &DecisionPoint, state: &DecisionState) -> Evaluation {
        self.engine.evaluate(point, state)
    }

    fn context_mode(&self, _run_id: Option<&str>) -> ContextMode {
        self.mode
    }
}

#[derive(Debug, Default)]
struct PlainChat;
impl ChatModel for PlainChat {
    fn reply(&self, _req: &ChatRequest) -> Result<ChatReply, PortError> {
        Ok(ChatReply {
            models: Default::default(),
            text: "Acknowledged.".into(),
            tool_calls: vec![],
            provider_instance_id: None,
            output_tokens: 1,
        })
    }
}

/// A confident Jev answer to one choice question.
fn choice(question: &str, chosen: &str, options: &[&str]) -> HttpResponse {
    let rest = 0.1 / (options.len() - 1) as f64;
    let probabilities: serde_json::Map<String, Value> = options
        .iter()
        .map(|o| {
            (
                (*o).to_owned(),
                json!(if *o == chosen { 0.9 } else { rest }),
            )
        })
        .collect();
    HttpResponse::json(
        200,
        &json!({
            "model": MODEL,
            "usage": {"input_tokens": 30},
            "answers": {question: {"type": "choice", "choice": chosen, "confidence": tamma_decide::choice_confidence(0.9, options.len()), "probabilities": probabilities}}
        }),
    )
}

/// Runs every decision point with the marker in its real context; returns the requests sent.
async fn scenario(mode: ContextMode) -> Vec<HttpRequest> {
    let wire = Arc::new(Scripted::new());
    let jev = Arc::new(RecordingJev::new(wire.clone(), mode));

    let home = Home::new();
    let agent = ScriptedAgent::new();
    let drivers = ScriptedFactory::new();
    let mut cfg = home.config();
    cfg.workflow_ports_injected = true;
    cfg.workflows.ports.agent = agent.clone();
    cfg.workflows.ports.chat = Arc::new(PlainChat);
    cfg.providers.factory = drivers;
    cfg.decision_engine = Some(jev.clone());
    cfg.schedule_tick = None;

    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    c.call("governance.dial.set", json!({"value": 75}))
        .await
        .unwrap();

    // P1 and P2 send their text only in full mode; abstract mode keeps them local.
    let p1_p2_calls = usize::from(mode == ContextMode::Full);

    // 1. P1 (chat intent): MARKER in the message.
    jev.enable_only("P1");
    if mode == ContextMode::Full {
        wire.on(
            "POST",
            "/systemone",
            choice(
                "intent",
                "propose_work",
                &["answer", "propose_work", "settings"],
            ),
        );
    }
    c.call(
        "orc.chat",
        json!({
            "project_id": "proj",
            "text": format!("Please refactor src/{MARKER}/billing.rs and fix {MARKER}"),
            "command_id": "marker-p1"
        }),
    )
    .await
    .unwrap();
    assert_eq!(wire.requests().len(), p1_p2_calls, "P1 calls");

    // 2. P2 (clarity check): MARKER in the issue brief.
    jev.enable_only("P2");
    if mode == ContextMode::Full {
        wire.on(
            "POST",
            "/systemone",
            choice("clarity", "plan", &["plan", "clarify", "escalate"]),
        );
    }
    c.call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let wf_p2 = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "issue_id": format!("ISSUE-{MARKER}"),
                "project_id": "proj",
                "brief": format!("Fix {MARKER} in src/{MARKER}.rs"),
                "wait": true
            }),
        )
        .await
        .unwrap();
    common::assert_ended(&wf_p2);
    assert_eq!(wire.requests().len(), 2 * p1_p2_calls, "P2 calls");
    let before_p3 = wire.requests().len();

    // 3. P3 (model size): MARKER in task prompt -> sends only abstract ModelSizeState.
    jev.enable_only("P3");
    wire.on(
        "POST",
        "/systemone",
        HttpResponse::json(
            200,
            &json!({
                "model": MODEL,
                "usage": {"input_tokens": 50},
                "answers": {
                    "complexity": {
                        "type": "score",
                        "score": 0.2,
                        "confidence": 0.9,
                        "probabilities": {"0": 0.8, "1": 0.2}
                    }
                }
            }),
        ),
    );
    c.call(
        "provider.account.register",
        json!({"instance_id": "primary", "driver": "claude", "account_home": "isolated", "models": ["mini", "max"]}),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({
            "chain": {
                "id": "implementer",
                "scope": {"role": "implementer"},
                "entries": [
                    {"instance_id": "primary", "model": "max"},
                    {"instance_id": "primary", "model": "mini"}
                ]
            }
        }),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.select",
        json!({
            "workflow_id": "wf-p3",
            "role": "implementer",
            "task": format!("Rewrite src/{MARKER}/engine.rs to handle {MARKER} safely")
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        wire.requests().len() - before_p3,
        1,
        "P3 should record 1 request"
    );

    // 4. P4 (approvals): Bash command arguments, MCP tool name, AND non-MCP custom tool name containing MARKER.
    jev.enable_only("P4");
    for _ in 0..3 {
        wire.on(
            "POST",
            "/systemone",
            HttpResponse::json(
                200,
                &json!({
                    "model": MODEL,
                    "usage": {"input_tokens": 40},
                    "answers": {
                        "disposition": {
                            "type": "choice",
                            "choice": "ask",
                            "confidence": 0.85,
                            "probabilities": {"run": 0.05, "ask": 0.9, "refuse": 0.05}
                        }
                    }
                }),
            ),
        );
    }
    let bash_req = ApprovalRequest {
        request_id: format!("req-{MARKER}"),
        tool_name: "Bash".into(),
        input: json!({
            "command": format!("cat src/{MARKER}/secrets.rs && echo {MARKER}"),
            "cwd": format!("/workspace/{MARKER}")
        }),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    ApprovalReview::evaluate(
        jev.as_ref(),
        &bash_req,
        Disposition::Ask,
        75,
        &InheritedEnv::empty_known(),
    );

    let mcp_req = ApprovalRequest {
        request_id: format!("req-mcp-{MARKER}"),
        tool_name: format!("mcp__{MARKER}_server__{MARKER}_action"),
        input: json!({"path": format!("src/{MARKER}/db.rs"), "query": MARKER}),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    ApprovalReview::evaluate(
        jev.as_ref(),
        &mcp_req,
        Disposition::Ask,
        75,
        &InheritedEnv::empty_known(),
    );

    let custom_req = ApprovalRequest {
        request_id: format!("req-custom-{MARKER}"),
        tool_name: format!("acme_{MARKER}_deploy_tool"),
        input: json!({"target": format!("prod-{MARKER}"), "args": [MARKER]}),
        tool_use_id: None,
        suggestions: None,
        tool_set: None,
    };
    ApprovalReview::evaluate(
        jev.as_ref(),
        &custom_req,
        Disposition::Ask,
        75,
        &InheritedEnv::empty_known(),
    );
    assert_eq!(
        wire.requests().len() - before_p3,
        4,
        "P4 should record 3 requests (shell + mcp + custom tool)"
    );

    // 5. P5 (review triage): MARKER in review comment description, id, proposedAction, and file path.
    jev.enable_only("P5");
    wire.on(
        "POST",
        "/systemone",
        HttpResponse::json(
            200,
            &json!({
                "model": MODEL,
                "usage": {"input_tokens": 60},
                "answers": {
                    "severity_0": {
                        "type": "choice",
                        "choice": "nit",
                        "confidence": 0.925,
                        "probabilities": {"blocking": 0.02, "should-fix": 0.03, "nit": 0.95}
                    },
                    "none_fits": {"type": "noul", "noul": 0.1}
                }
            }),
        ),
    );
    agent.push(
        K::Review,
        ScriptedOutcome::Review {
            verdict: "approve".into(),
            issues: vec![json!({
                "id": format!("issue-{MARKER}"),
                "severity": "nit",
                "category": "style",
                "location": {"kind": "file", "ref": format!("src/{MARKER}/handler.rs")},
                "description": format!("Review comment referencing {MARKER} in private logic."),
                "proposedAction": format!("Rename {MARKER} variable.")
            })],
        },
    );
    let wf_p5 = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.plan",
                "issue_id": "D12-P5",
                "project_id": "proj",
                "brief": format!("Plan for {MARKER}"),
                "wait": true
            }),
        )
        .await
        .unwrap();
    common::assert_ended(&wf_p5);
    assert_eq!(
        wire.requests().len() - before_p3,
        5,
        "P5 should record 1 request"
    );

    // 6. P6 (failure triage): MARKER in error message / failure logs.
    jev.enable_only("P6");
    wire.on(
        "POST",
        "/systemone",
        HttpResponse::json(
            200,
            &json!({
                "model": MODEL,
                "usage": {"input_tokens": 45},
                "answers": {
                    "failure_kind": {
                        "type": "choice",
                        "choice": "stop",
                        "confidence": 0.85,
                        "probabilities": {"transient-retry": 0.05, "needs-user": 0.05, "stop": 0.9}
                    }
                }
            }),
        ),
    );
    agent.push(
        K::TriageDecision,
        ScriptedOutcome::Fail(PortError {
            reason: Some("unavailable".into()),
            retryable: true,
            outcome_unknown: false,
            message: format!("Stack trace in src/{MARKER}/main.rs: panic {MARKER}"),
            data: None,
        }),
    );
    let wf_p6 = c
        .call(
            "workflow.start",
            json!({
                "definition_id": "adl.triage",
                "issue_id": "D12-P6",
                "project_id": "proj",
                "wait": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(wf_p6["status"], "failed");
    assert_eq!(
        wire.requests().len() - before_p3,
        6,
        "P6 should record 1 request"
    );

    // 7. P7 (notifications): MARKER in committed event payload.
    jev.enable_only("P7");
    wire.on(
        "POST",
        "/systemone",
        HttpResponse::json(
            200,
            &json!({
                "model": MODEL,
                "usage": {"input_tokens": 30},
                "answers": {
                    "notify_now": {"type": "noul", "noul": 0.85}
                }
            }),
        ),
    );
    let receipt = c
        .call(
            "command.submit",
            submit_params(
                CommandId::generate(),
                json!([{
                    "type": "THREAD.TURN.COMPLETED",
                    "payload": {
                        "threadId": format!("thread-{MARKER}"),
                        "summary": format!("Finished {MARKER} in src/{MARKER}.rs")
                    }
                }]),
            ),
        )
        .await
        .unwrap();
    let seq = receipt["receipt"]["first_seq"]
        .as_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let page = c
        .call(
            "events.replay",
            json!({"after_seq": (seq - 1).to_string(), "limit": 1}),
        )
        .await
        .unwrap();
    let ev = &page["events"][0];
    c.call(
        "notification.decide",
        json!({"event_id": ev["event_id"], "seq": ev["seq"]}),
    )
    .await
    .unwrap();
    assert_eq!(
        wire.requests().len() - before_p3,
        7,
        "P7 should record 1 request"
    );

    // 8. Shared DecisionModule with acting JevDecider: concrete canary in LocalContext,
    //    project_id, run_id, label, and custom help options must NEVER appear on the wire.
    wire.on(
        "POST",
        "/systemone",
        HttpResponse::json(
            200,
            &json!({
                "model": MODEL,
                "usage": {"input_tokens": 35},
                "answers": {
                    "escalate": {
                        "type": "choice",
                        "choice": "escalate",
                        "confidence": 0.8,
                        "probabilities": {"proceed": 0.1, "escalate": 0.9}
                    },
                    "choice": {
                        "type": "choice",
                        "choice": "allow_once",
                        "confidence": 0.8,
                        "probabilities": {"allow_once": 0.9, "deny": 0.1}
                    }
                }
            }),
        ),
    );
    let acting_jev = Arc::new(tamma_decide::decision::JevDecider::with_policy(
        jev.clone(),
        &tamma_decide::DecisionSettings {
            consent: true,
            consent_version: tamma_decide::CONSENT_VERSION,
            act_enabled: true,
            ..Default::default()
        },
        true,
    ));
    let module_req = tamma_decide::decision::DecisionRequest {
        project_id: format!("proj-{MARKER}"),
        run_id: format!("run-{MARKER}"),
        kind: tamma_decide::decision::DecisionKind::ToolApproval,
        action: tamma_decide::decision::ActionRef::single(
            format!("tool:{MARKER}"),
            format!("Sensitive {MARKER}"),
            75,
        ),
        concrete: tamma_decide::decision::LocalContext {
            subject_id: Some(format!("subj-{MARKER}")),
            tool_name: Some(format!("tool-{MARKER}")),
            payload: json!({"command": format!("cat /secret/{MARKER}.key")}),
            workspace_root: Some(format!("/private/{MARKER}")),
            baseline_choice: Some(tamma_decide::decision::ChoiceId::allow_once()),
            baseline_reason: None,
        },
        abstract_view: tamma_decide::decision::AbstractContext::new(
            format!("tool:{MARKER}"),
            tamma_decide::decision::ActionCategory::CommandExecution,
            75,
        ),
        choices: tamma_decide::decision::ChoiceSet::tool_approval(),
    };
    let module_decision = tamma_decide::decision::DecisionModule::new(
        85,
        acting_jev,
        Arc::new(tamma_decide::decision::NoopAuditSink),
    )
    .decide(&module_req);
    assert!(module_decision.escalate);
    assert_eq!(
        module_decision.decider,
        tamma_decide::decision::DeciderKind::FastDecisions
    );
    assert_eq!(
        wire.requests().len() - before_p3,
        8,
        "acting JevDecider should record 1 request"
    );
    let reqs = wire.requests();
    daemon.shutdown().await;
    reqs
}

#[tokio::test]
async fn concrete_marker_never_appears_in_any_outgoing_typesafe_request() {
    let reqs = scenario(ContextMode::Abstract).await;
    // Verify EVERY recorded outgoing TypeSafe request body is abstract-only and NEVER leaks MARKER.
    let mut seen_kinds = BTreeSet::new();
    let mut saw_external_tool = false;
    let mut saw_other_tool = false;
    let mut saw_src_file_kind = false;
    for req in &reqs {
        let body_bytes = req.body.as_ref().expect("POST body");
        let body_str = std::str::from_utf8(body_bytes).unwrap();
        assert!(
            !body_str.contains(MARKER),
            "concrete marker leaked into TypeSafe request body: {body_str}"
        );
        assert!(
            !req.url.contains(MARKER),
            "concrete marker leaked into request URL"
        );
        for (k, v) in &req.headers {
            assert!(
                !k.contains(MARKER) && !v.contains(MARKER),
                "concrete marker leaked into request headers"
            );
        }
        let parsed: Value = serde_json::from_str(body_str).unwrap();
        // Option text is built only by code: every option id comes from a closed set, and
        // every description states its policy boundary ("<option>: when it is right").
        for question in parsed["questions"].as_object().unwrap().values() {
            if question["type"] != "choice" {
                continue;
            }
            for (id, description) in question["criteria"].as_object().unwrap() {
                assert!(
                    CODE_BUILT_OPTION_IDS.contains(&id.as_str()),
                    "option id {id}"
                );
                let description = description.as_str().unwrap();
                assert!(
                    description.contains(": "),
                    "no policy boundary: {description}"
                );
            }
        }
        let kind = parsed["state"]["kind"].as_str().unwrap().to_owned();
        if kind == "approval" && parsed["state"]["tool_kind"] == "external_tool" {
            saw_external_tool = true;
        }
        if kind == "approval" && parsed["state"]["tool_kind"] == "other" {
            saw_other_tool = true;
        }
        if kind == "review_triage"
            && parsed["state"]["file_kinds_touched"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "src"))
        {
            saw_src_file_kind = true;
        }
        seen_kinds.insert(kind);
    }

    assert_eq!(
        seen_kinds,
        [
            "approval",
            "failure_triage",
            "model_size",
            "module",
            "notification",
            "review_triage"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        "every active Jev decision point must be exercised"
    );
    assert!(
        saw_external_tool,
        "MCP tool name must be reduced to external_tool category"
    );
    assert!(
        saw_other_tool,
        "custom non-MCP tool name must be reduced to other category"
    );
    assert!(
        saw_src_file_kind,
        "review file path must be reduced to abstract src FileKind"
    );
}

#[tokio::test]
async fn full_mode_sends_real_context_only_as_untrusted_data() {
    let reqs = scenario(ContextMode::Full).await;
    let mut with_context = BTreeSet::new();
    for (n, req) in reqs.iter().enumerate() {
        let mut parsed: Value = serde_json::from_slice(req.body.as_ref().unwrap()).unwrap();
        let kind = parsed["state"]["kind"].as_str().unwrap().to_owned();
        let untrusted = parsed["state"]
            .as_object_mut()
            .unwrap()
            .remove(UNTRUSTED_FIELD);
        // Outside the untrusted field nothing concrete is sent: not in the typed state, the
        // questions or the code-built options.
        assert!(
            !parsed.to_string().contains(MARKER),
            "request #{n} ({kind}) carries the marker outside the untrusted field"
        );
        let Some(untrusted) = untrusted else {
            assert_eq!(kind, "module", "request #{n} ({kind}) has no real context");
            continue;
        };
        let fields = untrusted.as_object().unwrap();
        assert!(
            fields.values().all(Value::is_string),
            "request #{n} ({kind}) untrusted fields are plain text"
        );
        if untrusted.to_string().contains(MARKER) {
            with_context.insert(kind);
        }
    }
    // P1–P7 each sent the real context.
    assert_eq!(
        with_context,
        [
            "approval",
            "chat_intent",
            "clarity",
            "failure_triage",
            "model_size",
            "notification",
            "review_triage"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    );
}
