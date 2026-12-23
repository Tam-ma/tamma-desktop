use serde_json::{json, Value};
use tamma_core::StoredEvent;

use super::*;

/// The gridcalc-sort benchmark run, trimmed to the event types the model reads and the fields it
/// uses: acts and ids only (no message text, account names replaced).
const GRIDCALC: &str = include_str!("fixtures/gridcalc-sort.events.json");
const GRIDCALC_WF: &str = "wf-01a24a21-66d7-713c-b818-c0ff037b3d4d";

fn gridcalc() -> RunTiming {
    let events: Vec<StoredEvent> = serde_json::from_str(GRIDCALC).unwrap();
    build(GRIDCALC_WF, &events).unwrap()
}

fn minutes(ms: i64) -> f64 {
    ms as f64 / 60_000.0
}

#[test]
fn a_recorded_run_s_buckets_add_up_to_its_wall_time() {
    let t = gridcalc();
    assert_eq!(t.status, "completed");
    assert_eq!(t.start_source, "request_message");
    assert_eq!(t.end_source, "workflow_completed");
    assert!((minutes(t.wall_ms) - 53.9).abs() < 0.05, "{}", t.wall_ms);
    assert_eq!(t.buckets.total(), t.wall_ms);
    assert!(
        t.buckets.unexplained_ms <= 3_000,
        "unexplained {}",
        t.buckets.unexplained_ms
    );
    // Every unexplained second over the line is its own delay line.
    let lines: i64 = t
        .delays
        .iter()
        .filter(|d| d.kind == "unexplained")
        .map(|d| d.ms)
        .sum();
    assert!(lines <= t.buckets.unexplained_ms);
    // Phases follow each other with no gap and each adds up on its own.
    assert_eq!(t.phases[0].started_at_ms, t.started_at_ms);
    assert_eq!(t.phases.last().unwrap().ended_at_ms, t.ended_at_ms);
    for w in t.phases.windows(2) {
        assert_eq!(w[0].ended_at_ms, w[1].started_at_ms);
    }
    for p in &t.phases {
        assert_eq!(p.buckets.total(), p.wall_ms, "{}", p.id);
        if !p.steps.is_empty() {
            let steps: i64 = p.steps.iter().map(|s| s.wall_ms).sum();
            assert_eq!(steps, p.wall_ms, "{}", p.id);
            for s in &p.steps {
                assert_eq!(s.buckets.total(), s.wall_ms, "{}/{}", p.id, s.id);
            }
        }
    }
}

#[test]
fn the_recorded_run_agrees_with_the_supervisor_s_numbers() {
    let t = gridcalc();
    // Waiting on the person: 13 tool approvals (24.5 min) plus questions, cards and gates.
    assert_eq!(t.person.tool_approvals, 13);
    assert!((minutes(t.person.tool_approval_ms) - 24.5).abs() < 0.05);
    assert_eq!(t.person.cards, 5);
    assert!((minutes(t.person.card_ms) - 5.8).abs() < 0.05);
    assert!((minutes(t.buckets.person_ms) - 30.3).abs() < 0.05);
    // Four repair rounds and the retry after the failed start.
    assert_eq!(t.delays.iter().filter(|d| d.kind == "repair").count(), 4);
    let retry: Vec<&Delay> = t.delays.iter().filter(|d| d.kind == "retry").collect();
    assert_eq!(retry.len(), 1);
    assert!(retry[0].cause.starts_with("workflow.start failed"));
    assert!((minutes(t.buckets.repair_ms) - 2.2).abs() < 0.05);
    // The rest is the agents' turns, their tool calls and Tamma's own steps.
    let rest = minutes(
        t.buckets.agent_ms + t.buckets.tools_ms + t.buckets.tamma_ms + t.buckets.unexplained_ms,
    );
    assert!((rest - 21.4).abs() < 0.1, "{rest}");
    // The run has no act events: its tool calls come from the streamed turn events.
    assert!(t.tools_separable);
    assert!(t.buckets.tools_ms > 0);
    assert!(!t.notes.iter().any(|n| n.code == "no_tool_events"));
}

#[test]
fn the_recorded_run_names_its_phases_and_steps() {
    let t = gridcalc();
    let ids: Vec<&str> = t.phases.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "request",
            "requirements",
            "research",
            "ambiguity",
            "plan",
            "ux_design",
            "test_spec",
            "implement",
            "visual_verify",
            "diff_review",
            "push",
            "pr",
            "merge",
            "completion",
        ]
    );
    let phase = |id: &str| t.phases.iter().find(|p| p.id == id).unwrap();
    // The clarity check had no turn of its own: Tamma wrote it.
    assert_eq!(phase("ambiguity").turns, 0);
    assert_eq!(phase("ambiguity").agent.as_deref(), Some("analyst"));
    assert_eq!(phase("push").turns, 0);
    let steps: Vec<&str> = phase("implement")
        .steps
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(
        steps,
        [
            "before_steps",
            "design",
            "red",
            "red",
            "green",
            "red_review",
            "refactor",
            "verify",
            "self_review",
            "after_steps",
        ]
    );
    // The merge gate waited on the person.
    let merge = t
        .answers
        .iter()
        .find(|a| a.phase == "merge")
        .expect("merge answer");
    assert_eq!(merge.answered_by, "person");
    assert!(merge.subject.starts_with("action:"));
    // Document acceptance inside the dial is the rules' answer, through the Orchestrator.
    assert!(t
        .answers
        .iter()
        .any(|a| a.kind == "acceptance" && a.answered_by == "rules"));
}

#[test]
fn the_recorded_run_lists_every_turn_s_model_and_account() {
    let t = gridcalc();
    assert_eq!(t.turns.len(), 27);
    let opus: Vec<&Turn> = t
        .turns
        .iter()
        .filter(|x| x.actual_model.as_deref() == Some("claude-opus-5-5"))
        .collect();
    assert_eq!(opus.len(), 24);
    assert!(opus
        .iter()
        .all(|x| x.account.as_deref() == Some("claude-a")));
    assert_eq!(opus.iter().filter(|x| x.resumed == Some(true)).count(), 21);
    let sonnet: Vec<&Turn> = t
        .turns
        .iter()
        .filter(|x| x.actual_model.as_deref() == Some("claude-sonnet-5-5"))
        .collect();
    assert_eq!(sonnet.len(), 3);
    assert!(sonnet.iter().all(|x| x.role.as_deref() == Some("reviewer")
        && x.account.as_deref() == Some("claude")
        && x.requested_model.as_deref() == Some("sonnet")));
    assert!(t.turns.iter().all(|x| x.fell_back == Some(false)));
    assert!(t
        .turns
        .iter()
        .all(|x| x.provider.as_deref() == Some("claude")));
    let max_cache = t
        .turns
        .iter()
        .filter_map(|x| x.tokens.cache_read)
        .max()
        .unwrap();
    assert!(max_cache > 3_900_000, "{max_cache}");
    // Wrong labels at the source are shown as recorded, and flagged.
    let req: Vec<&Turn> = t
        .turns
        .iter()
        .filter(|x| x.phase == "requirements" && x.agent.as_deref() != Some("orchestrator"))
        .collect();
    assert_eq!(req.len(), 5);
    assert!(req.iter().all(|x| x.role.as_deref() == Some("planner")
        && x.work_role.as_deref() == Some("architect")
        && x.inputs_role.as_deref() == Some("product_owner")
        && x.role_flag == Some("contradicts_inputs")));
    let routing: Vec<&str> = t
        .turns
        .iter()
        .filter(|x| x.role_flag == Some("routing_role"))
        .filter_map(|x| x.step.as_deref())
        .collect();
    assert_eq!(routing, ["design", "red_review", "verify", "self_review"]);
    let implement = t
        .turns
        .iter()
        .find(|x| x.step.as_deref() == Some("green"))
        .unwrap();
    assert_eq!(implement.sub_thread.as_deref(), Some("Implement"));
    assert_eq!(implement.agent.as_deref(), Some("implementer"));
    // The plan's review sub-thread is named by its status changes alone.
    let review = t
        .turns
        .iter()
        .find(|x| x.phase == "plan" && x.role.as_deref() == Some("reviewer"))
        .unwrap();
    assert_eq!(review.sub_thread.as_deref(), Some("Review"));
    // The completion check's inputs name the work role (`chat`): no flag.
    let last = t.turns.last().unwrap();
    assert_eq!((last.phase.as_str(), last.role_flag), ("completion", None));
}

#[test]
fn a_workflow_with_no_start_event_has_no_timing() {
    let events: Vec<StoredEvent> = serde_json::from_str(GRIDCALC).unwrap();
    assert!(build("wf-missing", &events).is_none());
}

/// One stored event at `secs` past a fixed minute.
fn ev(seq: u64, ty: &str, secs: u32, payload: Value) -> StoredEvent {
    serde_json::from_value(json!({
        "seq": seq.to_string(),
        "event_id": format!("00000000-0000-7000-8000-{seq:012}"),
        "type": ty,
        "schema_version": 1,
        "recorded_at": format!("2026-12-06T10:{:02}:{:02}.000Z", secs / 60, secs % 60),
        "correlation_id": format!("00000000-0000-7000-8000-{seq:012}"),
        "payload": payload,
        "tags": [{"key": "workflowId", "value": "wf-x"}],
    }))
    .unwrap()
}

fn turn(seq: u64, end_secs: u32, duration_secs: u32, id: &str) -> StoredEvent {
    let at = OffsetDateTime::parse(
        &format!(
            "2026-12-06T10:{:02}:{:02}.000Z",
            end_secs / 60,
            end_secs % 60
        ),
        &Rfc3339,
    )
    .unwrap()
    .unix_timestamp()
        * 1000;
    ev(
        seq,
        "COST.TURN.RECORDED",
        end_secs,
        json!({"agent_id": "wf-x", "turn_id": id, "at_ms": at,
               "duration_ms": u64::from(duration_secs) * 1000, "role": "implementer"}),
    )
}

#[test]
fn tool_calls_come_out_of_agent_time_and_an_unanswered_ask_is_noted() {
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        // A tool call from 10 s to 25 s inside a turn from 5 s to 40 s.
        ev(
            2,
            "ACT.TOOL.STARTED",
            10,
            json!({"workflowId": "wf-x", "turnId": "t1", "toolCallId": "c1"}),
        ),
        ev(
            3,
            "ACT.TOOL.COMPLETED",
            25,
            json!({"workflowId": "wf-x", "turnId": "t1", "toolCallId": "c1"}),
        ),
        // A completion with no start: its duration places it.
        ev(
            4,
            "ACT.TOOL.COMPLETED",
            35,
            json!({"workflowId": "wf-x", "turnId": "t1", "toolCallId": "c2", "durationMs": 5000}),
        ),
        // Asked, never answered.
        ev(
            5,
            "DECISION.AUDIT.MADE",
            36,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "shell.run",
                   "escalate": true, "reason": "level 85 exceeds dial 75"}),
        ),
        turn(6, 40, 35, "t1"),
        ev(
            7,
            "WORKFLOW.RUN.COMPLETED",
            60,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert!(t.tools_separable);
    assert_eq!(t.wall_ms, 60_000);
    assert_eq!(t.buckets.tools_ms, 20_000);
    assert_eq!(t.buckets.agent_ms, 15_000);
    // 0–5 s: nothing recorded inside but the turn's own start; 40–60 s: only the end event.
    assert_eq!(t.buckets.tamma_ms + t.buckets.unexplained_ms, 25_000);
    assert_eq!(t.buckets.total(), t.wall_ms);
    assert!(t.notes.iter().any(|n| n.code == "unpaired_wait"));
    assert_eq!(t.person.tool_approvals, 0);
}

#[test]
fn a_gap_with_no_event_inside_is_unexplained_and_listed() {
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        turn(2, 10, 10, "t1"),
        // 10 s to 50 s: nothing at all.
        turn(3, 60, 10, "t2"),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.status, "running");
    assert_eq!(t.end_source, "last_event");
    assert!(t.notes.iter().any(|n| n.code == "still_running"));
    assert_eq!(t.buckets.agent_ms, 20_000);
    assert_eq!(t.buckets.unexplained_ms, 40_000);
    let line = t.delays.iter().find(|d| d.kind == "unexplained").unwrap();
    assert_eq!((line.ms, line.cause.as_str()), (40_000, "no_event"));
}

#[test]
fn a_fallback_names_the_accounts_passed_over() {
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        ev(
            2,
            "PROVIDER_FAILOVER.SELECT.SUCCEEDED",
            1,
            json!({"workflowId": "wf-x", "decisions": [
                {"instance_id": "first", "position": 0, "exclusions": [{"reason": "quota_exhausted"}]},
                {"instance_id": "second", "position": 1, "exclusions": []}]}),
        ),
        ev(
            3,
            "PROVIDER_RUN.FINISH.SUCCEEDED",
            10,
            json!({"attemptId": "t1", "workflowId": "wf-x", "accountId": "second",
                   "model": "m", "actualModel": "m-1", "resumedNativeThread": false}),
        ),
        ev(
            4,
            "PROVIDER_RUN.ROLE.RESOLVED",
            10,
            json!({"workflowId": "wf-x", "accountId": "second", "fellBack": true,
                   "rankPosition": 1, "provider": "p", "workRole": "lead"}),
        ),
        turn(5, 10, 8, "t1"),
    ];
    let t = build("wf-x", &events).unwrap();
    let x = &t.turns[0];
    assert_eq!(x.fell_back, Some(true));
    assert_eq!(x.fallback_reason.as_deref(), Some("first: quota_exhausted"));
    assert_eq!(x.requested_model.as_deref(), Some("m"));
    // The record names no model source: the actual model is unknown, `actualModel` or not.
    assert_eq!(x.actual_model, None);
    assert_eq!(x.work_role.as_deref(), Some("lead"));
}

#[test]
fn tool_calls_pair_within_their_turn_and_a_session_end_gives_a_missing_duration() {
    let mut no_duration = turn(5, 50, 0, "t2");
    no_duration
        .payload
        .as_object_mut()
        .unwrap()
        .remove("duration_ms");
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        // The same call id in two turns: each completion pairs with its own turn's start.
        ev(
            2,
            "ACT.TOOL.STARTED",
            2,
            json!({"workflowId": "wf-x", "turnId": "t1", "toolCallId": "c1"}),
        ),
        ev(
            3,
            "ACT.TOOL.STARTED",
            30,
            json!({"workflowId": "wf-x", "turnId": "t2", "toolCallId": "c1"}),
        ),
        ev(
            4,
            "ACT.TOOL.COMPLETED",
            40,
            json!({"workflowId": "wf-x", "turnId": "t2", "toolCallId": "c1"}),
        ),
        turn(6, 10, 10, "t1"),
        // t2's record has no duration: its session end says 25 s.
        ev(
            7,
            "ACT.SESSION.ENDED",
            50,
            json!({"workflowId": "wf-x", "turnId": "t2", "toolCallId": null, "durationMs": 25000}),
        ),
        no_duration,
        ev(
            8,
            "WORKFLOW.RUN.COMPLETED",
            50,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    // t2's call ran 30–40 s; t1's start stays open (no completion), so it adds nothing.
    assert_eq!(t.buckets.tools_ms, 10_000);
    assert_eq!(t.turns[1].ms, 25_000);
    // Agent: t1 0–10 s, t2 25–50 s less its tool call.
    assert_eq!(t.buckets.agent_ms, 10_000 + 15_000);
    assert!(!t.notes.iter().any(|n| n.code == "turn_without_duration"));
}

#[test]
fn coding_run_questions_bare_gates_and_odd_records_are_each_accounted_for() {
    let mut bad_time = ev(
        9,
        "DOCUMENT.PRODUCE.RECORDED",
        1,
        json!({"workflow_id": "wf-x"}),
    );
    bad_time.recorded_at = "yesterday".into();
    let mut no_duration = turn(10, 30, 0, "t-none");
    no_duration
        .payload
        .as_object_mut()
        .unwrap()
        .remove("duration_ms");
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        ev(
            2,
            "DEVRUN.RUN.STARTED",
            1,
            json!({"workId": "wf-x", "runId": "cod-1"}),
        ),
        // The coding run asks the person: 10 s.
        ev(
            3,
            "DEVRUN.RUN.WAITING",
            5,
            json!({"runId": "cod-1", "kind": "missing_tool"}),
        ),
        ev(
            4,
            "DEVRUN.RUN.ANSWERED",
            15,
            json!({"runId": "cod-1", "answeredBy": "person"}),
        ),
        // A gate with no card, answered by the Orchestrator itself: not the person's time.
        ev(
            5,
            "WORKFLOW.BOOKMARK.OPENED",
            20,
            json!({"workflow_id": "wf-x", "bookmark_id": "bm-1", "gate": "review"}),
        ),
        ev(
            6,
            "WORKFLOW.BOOKMARK.CONSUMED",
            22,
            json!({"workflow_id": "wf-x", "bookmark_id": "bm-1", "consumed_by": "orc:p1:orc-1"}),
        ),
        // A tool approval answered by something this build has no word for.
        ev(
            7,
            "DECISION.AUDIT.MADE",
            23,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "shell.run",
                   "escalate": true, "reasonCode": "exceeds_dial"}),
        ),
        ev(
            8,
            "DECISION.AUDIT.MADE",
            25,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "shell.run",
                   "decider": "timeout", "choice": "deny"}),
        ),
        bad_time,
        no_duration,
        ev(
            11,
            "WORKFLOW.RUN.COMPLETED",
            40,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.buckets.total(), t.wall_ms);
    assert_eq!(t.person.cards, 1);
    assert_eq!(t.person.card_ms, 10_000);
    assert_eq!(t.buckets.person_ms, 10_000);
    let gate = t.answers.iter().find(|a| a.kind == "gate").unwrap();
    assert_eq!(
        (gate.answered_by.as_str(), gate.subject.as_str()),
        ("orchestrator", "review")
    );
    let approval = t
        .answers
        .iter()
        .find(|a| a.kind == "tool_approval")
        .unwrap();
    assert_eq!(approval.answered_by, "timeout");
    assert_eq!(approval.subject, "shell.run: exceeds_dial");
    let codes: Vec<&str> = t.notes.iter().map(|n| n.code).collect();
    assert!(codes.contains(&"bad_timestamp"), "{codes:?}");
    assert!(codes.contains(&"turn_without_duration"), "{codes:?}");
}

#[test]
fn stage_starts_repair_ends_approval_requests_and_turn_traces_are_read() {
    let mut traced = turn(6, 40, 30, "t1");
    let o = traced.payload.as_object_mut().unwrap();
    for (k, v) in [
        ("live_turn_id", json!("L1")),
        ("stage_id", json!("plan")),
        ("step_id", json!("produce:r0:a1")),
        ("sub_thread_id", json!("wf-x:plan")),
        ("role", json!("planner")),
        ("work_role", json!("architect")),
        ("routing_role", json!("architect")),
        ("requested_model", json!("opus")),
        ("model", json!("claude-opus-5-5")),
        ("resumed", json!(true)),
        ("rank_position", json!(1)),
        ("fallback_reason", json!("quota_exhausted")),
        ("account_id", json!("acct-b")),
    ] {
        o.insert(k.into(), v);
    }
    let mut repair_turn = turn(8, 60, 15, "t2");
    repair_turn
        .payload
        .as_object_mut()
        .unwrap()
        .insert("live_turn_id".into(), json!("L2"));
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        ev(
            2,
            "SUBTHREAD.SPAWN.RECORDED",
            5,
            json!({"subThreadId": "wf-x:plan", "title": "Plan", "agent": "planner"}),
        ),
        ev(
            3,
            "WORKFLOW.STAGE.STARTED",
            10,
            json!({"workflow_id": "wf-x", "stage_id": "plan", "actor": "agent"}),
        ),
        // The plan turn's tool call, from its stream only: 15–20 s.
        ev(
            4,
            "PROVIDER_RUN.TURN.STREAMED",
            15,
            json!({"workflowId": "wf-x", "turnId": "L1",
                   "event": {"type": "tool_call_started", "call_id": "c1"}}),
        ),
        ev(
            5,
            "PROVIDER_RUN.TURN.STREAMED",
            20,
            json!({"workflowId": "wf-x", "turnId": "L1",
                   "event": {"type": "tool_call_completed", "call_id": "c1"}}),
        ),
        traced,
        ev(
            7,
            "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED",
            40,
            json!({"workflow_id": "wf-x", "stage_id": "plan", "round": 1,
                   "violation_codes": ["PLAN.X"]}),
        ),
        repair_turn,
        ev(
            9,
            "WORKFLOW.LIFECYCLE.REPAIR_ENDED",
            62,
            json!({"workflow_id": "wf-x", "stage_id": "plan", "round": 1,
                   "outcome": "repaired", "step_id": "produce:r1:a1"}),
        ),
        ev(
            10,
            "WORKFLOW.STAGE.COMPLETED",
            65,
            json!({"workflow_id": "wf-x", "stage_id": "plan"}),
        ),
        ev(
            11,
            "WORKFLOW.STAGE.STARTED",
            70,
            json!({"workflow_id": "wf-x", "stage_id": "implement", "actor": "tamma"}),
        ),
        // Asked at 75 s, the escalated audit a second later, answered at 90 s.
        ev(
            12,
            "DECISION.APPROVAL.REQUESTED",
            75,
            json!({"requestId": "r1", "turnId": "L3", "actionId": "fs.write", "level": "ask"}),
        ),
        ev(
            13,
            "DECISION.AUDIT.MADE",
            76,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "fs.write",
                   "requestId": "r1", "escalate": true, "reason": "writes outside the tree"}),
        ),
        ev(
            14,
            "DECISION.AUDIT.MADE",
            90,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "fs.write",
                   "requestId": "r1", "decider": "local-uid:501", "choice": "allow_once"}),
        ),
        ev(
            15,
            "WORKFLOW.BOOKMARK.OPENED",
            96,
            json!({"workflow_id": "wf-x", "bookmark_id": "b1", "gate": "merge"}),
        ),
        ev(
            16,
            "WORKFLOW.BOOKMARK.CONSUMED",
            100,
            json!({"workflow_id": "wf-x", "bookmark_id": "b1", "consumed_by": "local-uid:501",
                   "answered_by": "orchestrator"}),
        ),
        ev(
            17,
            "WORKFLOW.STAGE.COMPLETED",
            100,
            json!({"workflow_id": "wf-x", "stage_id": "implement"}),
        ),
        ev(
            18,
            "WORKFLOW.RUN.COMPLETED",
            100,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.buckets.total(), t.wall_ms);
    // Each stage starts where the previous phase ended and holds until its start event.
    let plan = &t.phases[0];
    assert_eq!(
        (plan.id.as_str(), plan.start_source),
        ("plan", "stage_started")
    );
    assert_eq!(plan.actor.as_deref(), Some("agent"));
    let steps: Vec<(&str, i64)> = plan
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.wall_ms))
        .collect();
    assert_eq!(steps, [("before_start", 10_000), ("stage", 55_000)]);
    let implement = &t.phases[1];
    assert_eq!(implement.actor.as_deref(), Some("tamma"));
    assert_eq!(implement.steps[0].id, "before_start");
    assert_eq!(implement.steps[0].wall_ms, 5_000);
    assert!(!t.notes.iter().any(|n| n.code == "stage_start_inferred"));
    // The traced turn names its own step, sub-thread and routing.
    let t1 = &t.turns[0];
    assert_eq!(t1.step.as_deref(), Some("produce:r0:a1"));
    assert_eq!(t1.sub_thread.as_deref(), Some("Plan"));
    assert_eq!(t1.routing_role.as_deref(), Some("architect"));
    assert_eq!(t1.requested_model.as_deref(), Some("opus"));
    assert_eq!((t1.resumed, t1.fell_back), (Some(true), Some(true)));
    assert_eq!(t1.fallback_reason.as_deref(), Some("quota_exhausted"));
    assert_eq!(t1.role_flag, None);
    // A traced record without `resumed` started a new session.
    assert_eq!(
        (t.turns[1].resumed, t.turns[1].fell_back),
        (Some(false), Some(false))
    );
    // The streamed tool call, the whole repair round (one delay line, not two), the approval
    // from its request.
    assert_eq!(t.buckets.tools_ms, 5_000);
    assert_eq!(t.buckets.repair_ms, 22_000);
    let repairs: Vec<&Delay> = t.delays.iter().filter(|d| d.kind == "repair").collect();
    assert_eq!(repairs.len(), 1);
    assert_eq!(repairs[0].cause, "PLAN.X (repaired)");
    assert_eq!(repairs[0].step.as_deref(), Some("produce:r1:a1"));
    assert_eq!(t.turns[1].repair.as_deref(), Some("PLAN.X"));
    assert_eq!(t.person.tool_approvals, 1);
    assert_eq!(t.person.tool_approval_ms, 15_000);
    assert_eq!(t.buckets.person_ms, 15_000);
    // The merge gate's own record says the Orchestrator answered it.
    let merge = t.answers.iter().find(|a| a.subject == "merge").unwrap();
    assert_eq!(merge.answered_by, "orchestrator");
    assert!(!t.notes.iter().any(|n| n.code == "unpaired_wait"));
}

/// The roombook-move benchmark run (v0.1.44, Opus), trimmed like the gridcalc one.
const ROOMBOOK: &str = include_str!("fixtures/roombook-move.events.json");
const ROOMBOOK_WF: &str = "wf-01a24a5a-0632-710e-8f41-5c2ed388f210";

fn roombook() -> RunTiming {
    let events: Vec<StoredEvent> = serde_json::from_str(ROOMBOOK).unwrap();
    build(ROOMBOOK_WF, &events).unwrap()
}

/// Minutes from the request, as the supervisor counts them.
fn from_request(t: &RunTiming, ms: i64) -> f64 {
    minutes(ms - t.started_at_ms)
}

#[test]
fn the_second_recorded_run_adds_up_and_agrees_with_the_supervisor_s_numbers() {
    let t = roombook();
    assert_eq!(t.status, "completed");
    assert_eq!(t.buckets.total(), t.wall_ms);
    assert!((minutes(t.wall_ms) - 110.4).abs() < 0.05);
    assert!(t.buckets.unexplained_ms < 5_000);
    // Waiting on the person: 31 tool approvals (one asked as `shell.run.unsandboxed` and
    // answered as `fs.read.outside`: paired by its request id, not its action), plus the
    // questions, cards, the plan escalation and the merge.
    assert_eq!(t.person.tool_approvals, 31);
    assert!((minutes(t.person.tool_approval_ms) - 56.8).abs() < 0.05);
    assert!((minutes(t.person.card_ms) - 11.0).abs() < 0.05);
    // 67.74 min: the supervisor's 67.8 is 56.8 + 11.0, each already rounded.
    assert!((minutes(t.buckets.person_ms) - 67.8).abs() < 0.1);
    assert!(!t.notes.iter().any(|n| n.code == "unpaired_wait"));
    let mut actions: HashMap<&str, u32> = HashMap::new();
    for d in t.delays.iter().filter(|d| d.kind == "tool_approval") {
        *actions
            .entry(d.cause.split(':').next().unwrap())
            .or_default() += 1;
    }
    let expected = [
        ("shell.run", 11),
        ("fs.read.outside", 10),
        ("shell.run.local", 4),
        ("fs.write", 4),
        ("shell.opaque", 1),
        ("shell.run.unsandboxed", 1),
    ];
    assert_eq!(actions, expected.into_iter().collect());
    // The plan escalation is a wait on the person: asked at 11:13, answered at 14:16.
    let esc = t
        .delays
        .iter()
        .find(|d| d.cause == "escalation: Plan needs your answer")
        .unwrap();
    assert_eq!(
        (esc.phase.as_str(), esc.answered_by.as_deref()),
        ("plan", Some("person"))
    );
    assert!((from_request(&t, esc.started_at_ms) - 11.22).abs() < 0.02);
    assert!((from_request(&t, esc.started_at_ms + esc.ms) - 14.27).abs() < 0.02);
    // Three repair rounds.
    let repairs: Vec<&str> = t
        .delays
        .iter()
        .filter(|d| d.kind == "repair")
        .map(|d| d.cause.as_str())
        .collect();
    assert_eq!(repairs.len(), 3);
    assert!(repairs[0].contains("RANKING_UNSTABLE"));
    assert!(repairs[1].contains("TOKEN_NOT_GROUNDED"));
    assert!(repairs[2].starts_with("SHAPE."));
}

#[test]
fn the_second_recorded_run_shows_each_rework_loop_as_its_own_step() {
    let t = roombook();
    let implement = t.phases.iter().find(|p| p.id == "implement").unwrap();
    let steps: Vec<(&str, i64)> = implement
        .steps
        .iter()
        .filter(|s| !s.id.ends_with("_steps"))
        .map(|s| (s.id.as_str(), (s.started_at_ms - t.started_at_ms) / 1000))
        .collect();
    let secs = |m: i64, s: i64| m * 60 + s;
    assert_eq!(
        steps,
        [
            ("design", secs(21, 52)),
            ("red", secs(23, 16)),
            ("red", secs(35, 51)),
            ("red", secs(45, 55)),
            ("green", secs(48, 37)),
            ("refactor", secs(59, 14)),
            ("verify", secs(61, 29)),
            ("verify", secs(69, 4)),
            ("self_review", secs(80, 38)),
            ("green", secs(85, 19)),
            ("verify", secs(97, 55)),
            ("self_review", secs(103, 3)),
        ]
    );
    let last = implement
        .steps
        .iter()
        .rfind(|s| s.id == "self_review")
        .unwrap();
    // The coding run completed at 105:43; the stage ended at 105:45.
    assert!((from_request(&t, last.ended_at_ms) - 105.72).abs() < 0.01);
    assert!((from_request(&t, implement.ended_at_ms) - 105.75).abs() < 0.01);
}

#[test]
fn the_second_recorded_run_lists_every_turn_s_model_and_account() {
    let t = roombook();
    // 28 turns carry the run; 2 Orchestrator chat turns fall inside its time.
    assert_eq!(t.turns.len(), 30);
    let chat = t
        .turns
        .iter()
        .filter(|x| x.agent.as_deref() == Some("orchestrator"))
        .count();
    assert_eq!(chat, 2);
    assert!(t.turns.iter().all(|x| x.fell_back == Some(false)));
    let mut models: HashMap<(&str, &str), u32> = HashMap::new();
    for x in &t.turns {
        let key = (
            x.account.as_deref().unwrap(),
            x.actual_model.as_deref().unwrap(),
        );
        *models.entry(key).or_default() += 1;
    }
    let expected = [
        (("claude-a", "claude-opus-5-5"), 27),
        (("claude", "claude-sonnet-5-5"), 3),
    ];
    assert_eq!(models, expected.into_iter().collect());
    let reviewers = t
        .turns
        .iter()
        .filter(|x| x.agent.as_deref() == Some("reviewer"));
    assert!(reviewers.clone().count() == 3);
    assert!(reviewers
        .into_iter()
        .all(|x| x.requested_model.as_deref() == Some("sonnet")));
    let resumed = t.turns.iter().filter(|x| x.resumed == Some(true)).count();
    assert_eq!(resumed, 24);
}

/// The gridcalc-sort benchmark run on v0.1.46, trimmed like the others. Its start was a
/// "Start the work?" card, answered through the card's proposal id (no message id).
const GRIDCALC_46: &str = include_str!("fixtures/gridcalc-sort-v0146.events.json");
const GRIDCALC_46_WF: &str = "wf-01a24adf-4f3e-7385-b4c8-9d0ec9a2b7c6";

/// The same recorded run as the Orchestrator now answers it (#578): its two below-dial asks
/// from read-only steps (`shell.run.local`, `out_of_scope`) are answered by the Orchestrator at
/// once, with no card. The run's record changes only there: the escalated audit becomes the
/// Orchestrator's decision, and the card's ask, its answer and the person's audit are gone.
/// Those two are counted as the Orchestrator's decisions, not as waits on the person.
#[test]
fn asks_the_orchestrator_answers_are_its_decisions_not_waits_on_the_person() {
    let mut events: Vec<Value> = serde_json::from_str(GRIDCALC_46).unwrap();
    let audit = |e: &Value| e["type"] == "DECISION.AUDIT.MADE";
    let asked: Vec<String> = events
        .iter()
        .filter(|e| {
            audit(e)
                && e["payload"]["actionId"] == "shell.run.local"
                && e["payload"]["escalate"] == true
        })
        .map(|e| e["seq"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(asked, ["767", "775"]);
    // Each ask's card: the streamed ask right after the audit, and its answer.
    let card = ["768", "771", "776", "779"];
    for seq in card {
        let e = events.iter().find(|e| e["seq"] == seq).unwrap();
        let ty = &e["payload"]["event"]["type"];
        assert!(
            ty == "approval_requested" || ty == "approval_resolved",
            "{e}"
        );
    }
    events.retain(|e| {
        let answered_by_person = audit(e)
            && e["payload"]["actionId"] == "shell.run.local"
            && e["payload"]["decider"] == "user";
        !answered_by_person && !card.contains(&e["seq"].as_str().unwrap())
    });
    for e in events
        .iter_mut()
        .filter(|e| asked.contains(&e["seq"].as_str().unwrap().to_owned()))
    {
        // One answered within the accepted delay (10 ms), one over it.
        let delay = if e["seq"] == "767" { 3 } else { 250 };
        let p = e["payload"].as_object_mut().unwrap();
        p.insert("delayMs".into(), json!(delay));
        p.insert("escalate".into(), json!(false));
        p.insert("decider".into(), json!("orchestrator"));
        p.insert("choice".into(), json!("allow_once"));
        p.insert("reasonCode".into(), json!("orchestrator_allowed"));
        p.insert("guard".into(), json!("out_of_scope"));
        p.insert(
            "routing".into(),
            json!({"to": "orchestrator", "rule": "read_only_step", "guard": "out_of_scope", "answer": "local_run"}),
        );
    }
    let events: Vec<StoredEvent> = serde_json::from_value(Value::Array(events)).unwrap();
    let t = build(GRIDCALC_46_WF, &events).unwrap();
    assert_adds_up(&t);
    // 9 waits on the person (11 before), none of them the Orchestrator's.
    assert_eq!(t.person.tool_approvals, 9);
    assert!(!t
        .delays
        .iter()
        .any(|d| d.kind == "tool_approval" && d.cause.starts_with("shell.run.local")));
    let answered: u32 = t
        .phases
        .iter()
        .map(|p| p.orchestrator_answered_tool_calls)
        .sum();
    assert_eq!(answered, 2);
    // An automatic answer over the accepted delay is a defect the timing view counts.
    let slow: u32 = t.phases.iter().map(|p| p.slow_auto_approvals).sum();
    assert_eq!(slow, 1);
    // As recorded, nothing was the Orchestrator's.
    let recorded: Vec<StoredEvent> = serde_json::from_str(GRIDCALC_46).unwrap();
    let before = build(GRIDCALC_46_WF, &recorded).unwrap();
    assert_eq!(before.person.tool_approvals, 11);
    assert!(before
        .phases
        .iter()
        .all(|p| p.orchestrator_answered_tool_calls == 0));
}

#[test]
fn the_third_recorded_run_agrees_with_the_supervisor_s_rows() {
    let events: Vec<StoredEvent> = serde_json::from_str(GRIDCALC_46).unwrap();
    let t = build(GRIDCALC_46_WF, &events).unwrap();
    assert_adds_up(&t);
    // Whole seconds from the request, as the supervisor counts them (mm:ss, truncated).
    let at = |ms: i64| (ms - t.started_at_ms) / 1000;
    let secs = |m: i64, s: i64| m * 60 + s;
    // The run starts at the chat thread's first message, not at the message the card asked
    // about, and lasts 39:32.
    assert_eq!(t.start_source, "request_message");
    assert_eq!(at(t.ended_at_ms), secs(39, 32));
    assert!(t.buckets.unexplained_ms < 5_000);
    let delay = |kind: &str, cause: &str| {
        let d = t
            .delays
            .iter()
            .find(|d| d.kind == kind && d.cause.starts_with(cause))
            .unwrap_or_else(|| panic!("no {kind} delay {cause}"));
        assert_eq!(d.answered_by.as_deref(), Some("person"));
        (at(d.started_at_ms), at(d.started_at_ms + d.ms))
    };
    // The person's reply in the thread: from the orchestrator's last turn to 01:15.
    assert_eq!(delay("reply", "request thread"), (secs(0, 28), secs(1, 15)));
    assert_eq!((t.person.replies, t.person.reply_ms / 1000), (1, 47));
    // The "Start the work?" card, from 01:29 to the start its click made (04:54: no click
    // event, so the start stands for it).
    assert_eq!(delay("card", "start"), (secs(1, 29), secs(4, 54)));
    assert_eq!(delay("card", "clarification"), (secs(11, 9), secs(13, 30)));
    assert_eq!(delay("card", "test_command"), (secs(19, 4), secs(25, 43)));
    assert_eq!(delay("card", "action"), (secs(38, 35), secs(39, 12)));
    let phase = |id: &str| {
        let p = t.phases.iter().find(|p| p.id == id).unwrap();
        (at(p.started_at_ms), at(p.ended_at_ms))
    };
    assert_eq!(phase("requirements"), (secs(4, 54), secs(8, 59)));
    assert_eq!(phase("ambiguity").1, secs(11, 9));
    assert_eq!(phase("plan").1, secs(15, 53));
    assert_eq!(phase("ux_design").1, secs(18, 2));
    assert_eq!(phase("test_spec").1, secs(19, 4));
    assert_eq!(phase("diff_review").1, secs(38, 31));
    let implement = t.phases.iter().find(|p| p.id == "implement").unwrap();
    let design = implement.steps.iter().find(|s| s.id == "design").unwrap();
    let review = implement
        .steps
        .iter()
        .find(|s| s.id == "self_review")
        .unwrap();
    // Coding from 25:44; the coding run completed at 37:25 and the stage ended at 37:26.
    assert_eq!(
        (at(design.started_at_ms), at(review.ended_at_ms)),
        (secs(25, 44), secs(37, 25))
    );
    assert_eq!(at(implement.ended_at_ms), secs(37, 26));
    let reds: Vec<i64> = implement
        .steps
        .iter()
        .filter(|s| s.id == "red")
        .map(|s| at(s.started_at_ms))
        .collect();
    assert_eq!(reds, [secs(26, 29), secs(29, 25), secs(31, 15)]);
    // 11 tool approvals, 110 s in all.
    assert_eq!(t.person.tool_approvals, 11);
    assert_eq!(t.person.tool_approval_ms / 1000, 110);
    let mut actions: HashMap<&str, u32> = HashMap::new();
    for d in t.delays.iter().filter(|d| d.kind == "tool_approval") {
        *actions
            .entry(d.cause.split(':').next().unwrap())
            .or_default() += 1;
    }
    let expected = [
        ("fs.read.outside", 5),
        ("shell.run", 3),
        ("shell.run.local", 2),
        ("unknown", 1),
    ];
    assert_eq!(actions, expected.into_iter().collect());
    // 29 turns, $8.69: the supervisor's 28 and $8.47 leave out the completion turn, which ran
    // inside the run (39:15 to 39:32).
    let cost = |x: &Turn| x.cost_usd.as_deref().unwrap().parse::<f64>().unwrap();
    assert_eq!(t.turns.len(), 29);
    let total: f64 = t.turns.iter().map(cost).sum();
    assert!((total - 8.69).abs() < 0.005);
    let last = t.turns.last().unwrap();
    assert_eq!(last.phase, "completion");
    assert!((total - cost(last) - 8.47).abs() < 0.005);
    let chat = t.turns.iter().filter(|x| x.phase == "request").count();
    assert_eq!(chat, 4);
}

/// An event `ms` after 10:00:00 with the given tags.
fn at(seq: u64, ty: &str, ms: i64, payload: Value, tags: &[(&str, &str)]) -> StoredEvent {
    let base = OffsetDateTime::parse("2026-12-06T10:00:00Z", &Rfc3339).unwrap();
    let when = base + time::Duration::milliseconds(ms);
    let tags: Vec<Value> = tags
        .iter()
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    serde_json::from_value(json!({
        "seq": seq.to_string(),
        "event_id": format!("00000000-0000-7000-8000-{seq:012}"),
        "type": ty,
        "schema_version": 1,
        "recorded_at": when.format(&Rfc3339).unwrap(),
        "correlation_id": format!("00000000-0000-7000-8000-{seq:012}"),
        "payload": payload,
        "tags": tags,
    }))
    .unwrap()
}

/// 10:00:00 plus `ms`, in Unix milliseconds.
fn unix_ms(ms: i64) -> i64 {
    OffsetDateTime::parse("2026-12-06T10:00:00Z", &Rfc3339)
        .unwrap()
        .unix_timestamp()
        * 1000
        + ms
}

/// A turn record ending `end_ms` after 10:00 that lasted `dur_ms`.
fn turn_at(seq: u64, end_ms: i64, dur_ms: i64, agent: &str, tags: &[(&str, &str)]) -> StoredEvent {
    at(
        seq,
        "COST.TURN.RECORDED",
        end_ms,
        json!({"agent_id": agent, "turn_id": format!("t{seq}"), "at_ms": unix_ms(end_ms),
               "duration_ms": dur_ms, "role": "implementer"}),
        tags,
    )
}

fn assert_adds_up(t: &RunTiming) {
    assert_eq!(t.buckets.total(), t.wall_ms);
    let b = t.buckets;
    for v in [
        b.agent_ms,
        b.tools_ms,
        b.person_ms,
        b.repair_ms,
        b.tamma_ms,
        b.unexplained_ms,
    ] {
        assert!(v >= 0, "{b:?}");
    }
    for p in &t.phases {
        assert_eq!(p.buckets.total(), p.wall_ms, "{}", p.id);
        if !p.steps.is_empty() && t.truncated.steps == 0 {
            let steps: i64 = p.steps.iter().map(|s| s.wall_ms).sum();
            assert_eq!(steps, p.wall_ms, "{} steps", p.id);
            for s in &p.steps {
                assert_eq!(s.buckets.total(), s.wall_ms, "{}/{}", p.id, s.id);
            }
        }
    }
}

const WFX: &[(&str, &str)] = &[("workflowId", "wf-x"), ("projectId", "p1")];

#[test]
fn a_resumed_run_ends_at_its_last_end_and_its_pause_is_a_wait() {
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        turn_at(2, 50_000, 40_000, "wf-x", WFX),
        at(
            3,
            "WORKFLOW.RUN.NOT_DONE",
            60_000,
            json!({"workflow_id": "wf-x", "status": "not_done"}),
            WFX,
        ),
        at(
            4,
            "WORKFLOW.RUN.RESUMED",
            100_000,
            json!({"workflow_id": "wf-x", "resumed_by": "local-uid:501"}),
            WFX,
        ),
        turn_at(5, 150_000, 50_000, "wf-x", WFX),
        at(
            6,
            "WORKFLOW.RUN.COMPLETED",
            200_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
        // A turn after the end is not the run's.
        turn_at(7, 260_000, 20_000, "wf-x", WFX),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!((t.status.as_str(), t.wall_ms), ("completed", 200_000));
    assert_adds_up(&t);
    let pause = t.delays.iter().find(|d| d.kind == "paused").unwrap();
    assert_eq!((pause.started_at_ms, pause.ms), (unix_ms(60_000), 40_000));
    assert_eq!(pause.cause, "not_done until resumed");
    assert_eq!(pause.answered_by.as_deref(), Some("person"));
    assert_eq!((t.person.pauses, t.person.pause_ms), (1, 40_000));
    assert_eq!(t.buckets.person_ms, 40_000);
    // The turns table and the buckets agree: both turns, not the one after the end.
    assert_eq!(t.turns.len(), 2);
    assert_eq!(t.buckets.agent_ms, 90_000);
    // Resumed by the Orchestrator: listed, but not a wait on the person.
    let mut by_orc = events.clone();
    by_orc[3] = at(
        4,
        "WORKFLOW.RUN.RESUMED",
        100_000,
        json!({"workflow_id": "wf-x", "resumed_by": "orc:default"}),
        WFX,
    );
    let t = build("wf-x", &by_orc).unwrap();
    let pause = t.delays.iter().find(|d| d.kind == "paused").unwrap();
    assert_eq!(pause.answered_by.as_deref(), Some("orchestrator"));
    assert_eq!(t.buckets.person_ms, 0);
    assert_adds_up(&t);
    // A run ended and resumed with no end since is still running.
    let running = &events[..5];
    let t = build("wf-x", running).unwrap();
    assert_eq!(t.status, "running");
}

#[test]
fn only_the_run_s_own_project_s_chat_turns_count() {
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        turn_at(2, 20_000, 10_000, "orc-default", &[("projectId", "p1")]),
        turn_at(
            3,
            30_000,
            10_000,
            "orc-otherproject",
            &[("projectId", "p2")],
        ),
        at(
            4,
            "PROVIDER_RUN.TURN.STREAMED",
            25_000,
            json!({"workflowId": "orc-otherproject", "turnId": "L3",
                   "event": {"type": "tool_call_started", "call_id": "c1"}}),
            &[("workflowId", "orc-otherproject")],
        ),
        at(
            5,
            "PROVIDER_RUN.TURN.STREAMED",
            28_000,
            json!({"workflowId": "orc-otherproject", "turnId": "L3",
                   "event": {"type": "tool_call_completed", "call_id": "c1"}}),
            &[("workflowId", "orc-otherproject")],
        ),
        at(
            6,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.turns.len(), 1);
    assert_eq!(t.turns[0].agent.as_deref(), Some("orchestrator"));
    assert_eq!(t.buckets.tools_ms, 0);
    assert_eq!(t.buckets.agent_ms, 10_000);
    let note = t
        .notes
        .iter()
        .find(|n| n.code == "chat_turns_in_window")
        .unwrap();
    assert!(note.detail.starts_with("1 Orchestrator chat turn(s)"));
    assert_adds_up(&t);
}

/// A chat message in thread `orc` of project p1, `ms` after 10:00:00.
fn msg(seq: u64, ms: i64, id: &str, orc: &str) -> StoredEvent {
    at(
        seq,
        "ORC.MESSAGE.SUBMITTED",
        ms,
        json!({"messageId": id}),
        &[("orcId", orc), ("projectId", "p1")],
    )
}

/// `workflow.start` for `wf` at `ms`, naming a message or a card's proposal.
fn started(seq: u64, ms: i64, wf: &str, by: (&str, &str)) -> StoredEvent {
    at(
        seq,
        "ORC.TOOL.COMPLETED",
        ms,
        json!({"tool": "workflow.start", "workflowId": wf, by.0: by.1}),
        &[("projectId", "p1")],
    )
}

/// The "Start the work?" card in thread `orc`, asked for message `id`.
fn card(seq: u64, ms: i64, id: Option<&str>, proposal: &str, orc: &str) -> StoredEvent {
    at(
        seq,
        "ORC.TOOL.APPROVAL_REQUIRED",
        ms,
        json!({"messageId": id, "proposalId": proposal, "flowKind": "issue"}),
        &[("orcId", orc), ("projectId", "p1")],
    )
}

/// wf-x's start at `start` and its end at `end`.
fn run_x(seq: u64, start: i64, end: i64) -> [StoredEvent; 2] {
    [
        at(
            seq,
            "WORKFLOW.RUN.STARTED",
            start,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        at(
            seq + 50,
            "WORKFLOW.RUN.COMPLETED",
            end,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ]
}

/// The person waits as (kind, cause, from, to), in ms from the run's start.
fn person_waits(t: &RunTiming) -> Vec<(&'static str, String, i64, i64)> {
    t.delays
        .iter()
        .filter(|d| d.answered_by.as_deref() == Some("person"))
        .map(|d| {
            let from = d.started_at_ms - t.started_at_ms;
            (d.kind, d.cause.clone(), from, from + d.ms)
        })
        .collect()
}

#[test]
fn a_carded_start_walks_back_its_thread_and_each_reply_waits_from_the_last_turn() {
    let chat = &[("projectId", "p1")];
    let mut events = vec![
        // An earlier request in the same thread, closed by the start it asked for.
        msg(1, 0, "m0", "orc-1"),
        started(2, 5_000, "wf-old", ("messageId", "m0")),
        msg(3, 10_000, "m1", "orc-1"),
        turn_at(4, 20_000, 10_000, "orc-default", chat),
        // A start asked from another thread (through its card) does not close this one.
        msg(5, 22_000, "o1", "orc-2"),
        card(6, 24_000, Some("o1"), "p-o", "orc-2"),
        started(7, 26_000, "wf-other", ("proposalId", "p-o")),
        // The person replies at 40 s, then again at 50 s with no turn between: one wait only.
        msg(8, 40_000, "m2", "orc-1"),
        msg(9, 50_000, "m3", "orc-1"),
        card(10, 55_000, Some("m3"), "p-1", "orc-1"),
        // After the message that asked: not a reply, though a turn ended before it.
        turn_at(11, 58_000, 2_000, "orc-default", chat),
        msg(12, 62_000, "m4", "orc-1"),
        // The click: the start names the card's proposal, not a message.
        started(14, 70_000, "wf-x", ("proposalId", "p-1")),
    ];
    events.extend(run_x(13, 70_000, 100_000));
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.start_source, "request_message");
    assert_eq!(t.wall_ms, 90_000);
    assert_eq!(
        person_waits(&t),
        [
            ("reply", "request thread".to_owned(), 10_000, 30_000),
            ("card", "start: issue".to_owned(), 45_000, 60_000),
        ]
    );
    assert_eq!((t.person.replies, t.person.reply_ms), (1, 20_000));
    assert_eq!((t.person.cards, t.person.card_ms), (1, 15_000));
    assert_eq!(t.buckets.person_ms, 35_000);
    assert_eq!(t.buckets.agent_ms, 10_000);
}

#[test]
fn an_earlier_start_closes_its_thread_by_its_own_or_its_card_s_tag_when_its_message_is_gone() {
    let chat = &[("projectId", "p1")];
    // The earlier start's message ("gone") isn't stored: only a tag says which thread asked.
    let by_card = vec![
        card(2, 4_000, Some("gone"), "p-old", "orc-1"),
        started(3, 5_000, "wf-old", ("proposalId", "p-old")),
    ];
    let by_own_tag = vec![at(
        3,
        "ORC.TOOL.COMPLETED",
        5_000,
        json!({"tool": "workflow.start", "workflowId": "wf-old", "messageId": "gone"}),
        &[("orcId", "orc-1"), ("projectId", "p1")],
    )];
    for (case, earlier) in [("card", by_card), ("own tag", by_own_tag)] {
        let mut events = vec![msg(1, 0, "m0", "orc-1")];
        events.extend(earlier);
        events.extend([
            msg(4, 10_000, "m1", "orc-1"),
            turn_at(5, 20_000, 10_000, "orc-default", chat),
            started(7, 30_000, "wf-x", ("messageId", "m1")),
        ]);
        events.extend(run_x(6, 30_000, 40_000));
        let t = build("wf-x", &events).unwrap();
        assert_adds_up(&t);
        // The request starts at m1, not at the earlier request's m0.
        assert_eq!(t.wall_ms, 30_000, "{case}");
        assert!(person_waits(&t).is_empty(), "{case}");
    }
}

#[test]
fn a_reply_the_moment_a_turn_ends_is_not_a_wait() {
    let chat = &[("projectId", "p1")];
    let mut events = vec![
        msg(1, 0, "m1", "orc-1"),
        turn_at(2, 5_000, 5_000, "orc-default", chat),
        msg(3, 5_000, "m2", "orc-1"),
        started(5, 10_000, "wf-x", ("messageId", "m2")),
    ];
    events.extend(run_x(4, 10_000, 20_000));
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert!(person_waits(&t).is_empty());
    assert_eq!(t.person.replies, 0);
}

#[test]
fn a_reply_while_a_turn_runs_is_not_a_wait() {
    let chat = &[("projectId", "p1")];
    let mut events = vec![
        msg(1, 0, "m1", "orc-1"),
        turn_at(2, 3_000, 2_000, "orc-default", chat),
        // Sent at 6 s, while the turn from 4 s to 10 s still runs.
        msg(3, 6_000, "m2", "orc-1"),
        turn_at(4, 10_000, 6_000, "orc-default", chat),
        started(6, 15_000, "wf-x", ("messageId", "m2")),
    ];
    events.extend(run_x(5, 15_000, 30_000));
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.wall_ms, 30_000);
    assert!(person_waits(&t).is_empty());
    assert_eq!(t.person.replies, 0);
    assert_eq!(t.buckets.agent_ms, 8_000);
}

#[test]
fn a_card_whose_message_is_not_stored_still_waits_on_the_person() {
    let mut events = vec![
        card(1, 5_000, Some("gone"), "p-1", "orc-1"),
        started(3, 20_000, "wf-x", ("proposalId", "p-1")),
    ];
    events.extend(run_x(2, 20_000, 40_000));
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    // The run starts at the card, the earliest sign of the request.
    assert_eq!(t.start_source, "start_card");
    assert_eq!(t.wall_ms, 35_000);
    assert_eq!(
        person_waits(&t),
        [("card", "start: issue".to_owned(), 0, 15_000)]
    );
    assert_eq!(t.buckets.person_ms, 15_000);
}

#[test]
fn a_very_long_run_s_reply_stays_under_the_frame_limit() {
    let mut events = vec![at(
        1,
        "WORKFLOW.RUN.STARTED",
        0,
        json!({"workflow_id": "wf-x"}),
        WFX,
    )];
    let mut seq = 2;
    for i in 0..5_000i64 {
        let end = (i + 1) * 60_000;
        events.push(turn_at(seq, end - 20_000, 30_000, "wf-x", WFX));
        seq += 1;
        // An approval each turn, and a coding step each turn.
        for (j, (escalate, decider)) in [(true, "rules"), (false, "local-uid:501")]
            .into_iter()
            .enumerate()
        {
            events.push(at(
                seq,
                "DECISION.AUDIT.MADE",
                end - 15_000 + j as i64 * 5_000,
                json!({"runId": "wf-x", "decisionKind": "tool_approval",
                       "actionId": format!("shell.run.{i}"), "escalate": escalate,
                       "decider": decider, "reason": "level 85 exceeds dial 75"}),
                WFX,
            ));
            seq += 1;
        }
    }
    let end = 5_000 * 60_000 + 1_000;
    events.push(at(
        seq,
        "WORKFLOW.RUN.COMPLETED",
        end,
        json!({"workflow_id": "wf-x", "status": "completed"}),
        WFX,
    ));
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.person.tool_approvals, 5_000);
    assert_eq!(t.turns.len(), MAX_ROWS);
    assert_eq!(t.truncated.turns, 5_000 - MAX_ROWS as u32);
    assert!(t.truncated.delays > 0 && t.truncated.answers > 0);
    assert!(t.notes.iter().any(|n| n.code == "truncated"));
    let bytes = serde_json::to_vec(&t).unwrap().len();
    assert!(bytes < tamma_core::MAX_FRAME_BYTES / 2, "{bytes} bytes");
}

#[test]
fn the_actual_model_comes_only_from_a_reported_source() {
    let base = |seq: u64, source: Option<&str>| {
        let mut payload = json!({"agent_id": "wf-x", "turn_id": format!("t{seq}"),
            "at_ms": unix_ms(10_000 * seq as i64), "duration_ms": 5_000, "role": "implementer",
            "model": "model-m"});
        if let Some(s) = source {
            payload["model_source"] = json!(s);
        }
        at(seq, "COST.TURN.RECORDED", 10_000 * seq as i64, payload, WFX)
    };
    // (source, requested, actual)
    let cases: [(Option<&str>, Option<&str>, Option<&str>); 6] = [
        (Some("reported"), None, Some("model-m")),
        (Some("selected"), Some("model-m"), None),
        (Some("account_default"), None, None),
        (Some("catalog"), None, None),
        (Some("unresolved"), None, None),
        (None, None, None),
    ];
    for (source, requested, actual) in cases {
        let events = vec![
            at(
                1,
                "WORKFLOW.RUN.STARTED",
                0,
                json!({"workflow_id": "wf-x"}),
                WFX,
            ),
            base(2, source),
            at(
                3,
                "WORKFLOW.RUN.COMPLETED",
                60_000,
                json!({"workflow_id": "wf-x", "status": "completed"}),
                WFX,
            ),
        ];
        let t = build("wf-x", &events).unwrap();
        let x = &t.turns[0];
        assert_eq!(x.model_source.as_deref(), source);
        assert_eq!(x.requested_model.as_deref(), requested, "{source:?}");
        assert_eq!(x.actual_model.as_deref(), actual, "{source:?}");
    }
    // The provider run's `actualModel` is the same resolved model whatever its source: an
    // unresolved turn stays unknown even with one, and the request is never copied from it.
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        at(
            2,
            "PROVIDER_RUN.FINISH.SUCCEEDED",
            19_000,
            json!({"attemptId": "t3", "workflowId": "wf-x", "actualModel": "model-real"}),
            WFX,
        ),
        base(3, Some("unresolved")),
        at(
            4,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.turns[0].actual_model, None);
    assert_eq!(t.turns[0].requested_model, None);
    assert_eq!(t.turns[0].model_source.as_deref(), Some("unresolved"));
}

#[test]
fn a_failed_start_names_its_code_never_its_free_text() {
    let mut events = vec![
        at(
            1,
            "ORC.MESSAGE.SUBMITTED",
            0,
            json!({"messageId": "m1"}),
            &[("projectId", "p1")],
        ),
        at(
            2,
            "ORC.TOOL.FAILED",
            5_000,
            json!({"messageId": "m1", "tool": "workflow.start", "code": "invalid_params <b>",
                   "reason": "secret text from the model"}),
            &[("projectId", "p1")],
        ),
        turn_at(3, 15_000, 8_000, "orc-default", &[("projectId", "p1")]),
        at(
            4,
            "ORC.TOOL.COMPLETED",
            16_000,
            json!({"messageId": "m1", "tool": "workflow.start", "workflowId": "wf-x"}),
            &[("projectId", "p1")],
        ),
        at(
            5,
            "WORKFLOW.RUN.STARTED",
            17_000,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        at(
            6,
            "WORKFLOW.RUN.COMPLETED",
            30_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    let json = serde_json::to_string(&t).unwrap();
    assert!(!json.contains("secret text"));
    let retry = t.delays.iter().find(|d| d.kind == "retry").unwrap();
    assert_eq!(retry.cause, "workflow.start failed: invalid_paramsb");
    // No code: the failure alone.
    events[1].payload.as_object_mut().unwrap().remove("code");
    let t = build("wf-x", &events).unwrap();
    let retry = t.delays.iter().find(|d| d.kind == "retry").unwrap();
    assert_eq!(retry.cause, "workflow.start failed");
}

#[test]
fn a_stage_with_two_coding_runs_still_adds_up() {
    let dev = |seq, ty: &str, ms, run: &str, stage: Option<&str>| {
        let mut p = json!({"runId": run, "workId": "wf-x"});
        if let Some(s) = stage {
            p["stage"] = json!(s);
        }
        at(seq, ty, ms, p, WFX)
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        dev(2, "DEVRUN.RUN.STARTED", 5_000, "d1", None),
        dev(3, "DEVRUN.RUN.STEPPED", 10_000, "d1", Some("red")),
        dev(4, "DEVRUN.RUN.COMPLETED", 20_000, "d1", None),
        dev(5, "DEVRUN.RUN.STARTED", 25_000, "d2", None),
        dev(6, "DEVRUN.RUN.STEPPED", 30_000, "d2", Some("green")),
        dev(7, "DEVRUN.RUN.COMPLETED", 50_000, "d2", None),
        at(
            8,
            "WORKFLOW.STAGE.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "stage_id": "implement"}),
            WFX,
        ),
        at(
            9,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    let steps: Vec<(&str, i64)> = t.phases[0]
        .steps
        .iter()
        .map(|s| (s.id.as_str(), s.wall_ms))
        .collect();
    assert_eq!(
        steps,
        [
            ("before_steps", 10_000),
            ("red", 10_000),
            ("between_runs", 10_000),
            ("green", 20_000),
            ("after_steps", 10_000),
        ]
    );
}

#[test]
fn each_turn_s_tools_come_from_its_act_events_or_else_its_stream_and_an_open_call_is_noted() {
    let streamed = |seq, ms, turn: &str, kind: &str, call: &str| {
        at(
            seq,
            "PROVIDER_RUN.TURN.STREAMED",
            ms,
            json!({"workflowId": "wf-x", "turnId": turn,
                   "event": {"type": kind, "call_id": call}}),
            WFX,
        )
    };
    let act = |seq, ms, ty: &str, turn: &str, call: &str| {
        at(
            seq,
            ty,
            ms,
            json!({"workflowId": "wf-x", "turnId": turn, "toolCallId": call}),
            WFX,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        // Turn A: act events (5 s) and its stream of the same call, which says 7 s: the act
        // events time it, the stream is not added.
        act(2, 5_000, "ACT.TOOL.STARTED", "A", "c1"),
        streamed(3, 5_000, "A", "tool_call_started", "c1"),
        act(4, 10_000, "ACT.TOOL.COMPLETED", "A", "c1"),
        streamed(5, 12_000, "A", "tool_call_completed", "c1"),
        // Turn B: its stream only, 4 s, and a call that never completed.
        streamed(6, 30_000, "B", "tool_call_started", "c1"),
        streamed(7, 34_000, "B", "tool_call_completed", "c1"),
        streamed(8, 36_000, "B", "tool_call_started", "c2"),
        turn_at(9, 20_000, 20_000, "wf-x", WFX),
        turn_at(10, 40_000, 15_000, "wf-x", WFX),
        at(
            11,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.buckets.tools_ms, 9_000);
    let note = t
        .notes
        .iter()
        .find(|n| n.code == "unpaired_tool_call")
        .unwrap();
    assert!(note.detail.starts_with("1 tool call(s)"));
}

#[test]
fn a_rules_audit_does_not_answer_the_person_s_pending_ask() {
    let audit = |seq, ms, escalate: bool, decider: &str| {
        at(
            seq,
            "DECISION.AUDIT.MADE",
            ms,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": "shell.run",
                   "escalate": escalate, "decider": decider, "choice": "allow_once",
                   "reason": "level 85 exceeds dial 75"}),
            WFX,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        audit(2, 10_000, true, "rules"),
        // Another call of the same action, allowed by the rules while the person thinks.
        audit(3, 15_000, false, "rules"),
        audit(4, 40_000, false, "local-uid:501"),
        at(
            5,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.person.tool_approvals, 1);
    assert_eq!(t.person.tool_approval_ms, 30_000);
    assert_eq!(t.phases[0].auto_allowed_tool_calls, 1);
}

/// Every random mix of the model's events still adds up: the buckets to the wall time, and each
/// phase's buckets and steps to the phase.
#[test]
fn random_event_soups_always_add_up() {
    // A small fixed-seed generator: the same soups every run.
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    const KINDS: &[&str] = &[
        "turn",
        "WORKFLOW.STAGE.STARTED",
        "WORKFLOW.STAGE.COMPLETED",
        "DEVRUN.RUN.STEPPED",
        "DEVRUN.RUN.COMPLETED",
        "audit_ask",
        "audit_answer",
        "WORKFLOW.BOOKMARK.OPENED",
        "WORKFLOW.BOOKMARK.CONSUMED",
        "WORKFLOW.LIFECYCLE.REPAIR_REQUESTED",
        "WORKFLOW.LIFECYCLE.REPAIR_ENDED",
        "tool_start",
        "tool_end",
        "WORKFLOW.RUN.NOT_DONE",
        "WORKFLOW.RUN.RESUMED",
        "DOCUMENT.PRODUCE.RECORDED",
    ];
    for _ in 0..400 {
        let mut events = vec![
            at(
                1,
                "WORKFLOW.RUN.STARTED",
                0,
                json!({"workflow_id": "wf-x"}),
                WFX,
            ),
            at(
                2,
                "DEVRUN.RUN.STARTED",
                0,
                json!({"runId": "d1", "workId": "wf-x"}),
                WFX,
            ),
        ];
        let mut ms = 0i64;
        let n = 5 + next(40);
        for seq in 3..3 + n {
            ms += next(20_000) as i64;
            let stage = ["plan", "implement", "review"][next(3) as usize];
            let id = format!("k{}", next(4));
            let kind = KINDS[next(KINDS.len() as u64) as usize];
            let e = match kind {
                "turn" => turn_at(seq, ms, next(30_000) as i64, "wf-x", WFX),
                "audit_ask" | "audit_answer" => at(
                    seq,
                    "DECISION.AUDIT.MADE",
                    ms,
                    json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": id,
                           "escalate": kind == "audit_ask", "decider": "local-uid:501"}),
                    WFX,
                ),
                "tool_start" | "tool_end" => at(
                    seq,
                    if kind == "tool_start" {
                        "ACT.TOOL.STARTED"
                    } else {
                        "ACT.TOOL.COMPLETED"
                    },
                    ms,
                    json!({"workflowId": "wf-x", "turnId": "T", "toolCallId": id}),
                    WFX,
                ),
                ty => at(
                    seq,
                    ty,
                    ms,
                    json!({"workflow_id": "wf-x", "stage_id": stage, "runId": "d1",
                           "stage": stage, "bookmark_id": id, "round": 1,
                           "violation_codes": ["X"], "resumed_by": "local-uid:501"}),
                    WFX,
                ),
            };
            events.push(e);
        }
        if next(2) == 0 {
            events.push(at(
                3 + n,
                "WORKFLOW.RUN.COMPLETED",
                ms + next(10_000) as i64,
                json!({"workflow_id": "wf-x", "status": "completed"}),
                WFX,
            ));
        }
        let t = build("wf-x", &events).unwrap();
        assert_adds_up(&t);
        assert!(t.buckets.unexplained_ms >= 0);
    }
}

#[test]
fn without_streamed_asks_audits_pair_on_request_id_across_action_ids() {
    let audit = |seq, ms, escalate: bool, action: &str, decider: &str| {
        at(
            seq,
            "DECISION.AUDIT.MADE",
            ms,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": action,
                   "requestId": "r1", "escalate": escalate, "decider": decider,
                   "choice": "allow_once", "reason": "always_human"}),
            WFX,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        // Asked as one action, answered under another: the request id pairs them.
        audit(2, 10_000, true, "shell.run.unsandboxed", "rules"),
        audit(3, 40_000, false, "fs.read.outside", "local-uid:501"),
        at(
            4,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.person.tool_approvals, 1);
    assert_eq!(t.person.tool_approval_ms, 30_000);
    let d = t.delays.iter().find(|d| d.kind == "tool_approval").unwrap();
    assert_eq!(d.cause, "shell.run.unsandboxed: always_human");
    assert!(!t.notes.iter().any(|n| n.code == "unpaired_wait"));
}

#[test]
fn a_streamed_ask_takes_its_name_from_the_audit_made_with_it_only() {
    let streamed = |seq, ms, kind: &str, id: &str| {
        at(
            seq,
            "PROVIDER_RUN.TURN.STREAMED",
            ms,
            json!({"workflowId": "wf-x", "turnId": "L1",
                   "event": {"type": kind, "request_id": id, "tool_name": "Bash",
                             "cause": "operator"}}),
            WFX,
        )
    };
    let escalated = |seq, ms, action: &str| {
        at(
            seq,
            "DECISION.AUDIT.MADE",
            ms,
            json!({"runId": "wf-x", "decisionKind": "tool_approval", "actionId": action,
                   "escalate": true, "reason": "asked"}),
            WFX,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        // Within the window (1 s): named by its audit.
        streamed(2, 10_000, "approval_requested", "a"),
        escalated(3, 11_000, "fs.write"),
        streamed(4, 20_000, "approval_resolved", "a"),
        // Outside it (3 s): named by the tool alone.
        streamed(5, 30_000, "approval_requested", "b"),
        escalated(6, 33_000, "shell.run"),
        streamed(7, 40_000, "approval_resolved", "b"),
        at(
            8,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    let causes: Vec<&str> = t
        .delays
        .iter()
        .filter(|d| d.kind == "tool_approval")
        .map(|d| d.cause.as_str())
        .collect();
    assert_eq!(causes, ["fs.write: asked", "Bash: asked"]);
    assert_eq!(t.person.tool_approval_ms, 20_000);
}

#[test]
fn a_phase_with_many_steps_keeps_its_longest_and_counts_the_rest() {
    let mut events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        at(
            2,
            "DEVRUN.RUN.STARTED",
            0,
            json!({"runId": "d1", "workId": "wf-x"}),
            WFX,
        ),
    ];
    let steps = MAX_STEPS as u64 + 25;
    for i in 0..steps {
        events.push(at(
            3 + i,
            "DEVRUN.RUN.STEPPED",
            1_000 + i as i64 * 1_000 + (i % 7) as i64 * 100,
            json!({"runId": "d1", "stage": format!("s{i}")}),
            WFX,
        ));
    }
    events.push(at(
        3 + steps,
        "WORKFLOW.RUN.COMPLETED",
        (steps as i64 + 2) * 1_000,
        json!({"workflow_id": "wf-x", "status": "completed"}),
        WFX,
    ));
    let t = build("wf-x", &events).unwrap();
    let phase = &t.phases[0];
    assert_eq!(phase.steps.len(), MAX_STEPS);
    // The before_steps span is one more step than the markers.
    assert_eq!(t.truncated.steps as usize, steps as usize + 1 - MAX_STEPS);
    assert!(phase
        .steps
        .windows(2)
        .all(|w| w[0].started_at_ms <= w[1].started_at_ms));
    assert!(t.notes.iter().any(|n| n.code == "truncated"));
    assert_eq!(t.buckets.total(), t.wall_ms);
}

/// The same recorded run as if its two asks had been unclear: the Orchestrator's model allowed
/// the first, and timed out on the second, which the person then answered as recorded. The
/// model's allowance counts as its own decision, never a wait on the person; the time each ask
/// waited on the model is kept apart from the rules' own decisions, whatever it answered.
#[test]
fn the_llm_path_s_delay_is_recorded_apart_from_the_rules() {
    let mut events: Vec<Value> = serde_json::from_str(GRIDCALC_46).unwrap();
    let audit = |e: &Value| e["type"] == "DECISION.AUDIT.MADE";
    let asked: Vec<String> = events
        .iter()
        .filter(|e| {
            audit(e)
                && e["payload"]["actionId"] == "shell.run.local"
                && e["payload"]["escalate"] == true
        })
        .map(|e| e["seq"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(asked, ["767", "775"]);
    // The first ask's card, its answer and the person's audit are gone: the model allowed it.
    let first_card = ["768", "771"];
    let first_answer = events
        .iter()
        .filter(|e| {
            audit(e)
                && e["payload"]["actionId"] == "shell.run.local"
                && e["payload"]["decider"] == "user"
        })
        .map(|e| e["seq"].as_str().unwrap().to_owned())
        .next()
        .unwrap();
    events.retain(|e| {
        let seq = e["seq"].as_str().unwrap();
        !first_card.contains(&seq) && seq != first_answer
    });
    for e in events.iter_mut() {
        let seq = e["seq"].as_str().unwrap().to_owned();
        let p = e["payload"].as_object_mut().unwrap();
        if seq == asked[0] {
            p.insert("escalate".into(), json!(false));
            p.insert("decider".into(), json!("llm_judged"));
            p.insert("choice".into(), json!("allow_once"));
            p.insert("reasonCode".into(), json!("llm_judged_allowed"));
            p.insert(
                "routing".into(),
                json!({"to": "orchestrator", "rule": "unclear", "guard": "exceeds_dial",
                       "answer": "judged",
                       "judge": {"outcome": "allowed", "model": "m", "delayMs": 1_200}}),
            );
        } else if seq == asked[1] {
            p.insert(
                "routing".into(),
                json!({"to": "person", "rule": "unclear", "guard": "exceeds_dial",
                       "judge": {"outcome": "timed_out", "delayMs": 20_000}}),
            );
        }
    }
    let events: Vec<StoredEvent> = serde_json::from_value(Value::Array(events)).unwrap();
    let t = build(GRIDCALC_46_WF, &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.person.tool_approvals, 10);
    let judged: u32 = t.phases.iter().map(|p| p.llm_judged_tool_calls).sum();
    assert_eq!(judged, 1);
    let waited: u64 = t.phases.iter().map(|p| p.llm_judge_ms).sum();
    assert_eq!(waited, 21_200);
    let by_rules: u32 = t
        .phases
        .iter()
        .map(|p| p.orchestrator_answered_tool_calls)
        .sum();
    assert_eq!(by_rules, 0);
    // As recorded, nothing waited on the model.
    let recorded: Vec<StoredEvent> = serde_json::from_str(GRIDCALC_46).unwrap();
    let before = build(GRIDCALC_46_WF, &recorded).unwrap();
    assert!(before
        .phases
        .iter()
        .all(|p| p.llm_judge_ms == 0 && p.llm_judged_tool_calls == 0));
}

#[test]
fn an_orchestrators_reading_after_a_switch_shows_as_tamma_time() {
    use tamma_workflows::orc::subthreads::CONTEXT_READ;
    // The daemon reads only these types from the store.
    assert!(TYPES.contains(&CONTEXT_READ));
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        turn(2, 10, 10, "t1"),
        ev(
            3,
            CONTEXT_READ,
            40,
            json!({"workflowId": "wf-x", "item": "sub_agents"}),
        ),
        turn(4, 60, 10, "t2"),
    ];
    let t = build("wf-x", &events).unwrap();
    let line = t.delays.iter().find(|d| d.kind == "tamma").unwrap();
    assert_eq!((line.ms, line.cause.as_str()), (30_000, CONTEXT_READ));
}

#[test]
fn a_turn_names_the_cli_its_session_start_recorded_and_an_older_turn_has_none() {
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        ev(
            2,
            "ACT.SESSION.STARTED",
            1,
            json!({"workflowId": "wf-x", "turnId": "t1", "toolCallId": null,
                   "harnessSessionId": "s-1",
                   "cli": {"kind": "program", "name": "claude", "version": "2.1.337",
                           "path": "~/.local/bin/claude"}}),
        ),
        turn(3, 10, 9, "t1"),
        ev(
            7,
            "ACT.SESSION.STARTED",
            12,
            json!({"workflowId": "wf-x", "turnId": "t3", "toolCallId": null,
                   "harnessSessionId": "s-3", "cli": {"kind": "none"}}),
        ),
        turn(8, 14, 1, "t3"),
        // Recorded before session starts named their CLI.
        ev(
            4,
            "ACT.SESSION.STARTED",
            11,
            json!({"workflowId": "wf-x", "turnId": "t2", "toolCallId": null,
                   "harnessSessionId": "s-2"}),
        ),
        turn(5, 20, 9, "t2"),
        ev(
            6,
            "WORKFLOW.RUN.COMPLETED",
            20,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    let cli = |id: &str| {
        t.turns
            .iter()
            .find(|t| t.turn_id == id)
            .unwrap()
            .cli
            .clone()
    };
    assert_eq!(
        cli("t1"),
        Some(TurnCli {
            kind: Some("program".into()),
            name: Some("claude".into()),
            version: Some("2.1.337".into()),
            path: Some("~/.local/bin/claude".into()),
        })
    );
    // An account that runs no CLI says so; an older turn has nothing on record.
    assert_eq!(
        cli("t3"),
        Some(TurnCli {
            kind: Some("none".into()),
            name: None,
            version: None,
            path: None,
        })
    );
    assert_eq!(cli("t2"), None);
    // The fixture recorded before the field: every turn loads, with no CLI.
    let t = gridcalc();
    assert!(!t.turns.is_empty());
    assert!(t.turns.iter().all(|turn| turn.cli.is_none()));
}

/// Each run of the tests with one asked exact string changed is listed with what it cost, and
/// another run's mutations are not.
#[test]
fn each_exact_string_mutation_run_is_listed_with_its_cost() {
    let mutated = |seq, wf: &str, point: &str, caught: bool, ms: u64| {
        at(
            seq,
            "WORKFLOW.EXACT_STRING.MUTATED",
            30_000,
            json!({"workflow_id": wf, "origin": "ASK-28", "occurrence": 1, "point": point,
                   "caught": caught, "failed_tests": u64::from(caught), "duration_ms": ms}),
            &[("workflowId", wf)],
        )
    };
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        mutated(2, "wf-x", "first", true, 4_000),
        mutated(3, "wf-x", "last", false, 3_500),
        mutated(4, "wf-other", "inner", true, 9_000),
        ev(
            5,
            "WORKFLOW.RUN.COMPLETED",
            60,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(
        t.mutations,
        [
            Mutation {
                recorded_at_ms: t.started_at_ms + 30_000,
                origin: "ASK-28".into(),
                occurrence: 1,
                point: "first".into(),
                caught: true,
                failed_tests: 1,
                ms: 4_000,
            },
            Mutation {
                recorded_at_ms: t.started_at_ms + 30_000,
                origin: "ASK-28".into(),
                occurrence: 1,
                point: "last".into(),
                caught: false,
                failed_tests: 0,
                ms: 3_500,
            },
        ]
    );
    assert_eq!(t.buckets.total(), t.wall_ms);
    assert_eq!(t.truncated.mutations, 0);
}

/// A workflow step's agent never sleeps (supervisor's ruling): it waits in the foreground on a
/// command's exit, and every second of that wait counts against the run's time. A refused
/// wake-up (`schedule.create`, refused by rule) is no wait on the person, and a step turn's
/// own idle model time and a gap before the next turn are never dropped from the wall time.
#[test]
fn a_step_s_waits_count_against_the_run_s_time() {
    let act = |seq, ms, ty: &str, call: &str| {
        at(
            seq,
            ty,
            ms,
            json!({"workflowId": "wf-x", "turnId": "t7", "toolCallId": call}),
            WFX,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        // 10 s: the agent asks to sleep; the rules refuse it at once, no person asked.
        act(2, 10_000, "ACT.TOOL.STARTED", "wake"),
        at(
            3,
            "DECISION.AUDIT.MADE",
            10_000,
            json!({"runId": "wf-x", "decisionKind": "tool_approval",
                   "actionId": "schedule.create", "decider": "rules", "outcome": "refuse",
                   "escalate": false, "reasonCode": "policy_disabled"}),
            WFX,
        ),
        act(4, 10_000, "ACT.TOOL.COMPLETED", "wake"),
        // 20 s to 320 s: it waits in the foreground on the command's exit.
        act(5, 20_000, "ACT.TOOL.STARTED", "fg"),
        act(6, 320_000, "ACT.TOOL.COMPLETED", "fg"),
        // The step's turn: 5 s to 400 s.
        turn_at(7, 400_000, 395_000, "wf-x", WFX),
        // Nothing from 400 s to 1000 s, then a second turn of 60 s.
        turn_at(8, 1_060_000, 60_000, "wf-x", WFX),
        at(
            9,
            "WORKFLOW.RUN.COMPLETED",
            1_100_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_adds_up(&t);
    assert_eq!(t.wall_ms, 1_100_000);
    // The foreground wait is tool time, the rest of each turn agent time: both in the run's.
    assert_eq!(t.buckets.tools_ms, 300_000);
    assert_eq!(t.buckets.agent_ms, 395_000 - 300_000 + 60_000);
    // The refused wake-up asked no one.
    assert_eq!(t.buckets.person_ms, 0);
    assert_eq!(t.person.tool_approvals, 0);
    // The gap with no event is counted and named, never dropped.
    let line = t
        .delays
        .iter()
        .find(|d| d.kind == "unexplained" && d.ms == 600_000)
        .unwrap_or_else(|| panic!("{:?}", t.delays));
    assert_eq!(line.cause, "no_event");
    assert_eq!(
        t.buckets.agent_ms + t.buckets.tools_ms + t.buckets.tamma_ms + t.buckets.unexplained_ms,
        t.wall_ms
    );
}

#[test]
fn a_requirements_write_sent_back_is_a_repair_with_its_code() {
    let write = |seq: u64, end: u32, dur: u32, step: &str| {
        let mut t = turn(seq, end, dur, &format!("t-{step}"));
        t.payload["step_id"] = json!(step);
        t.payload["role"] = json!("product_owner");
        t
    };
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        ev(
            2,
            "REQUIREMENTS.RUN.STARTED",
            1,
            json!({"workId": "wf-x", "runId": "req-1", "stage": "write"}),
        ),
        ev(
            3,
            "REQUIREMENTS.RUN.STEPPED",
            1,
            json!({"workId": "wf-x", "runId": "req-1", "stage": "write", "stepSeq": 1}),
        ),
        write(4, 20, 19, "write-1"),
        ev(
            5,
            "REQUIREMENTS.RUN.STEPPED",
            20,
            json!({"workId": "wf-x", "runId": "req-1", "stage": "write", "stepSeq": 2,
                   "sentBack": "asked_items"}),
        ),
        write(6, 35, 15, "write-2"),
        ev(
            7,
            "WORKFLOW.RUN.COMPLETED",
            40,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    assert_eq!(t.buckets.total(), t.wall_ms);
    let first = t
        .turns
        .iter()
        .find(|x| x.step.as_deref() == Some("write-1"))
        .unwrap();
    assert_eq!(first.repair, None);
    let again = t
        .turns
        .iter()
        .find(|x| x.step.as_deref() == Some("write-2"))
        .unwrap();
    assert_eq!(
        again.repair.as_deref(),
        Some("requirements sent back: asked_items")
    );
    assert_eq!(t.buckets.repair_ms, 15_000);
    let delay = t.delays.iter().find(|d| d.kind == "repair").unwrap();
    assert_eq!(delay.cause, "requirements sent back: asked_items");
}

#[test]
fn retries_join_by_live_turn_id_and_never_steal_the_next_steps_inputs() {
    let ts = |ms_offset: i64| -> (i64, String) {
        let base_ms = parse_ms("2026-12-06T10:00:00.000Z").unwrap();
        let secs = ms_offset / 1000;
        let rem = ms_offset % 1000;
        (
            base_ms + ms_offset,
            format!("2026-12-06T10:00:{secs:02}.{rem:03}Z"),
        )
    };
    let cost_ev = |seq,
                   offset_ms: i64,
                   dur_ms: i64,
                   tid: &str,
                   role: &str,
                   stage: &str,
                   ltid: Option<&str>| {
        let (at_ms, recorded_at) = ts(offset_ms);
        let mut p = json!({
            "turn_id": tid,
            "agent_id": "wf-x",
            "run_id": "wf-x",
            "role": role,
            "stage": stage,
            "step_id": format!("{stage}-{seq}"),
            "at_ms": at_ms,
            "duration_ms": dur_ms,
            "account_id": "acct",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "model_source": "reported",
            "tokens": {"input": 100, "output": 50},
        });
        if let Some(id) = ltid {
            p["live_turn_id"] = json!(id);
        }
        let mut e = ev(seq, "COST.TURN.RECORDED", 0, p);
        e.recorded_at = recorded_at;
        e
    };
    let inp_ev = |seq, offset_ms: i64, role: &str, stage: &str, ltid: Option<&str>| {
        let (_, recorded_at) = ts(offset_ms);
        let mut p = json!({
            "workflow_id": "wf-x",
            "run_id": "cod-1",
            "definition_id": "desktop-coding",
            "stage_id": stage,
            "role": role,
            "turn_id": format!("cod-1-{stage}-{seq}"),
            "status": "recorded",
        });
        if let Some(id) = ltid {
            p["live_turn_id"] = json!(id);
        }
        let mut e = ev(seq, "WORKFLOW.INPUTS.RECORDED", 0, p);
        e.recorded_at = recorded_at;
        e
    };

    // 1. With `live_turn_id`: two design attempts share `"L-design"`, followed quickly by `red`
    //    with `"L-red"` (within the 2000ms skew window). Both design attempts join `"L-design"`,
    //    `red` joins `"L-red"`, and no false `contradicts_inputs` flag is raised.
    let events_with_live = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        inp_ev(2, 100, "architect", "design", Some("L-design")),
        cost_ev(3, 200, 50, "d-1", "architect", "design", Some("L-design")),
        cost_ev(4, 300, 50, "d-2", "architect", "design", Some("L-design")),
        inp_ev(5, 400, "developer", "red", Some("L-red")),
        cost_ev(6, 500, 50, "r-1", "developer", "red", Some("L-red")),
        ev(
            7,
            "WORKFLOW.RUN.COMPLETED",
            2,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events_with_live).unwrap();
    assert_eq!(t.turns.len(), 3, "{:#?}", t.turns);
    assert_eq!(t.turns[0].inputs_role.as_deref(), Some("architect"));
    assert_eq!(t.turns[0].role_flag, None);
    assert_eq!(t.turns[1].inputs_role.as_deref(), Some("architect"));
    assert_eq!(t.turns[1].role_flag, None);
    assert_eq!(t.turns[2].inputs_role.as_deref(), Some("developer"));
    assert_eq!(t.turns[2].role_flag, None);

    // 2. Without `live_turn_id` (legacy records): two design attempts then red within 2000ms.
    //    Design attempt 2 must NEVER steal red's later input event (`seq=5`), so red keeps its
    //    own `developer` inputs and neither turn gets a false `contradicts_inputs`.
    let events_legacy = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-x"})),
        inp_ev(2, 100, "architect", "design", None),
        cost_ev(3, 200, 50, "d-1", "architect", "design", None),
        cost_ev(4, 300, 50, "d-2", "architect", "design", None),
        inp_ev(5, 400, "developer", "red", None),
        cost_ev(6, 500, 50, "r-1", "developer", "red", None),
        ev(
            7,
            "WORKFLOW.RUN.COMPLETED",
            2,
            json!({"workflow_id": "wf-x", "status": "completed"}),
        ),
    ];
    let t = build("wf-x", &events_legacy).unwrap();
    assert_eq!(t.turns.len(), 3, "{:#?}", t.turns);
    assert_eq!(t.turns[0].inputs_role.as_deref(), Some("architect"));
    assert_eq!(t.turns[0].role_flag, None);
    assert_eq!(
        t.turns[1].inputs_role, None,
        "must not steal red's later inputs"
    );
    assert_eq!(t.turns[1].role_flag, None);
    assert_eq!(t.turns[2].inputs_role.as_deref(), Some("developer"));
    assert_eq!(t.turns[2].role_flag, None);
}

#[test]
fn session_metadata_joins_by_live_turn_id_with_legacy_fallback_and_no_retry_double_count() {
    let base_ms = parse_ms("2026-12-06T10:00:00.000Z").unwrap();
    let cost_ev = |seq, offset_ms: i64, dur_ms: Option<i64>, tid: &str, ltid: Option<&str>| {
        let mut p = json!({
            "turn_id": tid,
            "agent_id": "wf-s",
            "run_id": "wf-s",
            "role": "architect",
            "at_ms": base_ms + offset_ms,
            "account_id": "acct",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "model_source": "reported",
            "tokens": {"input": 100, "output": 50},
        });
        if let Some(d) = dur_ms {
            p["duration_ms"] = json!(d);
        }
        if let Some(id) = ltid {
            p["live_turn_id"] = json!(id);
        }
        ev(seq, "COST.TURN.RECORDED", (offset_ms / 1000) as u32, p)
    };

    // 1. Live turn with two retry attempts (attempt-1, attempt-2) sharing `live_turn_id="live-1"`,
    //    session events keyed by `"live-1"` with 4500ms duration, plus a legacy turn keyed by
    //    `turn_id="legacy-1"` with 2000ms duration.
    let events = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-s"})),
        ev(
            2,
            "ACT.SESSION.STARTED",
            1,
            json!({
                "turnId": "live-1",
                "cli": {"kind": "program", "name": "claude", "version": "2.1.0", "path": "/bin/claude"}
            }),
        ),
        cost_ev(3, 3_000, None, "attempt-1", Some("live-1")),
        cost_ev(4, 5_500, None, "attempt-2", Some("live-1")),
        ev(
            5,
            "ACT.SESSION.ENDED",
            6,
            json!({"turnId": "live-1", "durationMs": 4_500}),
        ),
        // Legacy turn with no `live_turn_id`: falls back to `turn_id="legacy-1"`.
        ev(
            6,
            "ACT.SESSION.STARTED",
            7,
            json!({
                "turnId": "legacy-1",
                "cli": {"kind": "program", "name": "codex", "version": "1.0.0", "path": "/bin/codex"}
            }),
        ),
        cost_ev(7, 9_000, None, "legacy-1", None),
        ev(
            8,
            "ACT.SESSION.ENDED",
            9,
            json!({"turnId": "legacy-1", "durationMs": 2_000}),
        ),
        ev(
            9,
            "WORKFLOW.RUN.COMPLETED",
            10,
            json!({"workflow_id": "wf-s", "status": "completed"}),
        ),
    ];
    let t = build("wf-s", &events).unwrap();
    assert_eq!(t.turns.len(), 3, "{:#?}", t.turns);

    // Both retries find the CLI via `live_turn_id="live-1"`.
    let a1 = t.turns.iter().find(|x| x.turn_id == "attempt-1").unwrap();
    let a2 = t.turns.iter().find(|x| x.turn_id == "attempt-2").unwrap();
    assert_eq!(
        a1.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("claude")
    );
    assert_eq!(
        a2.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("claude")
    );
    // Whole-session duration (4500ms) is counted ONCE across retries, never doubled to 9000ms.
    assert_eq!(a1.ms + a2.ms, 4_500, "a1={}, a2={}", a1.ms, a2.ms);

    // Legacy turn falls back to `turn_id` for both CLI and duration.
    let legacy = t.turns.iter().find(|x| x.turn_id == "legacy-1").unwrap();
    assert_eq!(
        legacy.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("codex")
    );
    assert_eq!(legacy.ms, 2_000);

    // 2. When retry 1 has explicit `duration_ms=1500` and retry 2 omits it under the same 4500ms
    //    session, retry 2 receives only the 3000ms remainder (total still 4500ms).
    let events_partial = vec![
        ev(1, "WORKFLOW.RUN.STARTED", 0, json!({"workflow_id": "wf-s"})),
        ev(
            2,
            "ACT.SESSION.STARTED",
            1,
            json!({"turnId": "live-2", "cli": {"kind": "program", "name": "claude"}}),
        ),
        cost_ev(3, 2_500, Some(1_500), "attempt-a", Some("live-2")),
        cost_ev(4, 5_500, None, "attempt-b", Some("live-2")),
        ev(
            5,
            "ACT.SESSION.ENDED",
            6,
            json!({"turnId": "live-2", "durationMs": 4_500}),
        ),
        ev(
            6,
            "WORKFLOW.RUN.COMPLETED",
            7,
            json!({"workflow_id": "wf-s", "status": "completed"}),
        ),
    ];
    let t2 = build("wf-s", &events_partial).unwrap();
    let aa = t2.turns.iter().find(|x| x.turn_id == "attempt-a").unwrap();
    let ab = t2.turns.iter().find(|x| x.turn_id == "attempt-b").unwrap();
    assert_eq!(aa.ms, 1_500);
    assert_eq!(ab.ms, 3_000);
    assert_eq!(aa.ms + ab.ms, 4_500);
}

#[test]
fn retry_switching_cli_joins_sessions_per_attempt_and_bounds_inferred_intervals() {
    let base_ms = parse_ms("2026-12-06T10:00:00.000Z").unwrap();
    let cost_ev =
        |seq: u64, at_ms_offset: i64, turn_id: &str, live_turn_id: &str, provider: &str| {
            ev(
                seq,
                "COST.TURN.RECORDED",
                (at_ms_offset / 1_000) as u32,
                json!({
                    "turn_id": turn_id,
                    "live_turn_id": live_turn_id,
                    "run_id": "wf-retry-cli",
                    "agent_id": "wf-retry-cli:implement",
                    "role": "developer",
                    "provider": provider,
                    "model": "claude-sonnet-4-6",
                    "model_source": "reported",
                    "at_ms": base_ms + at_ms_offset,
                    "tokens": {"input": 100, "output": 20},
                    "equivalent_cost_micros": 100,
                    "cost_basis": "list_price",
                    "stage_id": "implement",
                }),
            )
        };
    // Workflow starts at t=10s. A 5s live turn retries from Claude (11s–13s, 2s) to Codex
    // (13s–16s, 3s), with one shared ACT.SESSION.ENDED(durationMs=5000) and no explicit
    // per-attempt `duration_ms`.
    let events = vec![
        ev(
            1,
            "WORKFLOW.RUN.STARTED",
            10,
            json!({"workflow_id": "wf-retry-cli"}),
        ),
        ev(
            2,
            "ACT.SESSION.STARTED",
            11,
            json!({"turnId": "live-cc", "cli": {"kind": "program", "name": "claude"}}),
        ),
        cost_ev(3, 13_000, "att-claude", "live-cc", "claude"),
        ev(
            4,
            "ACT.SESSION.STARTED",
            13,
            json!({"turnId": "live-cc", "cli": {"kind": "program", "name": "codex"}}),
        ),
        cost_ev(5, 16_000, "att-codex", "live-cc", "codex"),
        ev(
            6,
            "ACT.SESSION.ENDED",
            16,
            json!({"turnId": "live-cc", "durationMs": 5_000}),
        ),
        ev(
            7,
            "WORKFLOW.RUN.COMPLETED",
            17,
            json!({"workflow_id": "wf-retry-cli", "status": "completed"}),
        ),
    ];
    let t = build("wf-retry-cli", &events).unwrap();
    assert_eq!(t.turns.len(), 2, "{:#?}", t.turns);
    let first = t.turns.iter().find(|x| x.turn_id == "att-claude").unwrap();
    let second = t.turns.iter().find(|x| x.turn_id == "att-codex").unwrap();
    assert_eq!(
        first.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("claude")
    );
    assert_eq!(
        second.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("codex")
    );
    assert_eq!(
        first.ms, 2_000,
        "bounded by session start, not 5000ms: {first:#?}"
    );
    assert_eq!(
        second.ms, 3_000,
        "gets remaining 3000ms, not 0ms: {second:#?}"
    );
    assert_eq!(first.ms + second.ms, 5_000);
    // Inferred start must never precede workflow start (t=10s -> base_ms + 10_000).
    assert!(
        first.started_at_ms >= base_ms + 10_000,
        "first turn must start at/after workflow start: {first:#?}"
    );
}

#[test]
fn unmatched_earlier_attempt_does_not_steal_later_cli_and_cost_reflects_reported_and_incomplete() {
    let base_ms = parse_ms("2026-12-06T10:00:00.000Z").unwrap();
    // Attempt 1 (Claude) has NO preceding ACT.SESSION.STARTED, while attempt 2 (Codex) starts
    // later under the same `live_turn_id`. Attempt 1 MUST stay `cli = None`, never stealing Codex.
    // Attempt 1 carries provider-reported $0.42 (wins over equivalent_cost_usd $0.005150).
    // Attempt 2 has incomplete_pricing note.
    let events = vec![
        ev(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-no-steal"}),
        ),
        ev(
            2,
            "COST.TURN.RECORDED",
            2,
            json!({
                "turn_id": "att-1",
                "live_turn_id": "live-x",
                "run_id": "wf-no-steal",
                "agent_id": "wf-no-steal:implement",
                "role": "developer",
                "provider": "claude",
                "model": "claude-sonnet-4-5",
                "model_source": "reported",
                "at_ms": base_ms + 2_000,
                "duration_ms": 1_000,
                "tokens": {"input": 0, "output": 10},
                "equivalent_cost_usd": "0.005150",
                "provider_reported_cost_usd": "0.420000",
                "cost_basis": "list_price",
                "costSource": "provider_reported",
                "stage_id": "implement",
            }),
        ),
        ev(
            3,
            "ACT.SESSION.STARTED",
            3,
            json!({"turnId": "live-x", "cli": {"kind": "program", "name": "codex"}}),
        ),
        ev(
            4,
            "COST.TURN.RECORDED",
            5,
            json!({
                "turn_id": "att-2",
                "live_turn_id": "live-x",
                "run_id": "wf-no-steal",
                "agent_id": "wf-no-steal:implement",
                "role": "developer",
                "provider": "codex",
                "model": "claude-sonnet-4-5",
                "model_source": "reported",
                "at_ms": base_ms + 5_000,
                "duration_ms": 2_000,
                "tokens": {"input": 0, "output": 1010},
                "equivalent_cost_usd": "0.000150",
                "cost_basis": "estimated",
                "costSource": "model_priced",
                "cost_notes": ["price_unknown", "incomplete_pricing"],
                "stage_id": "implement",
            }),
        ),
        ev(
            5,
            "WORKFLOW.RUN.COMPLETED",
            6,
            json!({"workflow_id": "wf-no-steal", "status": "completed"}),
        ),
    ];
    let t = build("wf-no-steal", &events).unwrap();
    let a1 = t.turns.iter().find(|x| x.turn_id == "att-1").unwrap();
    let a2 = t.turns.iter().find(|x| x.turn_id == "att-2").unwrap();
    assert_eq!(a1.cli, None, "must not steal later Codex CLI: {a1:#?}");
    assert_eq!(a1.cost_usd.as_deref(), Some("0.420000"));
    assert!(!a1.incomplete_pricing);
    assert_eq!(
        a2.cli.as_ref().and_then(|c| c.name.as_deref()),
        Some("codex")
    );
    assert!(a2.incomplete_pricing);
    assert_eq!(a2.cost_basis.as_deref(), Some("estimated"));
    assert!(
        t.notes.iter().any(|n| n.code == "incomplete_pricing"),
        "{:#?}",
        t.notes
    );
}

/// Each Orchestrator turn shows the sections of the prompt it started from (the newest its
/// project sized before the turn began), sizes only; a run's own turns show none, and the
/// sizing changes no bucket.
#[test]
fn an_orchestrator_turn_shows_the_size_of_each_prompt_section() {
    use tamma_workflows::orc::subthreads::PROMPT_SIZED;
    assert!(TYPES.contains(&PROMPT_SIZED));
    let chat = &[("projectId", "p1")];
    let sized = |seq, ms, history: u64| {
        at(
            seq,
            PROMPT_SIZED,
            ms,
            json!({"projectId": "p1", "totalChars": 100 + history,
                   "sections": [{"item": "context", "entries": 1, "chars": 100},
                                {"item": "history", "entries": 2, "chars": history}]}),
            chat,
        )
    };
    let events = vec![
        at(
            1,
            "WORKFLOW.RUN.STARTED",
            0,
            json!({"workflow_id": "wf-x"}),
            WFX,
        ),
        sized(2, 5_000, 40),
        turn_at(3, 20_000, 10_000, "orc-default", chat),
        sized(4, 25_000, 70),
        // Another project's sizing is not this run's.
        at(
            5,
            PROMPT_SIZED,
            29_000,
            json!({"projectId": "p2", "sections": []}),
            &[("projectId", "p2")],
        ),
        turn_at(6, 40_000, 10_000, "orc-default", chat),
        turn_at(7, 50_000, 5_000, "wf-x", WFX),
        at(
            8,
            "WORKFLOW.RUN.COMPLETED",
            60_000,
            json!({"workflow_id": "wf-x", "status": "completed"}),
            WFX,
        ),
    ];
    let t = build("wf-x", &events).unwrap();
    let history = |i: usize| {
        t.turns[i]
            .prompt_sections
            .as_ref()
            .unwrap()
            .iter()
            .find(|s| s.item == "history")
            .unwrap()
            .chars
    };
    assert_eq!(t.turns.len(), 3);
    assert_eq!((history(0), history(1)), (40, 70));
    assert_eq!(
        t.turns[0].prompt_sections.as_ref().unwrap()[0],
        PromptSection {
            item: "context".into(),
            entries: 1,
            chars: 100
        }
    );
    assert!(t.turns[2].prompt_sections.is_none());
    let without: Vec<StoredEvent> = events
        .iter()
        .filter(|e| e.event_type.as_str() != PROMPT_SIZED)
        .cloned()
        .collect();
    assert_eq!(build("wf-x", &without).unwrap().buckets, t.buckets);
    assert_adds_up(&t);
}
