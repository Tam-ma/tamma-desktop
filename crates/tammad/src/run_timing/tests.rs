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
    assert_eq!(x.actual_model.as_deref(), Some("m-1"));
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
