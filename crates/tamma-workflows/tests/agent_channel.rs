//! Agent channel (design: `docs/design/ORCHESTRATOR-PER-PROJECT.md`, step 4): sub-agents'
//! help requests and approvals go to *their project's* Tamma, which decides through the shared
//! decision module; above the dial the question goes to Needs you in that project only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{respond, Harness};
use serde_json::{json, Value};
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::ports::ChatReply;
use tamma_workflows::Workflows;

const SECRET: &str = "CANARY_AGENT_QUESTION_TEXT";

/// A waiting `adl.plan` run in `project` (dial 75: the plan waits for the user).
fn start(wf: &Workflows, project: &str, issue: &str) -> String {
    let started = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": project, "issue_id": issue}),
            "local:test",
        )
        .unwrap();
    assert_eq!(started["status"], "waiting", "{started}");
    started["workflow_id"].as_str().unwrap().to_owned()
}

fn help(wf: &Workflows, workflow_id: &str, request_id: &str, extra: Value) -> Value {
    let mut p = json!({
        "kind": "help",
        "request_id": request_id,
        "workflow_id": workflow_id,
        "role": "developer",
        "provider_instance_id": "acct-1",
        "model": "model-a",
        "question": format!("Which retry count should I use? {SECRET}"),
        "action_key": "agent-action:implement-task",
    });
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    wf.orc_agent_request(p, "agent:local").unwrap()
}

fn help_audits(h: &Harness) -> Vec<Value> {
    h.events_of(DECISION_MADE_EVENT)
        .into_iter()
        .filter(|a| a["decisionKind"] == "help_request")
        .collect()
}

fn channel_rows(h: &Harness, project: &str) -> Vec<(String, Value)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare("SELECT kind, body FROM orc_messages WHERE project_id = ?1 AND channel = 'agent' ORDER BY seq")
        .unwrap();
    stmt.query_map([project], |r| {
        let body: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn help_request_within_dial_is_answered_by_the_project_tamma_without_a_model_call() {
    let h = Harness::new();
    let wf = h.open();
    let run = start(&wf, "proj-a", "ISSUE-1");
    let calls_before = h.chat.calls().len();

    let out = help(
        &wf,
        &run,
        "help-1",
        json!({"options": [
            {"text": "Skip the flaky test"},
            {"text": "Use the default retry count"},
        ]}),
    );
    assert_eq!(out["state"], "answered", "{out}");
    let answer = &out["answer"];
    assert_eq!(
        answer["choice"], "option_2",
        "Tamma prefers the default: {out}"
    );
    assert_eq!(answer["label"], "use_default");
    assert_eq!(answer["writer"], "template");
    assert!(
        answer["by"].as_str().unwrap().starts_with("orc:proj-a:"),
        "{out}"
    );
    assert_eq!(
        h.chat.calls().len(),
        calls_before,
        "a pure choice needs no model call"
    );

    let audits = help_audits(&h);
    assert_eq!(audits.len(), 1, "{audits:?}");
    let a = &audits[0];
    assert_eq!(a["projectId"], "proj-a");
    assert_eq!(a["runId"], run);
    assert_eq!(a["outcome"], "proceed");
    assert_eq!(a["choice"], "option_2");
    assert_eq!(a["dial"], 75);
    assert!(
        !a.to_string().contains(SECRET),
        "audits never carry the question: {a}"
    );

    // The agent's request carries its role and provider/model for run history.
    let rows = channel_rows(&h, "proj-a");
    let request = rows.iter().find(|(k, _)| k == "help.request").unwrap();
    assert_eq!(request.1["role"], "developer");
    assert_eq!(request.1["provider_instance_id"], "acct-1");
    assert_eq!(request.1["model"], "model-a");

    // Retrying the same request replays the committed answer.
    let again = help(
        &wf,
        &run,
        "help-1",
        json!({"options": [{"text": "Skip the flaky test"}, {"text": "Use the default retry count"}]}),
    );
    assert_eq!(again["answer"]["audit_id"], answer["audit_id"]);
    assert_eq!(help_audits(&h).len(), 1, "a retry is not re-decided");
    let reply = wf
        .orc_agent_reply(json!({"request_id": "help-1", "workflow_id": run}))
        .unwrap();
    assert_eq!(reply["answer"]["choice"], "option_2");
}

#[test]
fn open_question_reply_is_written_by_the_project_chat_model_after_the_choice() {
    let h = Harness::new();
    let wf = h.open();
    let run = start(&wf, "proj-a", "ISSUE-2");
    h.chat.push(ChatReply {
        text: "Use three retries; that matches the existing client.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 9,
    });
    let out = help(&wf, &run, "help-open", json!({}));
    assert_eq!(out["state"], "answered", "{out}");
    assert_eq!(out["answer"]["writer"], "model");
    assert_eq!(
        out["answer"]["reply"],
        "Use three retries; that matches the existing client."
    );
    let call = h.chat.calls().last().cloned().unwrap();
    assert_eq!(
        call.project_id, "proj-a",
        "the project's own chat model writes it"
    );
    assert_eq!(
        call.allowed_tools,
        Some(Vec::new()),
        "the writer gets no tools"
    );
    assert!(
        call.prompt.contains("decision is already made"),
        "{}",
        call.prompt
    );
    // The choice was committed (audited) before the model wrote anything.
    let audits = help_audits(&h);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["outcome"], "proceed");
}

#[test]
fn help_request_above_dial_goes_to_needs_you_and_only_task_respond_answers_it() {
    let h = Harness::new();
    let wf = h.open();
    let run = start(&wf, "proj-a", "ISSUE-3");
    let calls_before = h.chat.calls().len();
    // Running an arbitrary command is level 85 > dial 75.
    let out = help(
        &wf,
        &run,
        "help-esc",
        json!({
            "action_key": "tool:shell_execute",
            "options": [{"text": "Proceed with the reset"}, {"text": "Skip it"}],
        }),
    );
    assert_eq!(out["state"], "needs_you", "{out}");
    assert_eq!(out["reason_code"], "exceeds_dial");
    assert_eq!(
        h.chat.calls().len(),
        calls_before,
        "escalation calls no model"
    );

    let inbox = wf.task_inbox(json!({"workflow_id": run})).unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "help")
        .cloned()
        .expect("a Needs you item");
    assert_eq!(task["project_id"], "proj-a");
    assert_eq!(task["title"], "The developer agent needs your help");
    assert!(
        task["summary"]
            .as_str()
            .unwrap()
            .contains("Which retry count"),
        "the agent's question is shown"
    );
    let published = h.events_of("LAWH.DECISION.PUBLISHED");
    let card = published
        .iter()
        .find(|p| p["decisionId"] == task["task_id"])
        .unwrap();
    let ids: Vec<&str> = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["option_1", "option_2", "request_revision", "reject"]);
    for text in [&card["title"], &card["summary"]] {
        let t = text.as_str().unwrap().to_lowercase();
        assert!(
            !t.contains("orchestrator") && !t.contains("orc"),
            "copy guard: {t}"
        );
    }

    let pending = wf
        .orc_agent_reply(json!({"request_id": "help-esc", "workflow_id": run}))
        .unwrap();
    assert_eq!(pending["state"], "needs_you");

    // An option the agent never offered is refused; a real one answers the agent.
    let bad = wf.task_respond(
        json!({"task_id": task["task_id"], "expected_revision": task["revision"], "command_id": "c-bad", "response": "accept", "choice": "option_9"}),
        "local:test",
    );
    assert!(bad.is_err());
    let resolved = respond(&wf, &task, "accept", json!({"choice": "option_2"}));
    assert_eq!(resolved["task"]["state"], "resolved", "{resolved}");
    let reply = wf
        .orc_agent_reply(json!({"request_id": "help-esc", "workflow_id": run}))
        .unwrap();
    assert_eq!(reply["state"], "answered", "{reply}");
    assert_eq!(reply["answer"]["choice"], "option_2");
    assert_eq!(reply["answer"]["writer"], "user");
    assert_eq!(reply["answer"]["reply"], "Go with: Skip it.");

    let audits = help_audits(&h);
    assert_eq!(audits.len(), 2, "{audits:?}");
    assert_eq!(audits[0]["outcome"], "escalate");
    assert_eq!(audits[1]["decider"], "user");
    assert_eq!(audits[1]["projectId"], "proj-a");
    assert_eq!(audits[1]["runId"], run);
}

#[test]
fn options_above_the_dial_are_removed_before_the_decision() {
    let h = Harness::new();
    let wf = h.open();
    let run = start(&wf, "proj-a", "ISSUE-4");
    // Merging (95) is above the dial; the remaining option is chosen.
    let out = help(
        &wf,
        &run,
        "help-filter",
        json!({"options": [
            {"text": "Merge the pull request now", "label": "proceed", "action_key": "effect:forge.pr.merge", "recommended": true},
            {"text": "Proceed with the current branch"},
        ]}),
    );
    assert_eq!(out["state"], "answered", "{out}");
    assert_eq!(
        out["answer"]["choice"], "option_2",
        "the above-dial option was removed: {out}"
    );
    let rows = channel_rows(&h, "proj-a");
    let request = &rows.iter().find(|(k, _)| k == "help.request").unwrap().1;
    assert_eq!(request["options"][0]["kept"], false);
    assert_eq!(request["options"][0]["level"], 95);
    assert_eq!(request["options"][1]["kept"], true);

    // Only above-dial (or user-only) options left: escalate with the question shown.
    let only_high = help(
        &wf,
        &run,
        "help-high",
        json!({"options": [
            {"text": "Merge the pull request now", "action_key": "effect:forge.pr.merge"},
            {"text": "Change the scope to the API only"},
        ]}),
    );
    assert_eq!(only_high["state"], "needs_you", "{only_high}");
    assert_eq!(only_high["reason_code"], "no_legal_choice");

    // The agent says it needs the user's intent: always the user.
    let intent = help(
        &wf,
        &run,
        "help-intent",
        json!({"needs_user_intent": true, "options": [{"text": "Proceed"}]}),
    );
    assert_eq!(intent["state"], "needs_you", "{intent}");
    assert_eq!(intent["reason_code"], "help_requires_human");
}

#[test]
fn help_requests_are_isolated_per_project() {
    let h = Harness::new();
    let wf = h.open();
    let a = start(&wf, "proj-a", "ISSUE-A");
    let b = start(&wf, "proj-b", "ISSUE-B");

    let out = help(
        &wf,
        &a,
        "help-iso",
        json!({"action_key": "tool:shell_execute"}),
    );
    assert_eq!(out["state"], "needs_you");
    assert_eq!(out["project_id"], "proj-a");

    // A caller cannot route a request into another project.
    let spoofed = wf.orc_agent_request(
        json!({"kind": "help", "request_id": "help-spoof", "workflow_id": a, "project_id": "proj-b", "question": "q"}),
        "agent:local",
    );
    assert!(
        spoofed.is_err(),
        "project must match the requesting workflow"
    );

    // Project B's agents cannot read project A's request.
    assert!(wf
        .orc_agent_reply(json!({"request_id": "help-iso", "workflow_id": b}))
        .is_err());
    assert!(channel_rows(&h, "proj-b")
        .iter()
        .all(|(k, _)| !k.starts_with("help.")));
    assert!(channel_rows(&h, "proj-a")
        .iter()
        .any(|(k, _)| k == "help.request"));

    // Needs you shows only in project A.
    let tasks = wf.task_inbox(json!({})).unwrap();
    let help_tasks: Vec<&Value> = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["kind"] == "help")
        .collect();
    assert_eq!(help_tasks.len(), 1);
    assert_eq!(help_tasks[0]["project_id"], "proj-a");
    assert_eq!(help_tasks[0]["workflow_id"], a);

    // Each project's Tamma is distinct.
    let sa = wf.orc_status(json!({"project_id": "proj-a"})).unwrap();
    let sb = wf.orc_status(json!({"project_id": "proj-b"})).unwrap();
    assert_ne!(sa["orc_id"], sb["orc_id"]);
}

#[test]
fn tool_approvals_and_acceptance_are_recorded_in_the_project_agent_channel() {
    use tamma_workflows::decision::{AuditEvent, ChoiceId, DecisionKind, DecisionOutcome};
    let h = Harness::new();
    let wf = h.open();
    let a = start(&wf, "proj-a", "ISSUE-T");

    // Plan acceptance (level 80 > dial 75) was routed through the agent channel.
    let rows = channel_rows(&h, "proj-a");
    let route = rows
        .iter()
        .find(|(k, b)| k == "decision.route" && b["subject"] == "plan")
        .expect("plan decision routed in the agent channel");
    assert_eq!(route.1["decision"], "route_human");
    assert_eq!(route.1["documentType"], "plan");

    // A provider turn that named no project: recorded under its workflow's project.
    let audit = AuditEvent::human_resolution(
        "",
        &a,
        DecisionKind::ToolApproval,
        "tool:file_write",
        "Edit project file",
        75,
        75,
        DecisionOutcome::Proceed,
        ChoiceId::allow_once(),
    );
    let rec = tamma_providers::turns::AgentToolApproval {
        project_id: String::new(),
        workflow_id: a.clone(),
        turn_id: "turn-1".into(),
        request_id: Some("req-1".into()),
        sub_thread_id: None,
        role: Some("implementer".into()),
        audit,
    };
    wf.record_tool_approval(&rec).unwrap();
    wf.record_tool_approval(&rec).unwrap();
    let rows = channel_rows(&h, "proj-a");
    let approvals: Vec<_> = rows
        .iter()
        .filter(|(k, _)| k.starts_with("tool_approval"))
        .collect();
    assert_eq!(approvals.len(), 1, "idempotent per audit: {approvals:?}");
    assert_eq!(approvals[0].0, "tool_approval.answered");
    assert_eq!(approvals[0].1["role"], "implementer");
    assert_eq!(approvals[0].1["decided_by"], "user");
    assert_eq!(wf.project_of_workflow(&a).as_deref(), Some("proj-a"));
}
