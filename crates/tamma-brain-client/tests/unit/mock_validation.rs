use super::*;
use crate::{device::DeviceIdentity, BrainResult};

#[test]
fn the_mock_rejects_incomplete_proofs_and_keys_that_do_not_match_the_registered_device(
) -> BrainResult<()> {
    let dir = tempfile::tempdir()?;
    let device = DeviceIdentity::load_or_create(
        dir.path(),
        &*crate::seat_vault::MemorySeatVault::for_dir(dir.path()),
    )?;
    let other_dir = tempfile::tempdir()?;
    let other = DeviceIdentity::load_or_create(
        other_dir.path(),
        &*crate::seat_vault::MemorySeatVault::for_dir(other_dir.path()),
    )?;
    let proof = device.sign_dpop("GET", "/test", "fixture", now_ms(), None)?;
    let mut state = State::default();
    let (payload, _) = proof
        .split_once('.')
        .ok_or_else(|| crate::BrainClientError::Invalid("missing fixture fields".into()))?;
    for (candidate, message) in [
        ("absent".to_owned(), "invalid dpop proof"),
        ("AA.AA".into(), "invalid dpop proof"),
        (format!("{payload}.AA"), "invalid dpop proof"),
        (proof.clone(), "unknown device"),
    ] {
        let rejected = verify_proof(&mut state, &candidate, "GET", "/test", "fixture", None);
        assert!(matches!(rejected,Err((401,v)) if v["message"]==message));
        assert!(state.jtis.is_empty());
    }
    state
        .devices
        .insert(device.device_id().into(), other.verifying_key());
    assert!(
        matches!(verify_proof(&mut state,&proof,"GET","/test","fixture",None),Err((401,v)) if v["message"]=="invalid dpop proof")
    );
    assert!(state.jtis.is_empty());
    Ok(())
}

#[test]
fn cycle_fan_in_distinguishes_an_unfinished_child_from_a_terminal_halt() {
    let mut state = State::default();
    state.runs.insert("child".into(), RunState::default());
    assert!(!child_ended_short(&state, "child"));
    for (kind, short) in [("complete", false), ("halt", true), ("escalate", true)] {
        state
            .runs
            .get_mut("child")
            .unwrap_or_else(|| unreachable!())
            .ended = Some(json!({"kind":kind}));
        assert_eq!(child_ended_short(&state, "child"), short);
    }
}

/// A v2 run of `stages` whose delivery (`merge_local`, last) fails its done checks every time,
/// routed by `on_fail` and `max_loops` and starting with `loops` backward jumps already spent.
/// Returns the stages the mock sent the run through, and the decision it stopped on.
fn failing_deliveries(
    stages: &[(&str, Role, Vec<ExactCall>)],
    on_fail: &[(&str, &str)],
    max_loops: u32,
    loops: u32,
) -> (Vec<StepDirective>, Value) {
    let ctx = Ctx {
        ledger: SeatLedger::default(),
        marker: Arc::new("M".into()),
        state: Arc::new(Mutex::new(State::default())),
    };
    let mut st = State::default();
    let playbook: Vec<StepDirective> = stages
        .iter()
        .enumerate()
        .map(|(i, (stage, role, calls))| directive("M", i as u32 + 1, stage, *role, calls.clone()))
        .collect();
    let routes = PlaybookRoutes {
        on_fail: on_fail
            .iter()
            .map(|(v, t)| ((*v).to_owned(), (*t).to_owned()))
            .collect(),
        max_loops,
    };
    st.runs.insert(
        "run".into(),
        RunState {
            token: "tok".into(),
            protocol_v2: true,
            playbook,
            routes,
            loop_count: loops,
            ..RunState::default()
        },
    );
    let mut ran = Vec::new();
    let (mut stage, mut seq) = ("merge_local".to_owned(), stages.len() as u32);
    for _ in 0..64 {
        let receipt = if stage == "merge_local" {
            json!({"status":"failed","notes":"git_action.premerge_failed","action_key":"merge"})
        } else {
            json!({"status":"succeeded"})
        };
        let token = st.runs["run"].token.clone();
        let body = json!({"run_token":token,"step_seq":seq,"stage_id":stage,"receipt":receipt});
        let (code, reply) = next_step(&ctx, &mut st, &body);
        assert_eq!(code, 200, "{reply}");
        let decision = reply["decision"].clone();
        if decision["kind"] != "execute" {
            return (ran, decision);
        }
        let step: StepDirective = serde_json::from_value(decision["body"].clone()).unwrap();
        (stage, seq) = (step.stage_id.clone(), step.step_seq);
        ran.push(step);
    }
    panic!("the run never stopped: {ran:?}");
}

fn ids(steps: &[StepDirective]) -> Vec<&str> {
    steps.iter().map(|s| s.stage_id.as_str()).collect()
}

/// As the cell (tamma-brain #42): `issue-to-pr` sends a change that failed its done checks to
/// `repair`, where its `verify` stage sends a failure. Each round costs two loops (back to
/// repair, and repair's pass back to verify), so `max_loops` 4 allows two rounds; the third
/// failure asks the person.
#[test]
fn failed_done_checks_go_where_verify_sends_failures_until_max_loops() {
    let stages = [
        ("implement", Role::Implementer, vec![]),
        ("verify", Role::Tester, vec![]),
        ("review", Role::Reviewer, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    let (ran, stop) = failing_deliveries(&stages, &[("verify", "repair")], 4, 0);
    assert_eq!(
        ids(&ran),
        [
            "repair",
            "verify",
            "review",
            "merge_local",
            "repair",
            "verify",
            "review",
            "merge_local"
        ]
    );
    assert_eq!(ran[0].role, Role::Repairer);
    assert_eq!(stop["kind"], "await_human", "{stop}");
    assert_eq!(stop["body"]["reason_code"], "done_checks_failed", "{stop}");
    // Loops the run spent earlier count against the same budget.
    let (ran, stop) = failing_deliveries(&stages, &[("verify", "repair")], 4, 3);
    assert_eq!(ids(&ran), ["repair", "verify", "review", "merge_local"]);
    assert_eq!(stop["body"]["reason_code"], "done_checks_failed", "{stop}");
    let (ran, stop) = failing_deliveries(&stages, &[("verify", "repair")], 4, 4);
    assert!(ran.is_empty(), "{ran:?}");
    assert_eq!(stop["body"]["reason_code"], "done_checks_failed", "{stop}");
}

/// `bugfix-fast` sends it to `fix`, its own stage before `check`: the round reissues that
/// stage as the playbook has it and costs one loop, so `max_loops` 3 allows three rounds.
#[test]
fn failed_done_checks_in_bugfix_fast_go_back_to_fix() {
    let fix_calls = vec![ExactCall::GitAction {
        action_key: "commit".into(),
        base_ref: None,
        allow_detached: None,
    }];
    let stages = [
        ("reproduce", Role::Implementer, vec![]),
        ("fix", Role::Implementer, fix_calls.clone()),
        ("check", Role::Tester, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    let (ran, stop) = failing_deliveries(&stages, &[("check", "fix")], 3, 0);
    assert_eq!(ids(&ran), ["fix", "check", "merge_local"].repeat(3));
    assert_eq!(ran[0].role, Role::Implementer);
    assert_eq!(ran[0].exact_calls, fix_calls);
    assert_eq!(stop["body"]["reason_code"], "done_checks_failed", "{stop}");
}

/// With no verify stage that routes a failure back, failed done checks are an ordinary failed
/// delivery: the person is asked as for any other, and no repair stage is made up.
#[test]
fn failed_done_checks_without_a_verify_route_are_an_ordinary_failed_delivery() {
    let stages = [
        ("implement", Role::Implementer, vec![]),
        ("verify", Role::Tester, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    // No routes at all, and a route whose verify stage is not before the delivery.
    for (stages, on_fail) in [
        (&stages[..], &[][..]),
        (&stages[2..], &[("verify", "repair")][..]),
    ] {
        let (ran, stop) = failing_deliveries(stages, on_fail, 4, 0);
        assert!(ran.is_empty(), "{ran:?}");
        assert_eq!(stop["kind"], "await_human", "{stop}");
        assert_eq!(stop["body"]["reason_code"], "stage_exhausted", "{stop}");
    }
}

/// A target the playbook lists after its verify stage costs two loops a round, as `repair`
/// does in the cell (its pass jumps back to verify): `max_loops` 4 allows two rounds. The
/// stage is reissued as the playbook has it.
#[test]
fn a_target_after_its_verify_stage_costs_two_loops_a_round() {
    let repair_calls = vec![ExactCall::GitAction {
        action_key: "status".into(),
        base_ref: None,
        allow_detached: None,
    }];
    let stages = [
        ("implement", Role::Implementer, vec![]),
        ("verify", Role::Tester, vec![]),
        ("repair", Role::Repairer, repair_calls.clone()),
        ("review", Role::Reviewer, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    let (ran, stop) = failing_deliveries(&stages, &[("verify", "repair")], 4, 0);
    let rounds = ran.iter().filter(|s| s.stage_id == "merge_local").count();
    assert_eq!(rounds, 2, "{:?}", ids(&ran));
    assert_eq!(ran[0].stage_id, "repair");
    assert_eq!(ran[0].exact_calls, repair_calls);
    assert_eq!(stop["body"]["reason_code"], "done_checks_failed", "{stop}");
}

/// As the cell, the last verify stage before the delivery decides where the change goes, not
/// an earlier one.
#[test]
fn the_last_verify_stage_before_the_delivery_routes_it() {
    let stages = [
        ("implement", Role::Implementer, vec![]),
        ("check", Role::Tester, vec![]),
        ("verify", Role::Tester, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    let (ran, _) = failing_deliveries(&stages, &[("check", "fix"), ("verify", "repair")], 2, 0);
    assert_eq!(ids(&ran)[..3], ["repair", "verify", "merge_local"]);
}

/// A target the playbook does not list is made as a repair turn under the name the verify
/// stage routes to.
#[test]
fn an_unlisted_target_keeps_its_own_name() {
    let stages = [
        ("reproduce", Role::Implementer, vec![]),
        ("check", Role::Tester, vec![]),
        ("merge_local", Role::Implementer, vec![]),
    ];
    let (ran, _) = failing_deliveries(&stages, &[("check", "fix")], 2, 0);
    assert_eq!(ids(&ran)[..3], ["fix", "check", "merge_local"]);
    assert_eq!(ran[0].role, Role::Repairer);
}

/// A start's `inputs` are refused as the server refuses them: not a string-to-string map,
/// more than 16 entries, or a name or value that is not an id.
#[test]
fn start_inputs_are_refused_as_the_server_refuses_them() {
    let ctx = Ctx {
        ledger: SeatLedger::default(),
        marker: Arc::new("M".into()),
        state: Arc::new(Mutex::new(State::default())),
    };
    let start_with = |inputs: Value| {
        let mut st = State::default();
        let body = json!({"workflow_id": "made-up-flow", "issue": {"title": "t"},
                          "protocol_version": "v2", "inputs": inputs});
        let (status, v) = start(&ctx, &mut st, &body, true);
        (
            status,
            v["code"].clone(),
            v["message"].clone(),
            st.runs.len(),
        )
    };
    let parse = |m: &str| (400, json!("bad_request"), json!(m), 0);
    let invalid = (400, json!("bad_request"), json!("invalid_inputs"), 0);
    assert_eq!(
        start_with(json!({"size": 3})),
        parse("inputs: invalid type")
    );
    assert_eq!(
        start_with(json!({"fast": true})),
        parse("inputs: invalid type")
    );
    assert_eq!(start_with(json!(["size"])), parse("inputs: invalid type"));
    assert_eq!(
        start_with(json!("size=large")),
        parse("inputs: invalid type")
    );
    assert_eq!(start_with(json!({"size": "Large"})), invalid);
    assert_eq!(start_with(json!({"Size": "large"})), invalid);
    assert_eq!(start_with(json!({"size": ""})), invalid);
    assert_eq!(start_with(json!({"size": "a".repeat(33)})), invalid);
    let seventeen: serde_json::Map<String, Value> =
        (0..17).map(|i| (format!("k{i}"), json!("v"))).collect();
    assert_eq!(start_with(Value::Object(seventeen)), invalid);

    let sixteen: serde_json::Map<String, Value> =
        (0..16).map(|i| (format!("k{i}"), json!("v"))).collect();
    for ok in [
        json!(null),
        json!({}),
        json!({"size": "large", "mode": "fast-path"}),
        Value::Object(sixteen),
    ] {
        let (status, _, _, runs) = start_with(ok);
        assert_eq!((status, runs), (200, 1));
    }
}

/// A respond to a scripted wait is refused as the server refuses it (tamma-brain `a475184`
/// `backend.rs` `respond`), and the wait stays open: a `reason_code` outside the fill codes, or
/// one sent with a choice, an answer or a resume state; a resume state with a `wait_id` or a
/// choice, or on a run that waits; no `wait_id`; neither a choice nor a reason; ids that are
/// not ids; a bad `client_request_id`; a run that does not wait or has finished. A plain
/// `answer_not_shown` and a plain choice are taken.
#[test]
fn a_respond_is_refused_as_the_server_refuses_it() {
    let ctx = Ctx {
        ledger: SeatLedger::default(),
        marker: Arc::new("M".into()),
        state: Arc::new(Mutex::new(State::default())),
    };
    let answer_on = |extra: Value, waiting: bool, ended: bool| {
        let mut st = State::default();
        st.runs.insert(
            "run-1".into(),
            RunState {
                token: "tok-1".into(),
                waiting: waiting.then(|| ("wait-1".to_owned(), 0)),
                scripted_open: waiting,
                ended: ended.then(|| json!({"kind": "complete"})),
                ..Default::default()
            },
        );
        let mut body = json!({"run_token": "tok-1", "wait_id": "wait-1", "answered_by": "auto"});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            body[k] = v;
        }
        let (status, v) = respond(&ctx, &mut st, &body);
        let still_waiting = st.runs["run-1"].waiting.is_some();
        (
            status,
            v["code"].clone(),
            v["message"].clone(),
            still_waiting,
        )
    };
    let answer = |extra: Value| answer_on(extra, true, false);
    let refused = |m: &str| (400, json!("bad_request"), json!(m), true);
    let not_alone =
        refused("reason_code is sent instead of choice, never with choice, answer or resume_state");
    let required = refused("wait_id and choice are required when answering an active wait");

    // A reason code stands alone, and is one of the fill codes.
    assert_eq!(
        answer(json!({"reason_code": "missing_stage_output", "answer": "text"})),
        not_alone
    );
    assert_eq!(
        answer(json!({"reason_code": "missing_stage_output", "choice": "yes"})),
        not_alone
    );
    assert_eq!(
        answer(json!({"reason_code": "missing_stage_output", "resume_state": "interrupted"})),
        not_alone
    );
    for bad in ["Some free text", "stage_missing", "FILL_TOO_LONG", ""] {
        assert_eq!(
            answer(json!({"reason_code": bad})),
            refused("invalid_reason_code")
        );
    }

    // A resume never answers a wait.
    assert_eq!(
        answer(json!({"choice": "yes", "answered_by": "user", "resume_state": "interrupted"})),
        refused("resume_state must not be combined with wait_id or choice")
    );
    assert_eq!(
        answer(json!({"resume_state": "interrupted"})),
        refused("resume_state must not be combined with wait_id or choice")
    );
    assert_eq!(
        answer(json!({"wait_id": null, "resume_state": "suspended"})),
        (
            409,
            json!("conflict"),
            json!("run is awaiting human response; supply wait_id and choice"),
            true
        )
    );

    // An answer names its wait and carries one of a choice or a reason, each an id.
    assert_eq!(answer(json!({})), required);
    assert_eq!(
        answer(json!({"wait_id": null, "choice": "yes", "answered_by": "user"})),
        required
    );
    assert_eq!(
        answer(json!({"choice": "not an id", "answered_by": "user"})),
        refused("invalid wait_id or choice")
    );
    for cid in [String::new(), "c".repeat(129)] {
        assert_eq!(
            answer(json!({"choice": "yes", "answered_by": "user", "client_request_id": cid})),
            refused("invalid client_request_id")
        );
    }

    // Only a run that waits takes an answer.
    assert_eq!(
        answer_on(
            json!({"choice": "yes", "answered_by": "user"}),
            false,
            false
        ),
        (
            409,
            json!("conflict"),
            json!("run is not awaiting human response"),
            false
        )
    );
    assert_eq!(
        answer_on(json!({"choice": "yes", "answered_by": "user"}), true, true),
        (409, json!("conflict"), json!("run already finished"), true)
    );

    for ok in [
        json!({"reason_code": "missing_stage_output"}),
        json!({"reason_code": "fill_too_long"}),
        json!({"reason_code": "prompt.template_invalid"}),
        json!({"choice": "yes", "answered_by": "user"}),
        json!({"choice": "yes", "answered_by": "user", "client_request_id": "respond-1"}),
    ] {
        let (status, _, _, still_waiting) = answer(ok);
        assert_eq!((status, still_waiting), (200, false));
    }
}

/// A Lite state with run `r1` holding token `tok.r1.1` at `current`, opened now.
fn lite_run(current: Value, waiting: bool) -> State {
    let mut st = State {
        lite: true,
        ..State::default()
    };
    let mut r = RunState {
        token: "tok.r1.1".into(),
        counter: 1,
        ..RunState::default()
    };
    if waiting {
        r.waiting = Some(("w1".into(), 0));
    }
    st.runs.insert("r1".into(), r);
    record_current(
        &mut st,
        (200, json!({"run_token": "tok.r1.1", "decision": current})),
    );
    st
}

fn lite_wait() -> Value {
    json!({"kind": "await_human", "body": {"wait_id": "w1", "step_seq": 2, "stage_id": "gate",
        "kind": "plan_decision", "question": "Go on?",
        "options": [{"id": "approve", "label": "Approve"}, {"id": "decline", "label": "Decline", "orchestrator": true}],
        "expires_at_ms": 0, "binds": {"name": "plan", "sha256": "0".repeat(64)}}})
}

fn lite_resume_with(st: &mut State, token: &str) -> (u16, Value) {
    lite_resume(
        st,
        &json!({"run_token": token, "resume_state": "interrupted"}),
    )
}

#[test]
fn on_lite_a_resume_at_a_wait_gives_the_same_wait_and_token_and_keeps_nothing() {
    let mut st = lite_run(lite_wait(), true);
    for _ in 0..2 {
        let (code, out) = lite_resume_with(&mut st, "tok.r1.1");
        assert_eq!(code, 200);
        assert_eq!(out["run_token"], "tok.r1.1");
        assert_eq!(out["decision"], lite_wait());
    }
    let r = &st.runs["r1"];
    assert!(r.events.is_empty(), "no event");
    assert!(r.spent.is_empty(), "no new token");
    assert!(st.lite_replies.is_empty(), "nothing cached");
}

#[test]
fn on_lite_a_resume_with_an_answer_is_refused() {
    let mut st = lite_run(lite_wait(), true);
    for extra in [json!({"wait_id": "w1"}), json!({"choice": "approve"})] {
        let mut body = json!({"run_token": "tok.r1.1", "resume_state": "interrupted"});
        for (k, v) in extra.as_object().unwrap_or_else(|| unreachable!()) {
            body[k] = v.clone();
        }
        assert_eq!(lite_resume(&mut st, &body).0, 400, "{extra}");
    }
}

#[test]
fn on_lite_a_token_the_run_moved_on_from_is_stale() {
    let mut st = lite_run(lite_wait(), true);
    // The wait is answered: the run holds a new token.
    mint(&mut st, "r1");
    let (code, out) = lite_resume_with(&mut st, "tok.r1.1");
    assert_eq!(code, 409);
    assert_eq!(out["code"], "stale_step", "{out}");
    assert_eq!(lite_resume_with(&mut st, "tok.unknown").0, 401);
}

#[test]
fn on_lite_a_token_dies_48_hours_after_its_wait_opened_and_a_resume_does_not_renew_it() {
    let hour = 60 * 60 * 1000;
    let mut st = lite_run(lite_wait(), true);
    st.lite_clock_ms = 47 * hour;
    assert_eq!(lite_resume_with(&mut st, "tok.r1.1").0, 200);
    // The same wait given again keeps the time it opened.
    record_current(
        &mut st,
        (
            200,
            json!({"run_token": "tok.r1.1", "decision": lite_wait()}),
        ),
    );
    st.lite_clock_ms = 48 * hour;
    let (code, out) = lite_resume_with(&mut st, "tok.r1.1");
    assert_eq!(code, 401);
    assert_eq!(out["code"], "run_token_expired", "{out}");
}

#[test]
fn on_lite_a_run_at_its_step_gets_it_again_with_a_higher_sequence_and_a_repeat_replays() {
    let step = json!({"kind": "execute", "body": {"step_id": "s1", "step_seq": 3, "stage_id": "implement"}});
    let mut st = lite_run(step, false);
    let (code, first) = lite_resume_with(&mut st, "tok.r1.1");
    assert_eq!(code, 200);
    assert_eq!(first["decision"]["body"]["step_seq"], 4);
    assert_ne!(first["run_token"], "tok.r1.1");
    let (code, again) = lite_resume_with(&mut st, "tok.r1.1");
    assert_eq!(code, 200);
    assert_eq!(again, first, "replayed");
    let r = &st.runs["r1"];
    assert_eq!(r.events.len(), 1, "one resume recorded");
    assert_eq!(
        r.current.as_ref().map(|c| c["body"]["step_seq"].clone()),
        Some(json!(4))
    );
}

/// Asks the wait a scripted playbook wait would ask, and saves its rule as the cell does.
fn ask(st: &mut State, kind: &str, expires_at_ms: u64, options: Value) {
    st.runs.insert(
        "run".into(),
        RunState {
            token: "tok".into(),
            waiting: Some(("w".into(), expires_at_ms)),
            scripted_open: true,
            ..RunState::default()
        },
    );
    let wait: AwaitHumanDirective = serde_json::from_value(json!({
        "wait_id": "w", "step_seq": 2, "stage_id": "gate", "kind": kind,
        "question": "Go on?", "options": options, "expires_at_ms": expires_at_ms
    }))
    .unwrap();
    let reply = json!({"run_token": "tok", "decision": Decision::AwaitHuman(wait)});
    note_wait(st, &(200, reply));
}

/// The cell's answer rule (`CatalogAnswerRules`): a person may give any answer. An automatic
/// one picks only an option marked `orchestrator`, or declines a plain approval that has a
/// deadline; in a flow version without routes, anything but an automatic `approve`. Anything
/// else gets `400 approval_requires_user`, and the run stays at its wait. An `answer_not_shown`
/// (a reason code and no choice) is not an answer and goes through.
#[test]
fn an_answer_the_cell_would_refuse_gets_approval_requires_user() {
    let ctx = Ctx {
        ledger: SeatLedger::default(),
        marker: Arc::new("M".into()),
        state: Arc::new(Mutex::new(State::default())),
    };
    let approval = json!([{"id": "approve", "label": "Approve"},
                          {"id": "decline", "label": "Decline"}]);
    let marked = json!([{"id": "approve", "label": "Approve", "orchestrator": true},
                        {"id": "decline", "label": "Decline"}]);
    let soon = 1_900_000_000_000_u64;
    // (kind, expires_at_ms, options, unrouted, choice, by, accepted)
    let cases = [
        (
            "action_approval",
            0,
            &approval,
            false,
            "decline",
            "auto",
            false,
        ),
        (
            "action_approval",
            0,
            &approval,
            false,
            "approve",
            "auto",
            false,
        ),
        (
            "action_approval",
            0,
            &approval,
            false,
            "approve",
            "user",
            true,
        ),
        (
            "action_approval",
            0,
            &marked,
            false,
            "approve",
            "auto",
            true,
        ),
        (
            "action_approval",
            0,
            &marked,
            false,
            "decline",
            "auto",
            false,
        ),
        (
            "action_approval",
            soon,
            &approval,
            false,
            "decline",
            "auto",
            true,
        ),
        (
            "action_approval",
            soon,
            &approval,
            false,
            "DECLINE",
            "auto",
            true,
        ),
        (
            "action_approval",
            soon,
            &approval,
            false,
            "approve",
            "auto",
            false,
        ),
        (
            "plan_decision",
            soon,
            &approval,
            false,
            "decline",
            "auto",
            true,
        ),
        ("question", soon, &approval, false, "decline", "auto", false),
        (
            "escalation",
            soon,
            &approval,
            false,
            "decline",
            "auto",
            false,
        ),
        // A missing `answered_by` is not a person.
        (
            "action_approval",
            soon,
            &approval,
            false,
            "decline",
            "",
            false,
        ),
        // A flow version without routes.
        (
            "action_approval",
            0,
            &approval,
            true,
            "decline",
            "auto",
            true,
        ),
        (
            "action_approval",
            0,
            &approval,
            true,
            "approve",
            "auto",
            false,
        ),
        ("action_approval", 0, &approval, true, "approve", "", true),
        ("question", 0, &approval, true, "decline", "auto", false),
    ];
    for (kind, expires, options, unrouted, choice, by, accepted) in cases {
        let mut st = State {
            unrouted_flows: unrouted,
            ..State::default()
        };
        ask(&mut st, kind, expires, options.clone());
        let mut body = json!({"run_token": "tok", "wait_id": "w", "choice": choice});
        if !by.is_empty() {
            body["answered_by"] = json!(by);
        }
        let (code, reply) = respond(&ctx, &mut st, &body);
        let case = format!("{kind} expires={expires} unrouted={unrouted} {choice:?} by {by:?}");
        if accepted {
            assert_eq!(code, 200, "{case}");
            assert!(st.runs["run"].waiting.is_none(), "{case}");
        } else {
            assert_eq!(code, 400, "{case}");
            assert_eq!(
                reply["message"], "bad request: approval_requires_user",
                "{case}"
            );
            assert!(
                st.runs["run"].waiting.is_some(),
                "{case}: the run stays at its wait"
            );
        }
    }
    // Not an answer: goes through on a wait only a person may answer.
    let mut st = State::default();
    ask(&mut st, "action_approval", 0, approval.clone());
    let body = json!({"run_token": "tok", "wait_id": "w", "reason_code": "missing_stage_output",
                      "answered_by": "auto"});
    let (code, _) = respond(&ctx, &mut st, &body);
    assert_eq!(code, 200);
    assert!(st.runs["run"].waiting.is_none());
}

/// The mock's own approvals (`approve` / `reject`, with a deadline) take the same rule: a
/// person's answer goes through; an automatic one is refused, `reject` being no `decline`.
#[test]
fn the_mocks_own_approvals_take_the_cells_answer_rule() {
    let ctx = Ctx {
        ledger: SeatLedger::default(),
        marker: Arc::new("M".into()),
        state: Arc::new(Mutex::new(State::default())),
    };
    for (choice, by, accepted) in [
        ("reject", "auto", false),
        ("approve", "auto", false),
        ("reject", "user", true),
    ] {
        let mut st = State::default();
        ask(
            &mut st,
            "plan_decision",
            1_900_000_000_000,
            json!([{"id": "approve", "label": "Approve"}, {"id": "reject", "label": "Reject"}]),
        );
        st.runs.get_mut("run").unwrap().scripted_open = false;
        let body = json!({"run_token": "tok", "wait_id": "w", "choice": choice, "answered_by": by});
        let (code, reply) = respond(&ctx, &mut st, &body);
        if accepted {
            assert_eq!(code, 200, "{choice} by {by}");
        } else {
            assert_eq!(code, 400, "{choice} by {by}");
            assert_eq!(reply["message"], "bad request: approval_requires_user");
        }
    }
}
