//! A refusal disputed once, checked by Tamma, settled, and routed by the flow's
//! `refusal_routes` (Tam-ma/tamma-desktop#1146, Tam-ma/tamma#875).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::devruns::flow_backend::DeclarativeFlowBackend;
use tamma_workflows::devruns::refusal::{
    self, events as rf_events, Outcome, Settle, Verdict, REASON_DISPUTED, REASON_UNSETTLED,
};
use tamma_workflows::devruns::stages::{DevAgent, DevReply, DevTurn};
use tamma_workflows::devruns::StepReceipt;
use tamma_workflows::devruns::{DevAdvance, DevBackend, DevDecision, DevStart, Kind, StartSpec};
use tamma_workflows::flow_tooling;
use tamma_workflows::ports::{CommandOutcome, CommandRunner, PortError, TurnModels};
use tamma_workflows::requirements::RunContext;
use tamma_workflows::shared_flows;
use tamma_workflows::Workflows;

const CLAIM: &str = "CLAIM-CANARY the existing test was never edited";
const DIRECTION: &str = "DIRECTION-CANARY keep the test as it was";

fn flow(routes: Option<Value>) -> Value {
    let mut doc = json!({
        "id": "adl.coding",
        "version": "2.1.0",
        "requires": { "engine": ">=5" },
        "title": "Coding flow with refusal routes",
        "description": "Synthetic engine-5 coding flow for refusal tests.",
        "bounds": { "max_steps": 12, "max_rounds": 4, "max_review_rounds": 2 },
        "triggers": { "coding-task": { "each_start_runs": true } },
        "stages": [
            {
                "kind": "model",
                "stage_id": "build",
                "role": "developer",
                "brief": "Implement the change.",
                "tools": "edit",
                "on": { "succeeded": "verify", "needs_revision": "build", "failed": "escalate" }
            },
            {
                "kind": "action",
                "stage_id": "verify",
                "action": "verify_gate",
                "params": { "checks": ["test"] },
                "on": { "passed": "complete", "failed": "build" }
            },
            {
                "kind": "model",
                "stage_id": "tests_review",
                "role": "reviewer",
                "brief": "Review the change to the tests.",
                "tools": "read_only",
                "on": { "succeeded": "verify" }
            }
        ]
    });
    match routes {
        Some(r) => doc["refusal_routes"] = r,
        None => doc["requires"]["engine"] = json!(">=3"),
    }
    doc
}

fn load(doc: &Value) -> shared_flows::Loaded {
    let loaded = shared_flows::load(&[("adl.coding", &doc.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    loaded
}

fn execute_stage(a: &DevAdvance) -> (&str, u32, &str) {
    match &a.decision {
        DevDecision::Execute {
            stage_id,
            step_seq,
            brief,
            ..
        } => (stage_id.as_str(), *step_seq, brief.as_str()),
        other => panic!("expected Execute, got {other:?}"),
    }
}

fn settle(verdict: Verdict, choices: Vec<Outcome>, tests_edited: bool) -> Settle {
    Settle {
        refusal_id: "rf-0123456789abcdef".into(),
        dispute_id: "dp-0123456789abcdef".into(),
        subject_sha256: "subject".into(),
        verdict,
        choices,
        tests_edited,
        card: "card".into(),
    }
}

/// The outcome→flow table, read from the flow: each outcome goes where `refusal_routes` says,
/// a missing outcome goes to the person, and only an allowed outcome is applied.
#[test]
fn each_outcome_goes_where_the_flow_routes_it() {
    let doc = flow(Some(json!({
        "refusal_wrong": "continue",
        "refusal_agreed": "same_stage",
        "tests_change": "tests_review",
        "requirement_unclear": "person"
    })));
    let loaded = load(&doc);
    let backend = DeclarativeFlowBackend::new(
        loaded.flow("adl.coding").unwrap().clone(),
        Kind::Coding,
        300,
    );
    let ctx = RunContext {
        device_id: "dev-1".into(),
        project_id: Some("proj-1".into()),
        thread_id: "thr-1".into(),
        request_id: None,
        origin: "chat".into(),
    };
    let a1 = backend
        .start("run-1", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    let (stage, seq, _) = execute_stage(&a1);
    assert_eq!(stage, "build");

    // Lifted: Tamma settles it itself, and `continue` follows the stage's `succeeded`.
    let mut lifted = StepReceipt::succeeded();
    lifted.refusal = Some(settle(
        Verdict::Lifted,
        vec![Outcome::RefusalAgreed, Outcome::Unsettled],
        false,
    ));
    let a = backend
        .next_step(&a1.token, seq, "build", &lifted, 2_000)
        .unwrap();
    assert_eq!(execute_stage(&a).0, "verify");

    // Upheld: a wait offering exactly the allowed outcomes, never refusal_wrong.
    let mut upheld = StepReceipt::with_status(tamma_workflows::devruns::receipt::Status::Blocked);
    upheld.refusal = Some(settle(
        Verdict::Upheld,
        vec![
            Outcome::RefusalAgreed,
            Outcome::TestsChange,
            Outcome::RequirementUnclear,
            Outcome::Unsettled,
        ],
        true,
    ));
    let waiting = backend
        .next_step(&a1.token, seq, "build", &upheld, 2_000)
        .unwrap();
    let wait = match &waiting.decision {
        DevDecision::Await(w) => w.clone(),
        other => panic!("expected a dispute wait, got {other:?}"),
    };
    assert_eq!(wait.reason_code.as_deref(), Some(REASON_DISPUTED));
    let ids: Vec<&str> = wait.options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "refusal_agreed",
            "tests_change",
            "requirement_unclear",
            "unsettled",
            "abort"
        ]
    );
    let respond = |choice: &str, note: Option<&str>| {
        backend.respond(
            &waiting.token,
            &wait.wait_id,
            choice,
            note,
            Some("orchestrator"),
            3_000,
        )
    };

    // An outcome the measurements did not allow is refused by the flow itself.
    let refused = respond("real_bug", None).unwrap_err();
    assert!(
        refused.to_string().contains(refusal::OUTCOME_NOT_ALLOWED),
        "a disallowed outcome must be refused"
    );
    assert!(respond("refusal_wrong", None).is_err());

    // refusal_agreed → same_stage, with the Orchestrator's direction in the brief.
    let agreed = respond("refusal_agreed", Some(DIRECTION)).unwrap();
    let (stage, _, brief) = execute_stage(&agreed);
    assert_eq!(stage, "build");
    assert!(
        brief.contains(DIRECTION),
        "the direction must reach the step"
    );

    // tests_change with tests edited → the stage the flow names.
    assert_eq!(
        execute_stage(&respond("tests_change", None).unwrap()).0,
        "tests_review"
    );

    // "person" and a missing outcome (unsettled) both go to the person.
    for choice in ["requirement_unclear", "unsettled"] {
        match respond(choice, None).unwrap().decision {
            DevDecision::Escalate { reason_code, .. } => assert_eq!(reason_code, REASON_UNSETTLED),
            other => panic!("{choice}: expected the person, got {other:?}"),
        }
    }

    // tests_change with nothing edited yet → back to the SAME stage (no attempt spent), the
    // agent told to make the change.
    let mut not_edited =
        StepReceipt::with_status(tamma_workflows::devruns::receipt::Status::Blocked);
    not_edited.refusal = Some(settle(
        Verdict::Upheld,
        vec![
            Outcome::RefusalAgreed,
            Outcome::TestsChange,
            Outcome::Unsettled,
        ],
        false,
    ));
    let w2 = backend
        .next_step(&a1.token, seq, "build", &not_edited, 2_000)
        .unwrap();
    let w2_id = match &w2.decision {
        DevDecision::Await(w) => w.wait_id.clone(),
        other => panic!("{other:?}"),
    };
    let back = backend
        .respond(
            &w2.token,
            &w2_id,
            "tests_change",
            None,
            Some("orchestrator"),
            3_000,
        )
        .unwrap();
    assert_eq!(execute_stage(&back).0, "build");
}

/// A backend on `flow`'s build stage with no `needs_revision` target of its own, so its
/// attempts are counted against `max_attempts`, and both settled outcomes going back to it.
fn counting_backend(max_attempts: u32) -> (DeclarativeFlowBackend, DevAdvance) {
    let mut doc = flow(Some(json!({
        "refusal_wrong": "same_stage",
        "refusal_agreed": "same_stage"
    })));
    let build = &mut doc["stages"][0];
    build["on"]
        .as_object_mut()
        .unwrap()
        .remove("needs_revision");
    build["max_attempts"] = json!(max_attempts);
    let loaded = load(&doc);
    let backend = DeclarativeFlowBackend::new(
        loaded.flow("adl.coding").unwrap().clone(),
        Kind::Coding,
        300,
    );
    let ctx = RunContext {
        device_id: "dev-1".into(),
        project_id: Some("proj-1".into()),
        thread_id: "thr-1".into(),
        request_id: None,
        origin: "chat".into(),
    };
    let first = backend
        .start("run-1", &ctx, &StartSpec::default(), 1_000)
        .unwrap();
    (backend, first)
}

/// The disputing step's receipt, with Tamma's verdict on a refusal of `subject`.
fn disputed(verdict: Verdict, subject: &str, choices: Vec<Outcome>) -> StepReceipt {
    let mut r = StepReceipt::with_status(tamma_workflows::devruns::receipt::Status::Blocked);
    let mut s = settle(verdict, choices, false);
    s.subject_sha256 = subject.into();
    r.refusal = Some(s);
    r
}

fn plain() -> Vec<Outcome> {
    vec![Outcome::RefusalAgreed, Outcome::Unsettled]
}

/// A step Tamma refused (the floors' `needs_revision`): it spends an attempt.
fn refused() -> StepReceipt {
    StepReceipt::with_status(tamma_workflows::devruns::receipt::Status::NeedsRevision)
}

/// The reason of a wait, or `None` for a step.
fn wait_reason(a: &DevAdvance) -> Option<String> {
    match &a.decision {
        DevDecision::Await(w) => w.reason_code.clone(),
        DevDecision::Execute { .. } => None,
        other => panic!("expected a step or a wait, got {other:?}"),
    }
}

/// Feeds `receipts` to the build stage one after another; returns the last answer.
fn feed(
    backend: &DeclarativeFlowBackend,
    first: &DevAdvance,
    receipts: &[StepReceipt],
) -> DevAdvance {
    let mut at = first.clone();
    for (n, r) in receipts.iter().enumerate() {
        let (stage, seq, _) = execute_stage(&at);
        assert_eq!(stage, "build", "receipt {n}");
        at = backend
            .next_step(&at.token, seq, "build", r, 2_000 + n as i64)
            .unwrap();
        assert_eq!(wait_reason(&at), None, "receipt {n} asked someone");
    }
    at
}

fn escalated(a: &DevAdvance) -> bool {
    wait_reason(a).as_deref() == Some(tamma_workflows::devruns::flow_backend::REASON_FLOW_ESCALATED)
}

/// tamma#877 rule 6, with #1146's cell contract: a dispute Tamma's check could not settle asks
/// nobody unless it allows a real choice. The refusal stands and the stage runs again as a
/// normal retry; the taken dispute spends no attempt, and only the refusals' own attempts run
/// out to the usual escalation.
#[test]
fn an_inconclusive_dispute_asks_nobody_unless_it_allows_a_real_choice() {
    let (backend, first) = counting_backend(2);
    let inconclusive = || disputed(Verdict::Inconclusive, "s1", plain());
    let at = feed(
        &backend,
        &first,
        &[refused(), inconclusive(), inconclusive()],
    );
    let (_, seq, _) = execute_stage(&at);
    let out = backend
        .next_step(&at.token, seq, "build", &refused(), 9_000)
        .unwrap();
    assert!(
        escalated(&out),
        "the second refusal is the stage's last attempt"
    );

    let (backend, first) = counting_backend(2);
    let (_, seq, _) = execute_stage(&first);
    let tool = disputed(
        Verdict::Inconclusive,
        "s1",
        vec![
            Outcome::RefusalAgreed,
            Outcome::ToolMissing,
            Outcome::Unsettled,
        ],
    );
    let a = backend
        .next_step(&first.token, seq, "build", &tool, 2_000)
        .unwrap();
    assert_eq!(wait_reason(&a).as_deref(), Some(REASON_DISPUTED));
}

/// tamma#877 rule 7, with #1146's cell contract: a lifted refusal refunds the attempt it
/// spent, once per subject and at most as often as the stage has attempts (`max_attempts`
/// from the flow). After that a lift still corrects the result, but the attempt stays spent.
#[test]
fn a_lift_refunds_once_per_subject_up_to_the_stages_attempts() {
    let lift = |subject: &str| disputed(Verdict::Lifted, subject, plain());
    // The same subject lifted twice refunds once.
    let (backend, first) = counting_backend(2);
    let at = feed(
        &backend,
        &first,
        &[refused(), lift("s1"), refused(), lift("s1")],
    );
    let (_, seq, _) = execute_stage(&at);
    assert!(escalated(
        &backend
            .next_step(&at.token, seq, "build", &refused(), 9_000)
            .unwrap()
    ));

    // Two subjects refund two attempts; a third is past the stage's two.
    let (backend, first) = counting_backend(2);
    let at = feed(
        &backend,
        &first,
        &[
            refused(),
            lift("a"),
            refused(),
            lift("b"),
            refused(),
            lift("c"),
        ],
    );
    let (_, seq, _) = execute_stage(&at);
    assert!(escalated(
        &backend
            .next_step(&at.token, seq, "build", &refused(), 9_000)
            .unwrap()
    ));

    // Without the cap, the same receipts leave one attempt: no escalation yet.
    let (backend, first) = counting_backend(2);
    let at = feed(
        &backend,
        &first,
        &[refused(), lift("a"), refused(), lift("b")],
    );
    let (_, seq, _) = execute_stage(&at);
    let a = backend
        .next_step(&at.token, seq, "build", &refused(), 9_000)
        .unwrap();
    assert_eq!(execute_stage(&a).0, "build", "the refunds left an attempt");
}

#[test]
fn refusal_routes_need_engine_5_and_a_real_stage() {
    let good = flow(Some(
        json!({ "refusal_agreed": "same_stage", "tests_change": "tests_review" }),
    ));
    let reading = flow_tooling::read_definition(&good, &flow_tooling::features());
    assert!(reading.problems.is_empty(), "{:?}", reading.problems);

    let mut too_low = good.clone();
    too_low["requires"]["engine"] = json!(">=4");
    let reading = flow_tooling::read_definition(&too_low, &flow_tooling::features());
    assert!(
        reading.problems.iter().any(|p| p.code == "engine_too_low"),
        "{:?}",
        reading.problems
    );

    // A target that is no step of the flow is the route check's; a flow as a target and an
    // outcome that does not exist are the format's.
    for (key, target, code) in [
        ("design_change", "no_such_stage", "refusal_route"),
        (
            "design_change",
            "flow:shared/requirement-question",
            "schema",
        ),
        ("made_up", "same_stage", "schema"),
    ] {
        let mut bad = good.clone();
        bad["refusal_routes"][key] = json!(target);
        let reading = flow_tooling::read_definition(&bad, &flow_tooling::features());
        assert!(
            reading.problems.iter().any(|p| p.code == code),
            "{key}={target}: {:?}",
            reading.problems
        );
    }
}

// ---- end to end ----

struct Repo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    base_oid: String,
    ws: Arc<tamma_git::Workspace>,
}

fn repo() -> Repo {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join("test")).unwrap();
    let git = tamma_git::Git::system().unwrap();
    git.cmd(&root).args(["init"]).run().unwrap();
    git.cmd(&root)
        .args(["config", "user.email", "t@example.com"])
        .run()
        .unwrap();
    git.cmd(&root)
        .args(["config", "user.name", "Test"])
        .run()
        .unwrap();
    std::fs::write(root.join("app.js"), "exports.add = (a, b) => a + b;\n").unwrap();
    std::fs::write(root.join("test/app.test.js"), ORIGINAL_TEST).unwrap();
    git.cmd(&root).args(["add", "."]).run().unwrap();
    git.cmd(&root).args(["commit", "-m", "init"]).run().unwrap();
    let base_oid = String::from_utf8_lossy(
        &git.cmd(&root)
            .args(["rev-parse", "HEAD"])
            .run()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_owned();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(dir.path().join("ws"))).unwrap(),
    );
    Repo {
        _dir: dir,
        root,
        base_oid,
        ws,
    }
}

const ORIGINAL_TEST: &str = "test('add', () => { expect(add(1, 2)).toBe(3); });\n";

type TurnHandler = Box<dyn Fn(usize, &DevTurn) -> DevReply + Send + Sync>;

struct Agent {
    turns: AtomicUsize,
    prompts: Mutex<Vec<String>>,
    handler: TurnHandler,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent").finish()
    }
}

impl DevAgent for Agent {
    fn turn(&self, turn: &DevTurn) -> std::result::Result<DevReply, PortError> {
        let n = self.turns.fetch_add(1, Ordering::SeqCst);
        self.prompts.lock().unwrap().push(turn.prompt.clone());
        Ok((self.handler)(n, turn))
    }
}

fn agent(handler: TurnHandler) -> Arc<Agent> {
    Arc::new(Agent {
        turns: AtomicUsize::new(0),
        prompts: Mutex::new(Vec::new()),
        handler,
    })
}

fn reply(raw: Value) -> DevReply {
    DevReply {
        raw: raw.to_string(),
        provider_instance_id: Some("dev-1".into()),
        models: TurnModels::default(),
        ..Default::default()
    }
}

/// The refusal id Tamma's instruction names in the prompt.
fn refusal_id_in(prompt: &str) -> String {
    let at = prompt
        .find("refusal `rf-")
        .expect("the prompt offers the dispute")
        + "refusal `".len();
    prompt[at..].chars().take_while(|c| *c != '`').collect()
}

/// Runs in the worktree pass; base runs (anywhere else) follow `base`, one outcome per call.
#[derive(Debug)]
struct Runner {
    root: PathBuf,
    base: Mutex<Vec<i32>>,
}

impl CommandRunner for Runner {
    fn run(&self, cwd: &Path, _argv: &[String], _timeout: std::time::Duration) -> CommandOutcome {
        let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let code = if canon(cwd).starts_with(canon(&self.root)) {
            0
        } else {
            let mut base = self.base.lock().unwrap();
            if base.is_empty() {
                1
            } else {
                base.remove(0)
            }
        };
        CommandOutcome {
            exit_code: Some(code),
            output_tail: if code == 0 {
                "1 passed\n"
            } else {
                "1 failed\n"
            }
            .into(),
            full_output: None,
            report: None,
            timed_out: false,
        }
    }
}

type Events = Arc<Mutex<Vec<tamma_workflows::WorkflowEvent>>>;

fn open(r: &Repo, a: Arc<Agent>, base: Vec<i32>, doc: &Value) -> (Harness, Workflows, Events) {
    let h = Harness::new();
    let events: Events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut cfg = h.config();
    cfg.devruns.enabled = true;
    cfg.ports.dev_agent = Some(a);
    cfg.ports.runner = Arc::new(Runner {
        root: r.root.clone(),
        base: Mutex::new(base),
    });
    cfg.ports.workspace = Some(r.ws.clone());
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            sink.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    wf.confirm_caller_test_commands_for_tests();
    wf.set_shared_flows(load(doc));
    (h, wf, events)
}

fn start(wf: &Workflows, r: &Repo) -> String {
    wf.devrun_start(&DevStart {
        kind: Kind::Coding,
        project_id: "proj-1".into(),
        thread_id: Some("thr-1".into()),
        work_workflow_id: String::new(),
        work_stage: "impl".into(),
        request: "Add sub helper".into(),
        labels: Vec::new(),
        worktree: r.root.clone(),
        origin: "chat".into(),
        test_command: Some(vec!["npm".into(), "test".into()]),
        lint_command: None,
        base_oid: Some(r.base_oid.clone()),
        parent_run_id: None,
        request_id: None,
        single_session: false,
        direct_fix_reason: None,
    })
    .unwrap()
}

fn payloads(events: &Events, kind: &str) -> Vec<Value> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.event_type == kind)
        .map(|e| e.payload.clone())
        .collect()
}

/// Events carry ids, codes and hashes: never the agent's words, a direction or a path.
fn assert_no_content(events: &Events) {
    for e in events.lock().unwrap().iter() {
        if e.event_type.starts_with("DEVRUN.REFUSAL.") {
            let text = e.payload.to_string();
            assert!(
                !text.contains("CANARY") && !text.contains("app.test.js"),
                "{} carries content",
                e.event_type
            );
        }
    }
}

fn dispute(prompt: &str, claim_code: &str, evidence: Value) -> Value {
    json!({
        "status": "blocked",
        "summary": "disputing",
        "dispute": {
            "refusal_id": refusal_id_in(prompt),
            "claim_code": claim_code,
            "claim": CLAIM,
            "evidence": evidence
        }
    })
}

/// The agent edits an existing test, is refused, and disputes with words alone: Tamma measures
/// the edit again, upholds the refusal, and the person settles it; the flow routes the outcome.
#[test]
fn upheld_refusal_waits_for_an_allowed_outcome_and_the_flow_routes_it() {
    let r = repo();
    let root = r.root.clone();
    let a = agent(Box::new(move |n, turn| match n {
        0 => {
            std::fs::write(root.join("test/app.test.js"), "test('add', () => {});\n").unwrap();
            reply(json!({"status": "succeeded", "summary": "done"}))
        }
        1 => reply(dispute(
            &turn.prompt,
            "not_edited",
            json!([{ "kind": "file", "ref": "test/app.test.js" }]),
        )),
        _ => {
            std::fs::write(root.join("test/app.test.js"), ORIGINAL_TEST).unwrap();
            reply(json!({"status": "succeeded", "summary": "restored"}))
        }
    }));
    let doc = flow(Some(
        json!({ "refusal_wrong": "continue", "refusal_agreed": "same_stage" }),
    ));
    let (_h, wf, events) = open(&r, a.clone(), Vec::new(), &doc);
    let run_id = start(&wf, &r);

    assert_ne!(wf.devrun_drive(&run_id).unwrap(), "completed");
    let row = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    assert_eq!(row["wait"]["reason_code"], REASON_DISPUTED);
    let offered: Vec<String> = row["wait"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert!(offered.iter().any(|o| o == "refusal_agreed"));
    assert!(offered.iter().all(|o| o != "refusal_wrong"), "{offered:?}");
    assert!(
        offered.iter().all(|o| o != "real_bug"),
        "nothing failed: {offered:?}"
    );
    assert!(
        row["wait"]["question"]
            .as_str()
            .unwrap_or_default()
            .contains("CLAIM-CANARY"),
        "the card shows what the agent says"
    );
    let verified = payloads(&events, rf_events::VERIFIED);
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0]["verdict"], "upheld");
    assert_eq!(payloads(&events, rf_events::DISPUTED).len(), 1);
    assert!(payloads(&events, rf_events::FAULT).is_empty());

    let wait_id = row["wait"]["wait_id"].as_str().unwrap().to_owned();
    assert!(
        wf.devruns_respond(
            json!({"run_id": run_id, "wait_id": wait_id, "choice": "real_bug"}),
            "local:person",
        )
        .is_err(),
        "an outcome that was not offered is refused"
    );
    wf.devruns_respond(
        json!({"run_id": run_id, "wait_id": wait_id, "choice": "refusal_agreed", "note": DIRECTION}),
        "local:person",
    )
    .unwrap();
    assert_eq!(wf.devrun_drive(&run_id).unwrap(), "completed");

    let settled = payloads(&events, rf_events::SETTLED);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["outcome"], "refusal_agreed");
    assert_eq!(settled[0]["decidedBy"], "person");
    assert_eq!(settled[0]["target"], "same_stage");
    let prompts = a.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3, "build, dispute, build again");
    assert!(
        prompts[2].contains("DIRECTION-CANARY"),
        "the direction reaches the step"
    );
    drop(prompts);
    assert_no_content(&events);
}

/// The agent adds a test that Tamma saw pass on the base commit, and disputes: measured again,
/// the test fails on the base, so the refusal was wrong. Tamma lifts it itself, records the
/// fault in the run, and the flow continues.
#[test]
fn a_refusal_the_measurement_contradicts_is_lifted_by_tamma_as_a_fault() {
    let r = repo();
    let root = r.root.clone();
    let a = agent(Box::new(move |n, turn| match n {
        0 => {
            std::fs::write(
                root.join("test/sub.test.js"),
                "test('sub', () => { expect(sub(3, 1)).toBe(2); });\n",
            )
            .unwrap();
            std::fs::write(
                root.join("app.js"),
                "exports.add = (a, b) => a + b;\nexports.sub = (a, b) => a - b;\n",
            )
            .unwrap();
            reply(json!({"status": "succeeded", "summary": "done"}))
        }
        _ => reply(dispute(
            &turn.prompt,
            "tests_fail",
            json!([{ "kind": "file", "ref": "test/sub.test.js" }]),
        )),
    }));
    // First base run passes (the refusal), the second fails (the measurement that lifts it).
    let doc = flow(Some(json!({ "refusal_wrong": "continue" })));
    let (_h, wf, events) = open(&r, a.clone(), vec![0, 1], &doc);
    let run_id = start(&wf, &r);

    assert_eq!(wf.devrun_drive(&run_id).unwrap(), "completed");
    assert_eq!(a.turns.load(Ordering::SeqCst), 2, "no extra attempt");
    let verified = payloads(&events, rf_events::VERIFIED);
    assert_eq!(verified.len(), 1);
    assert_eq!(verified[0]["verdict"], "lifted");
    // tamma#877 rule 4: the measurement that lifts it is newer than the refusal.
    let refused_at = payloads(&events, rf_events::DISPUTED)[0]["stepSeq"]
        .as_u64()
        .unwrap();
    assert!(verified[0]["measuredSeq"].as_u64().unwrap() > refused_at);
    assert_eq!(payloads(&events, rf_events::FAULT).len(), 1);
    let settled = payloads(&events, rf_events::SETTLED);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0]["outcome"], "refusal_wrong");
    assert_eq!(settled[0]["decidedBy"], "tamma");
    assert_eq!(settled[0]["target"], "continue");
    assert_no_content(&events);
}

/// A flow without `refusal_routes` has disputes off: the dispute is refused as unsupported
/// and the run goes on exactly as before.
#[test]
fn without_routes_a_dispute_is_unsupported_and_the_run_is_unchanged() {
    let r = repo();
    let root = r.root.clone();
    let a = agent(Box::new(move |n, turn| match n {
        0 => {
            std::fs::write(root.join("test/app.test.js"), "test('add', () => {});\n").unwrap();
            reply(json!({"status": "succeeded", "summary": "done"}))
        }
        1 => {
            assert!(
                !turn.prompt.contains("dispute it once"),
                "no dispute is offered without routes"
            );
            reply(json!({
                "status": "succeeded",
                "summary": "disputing anyway",
                "dispute": {
                    "refusal_id": "rf-0000000000000000",
                    "claim_code": "not_edited",
                    "claim": CLAIM,
                    "evidence": [{ "kind": "file", "ref": "test/app.test.js" }]
                }
            }))
        }
        _ => {
            std::fs::write(root.join("test/app.test.js"), ORIGINAL_TEST).unwrap();
            reply(json!({"status": "succeeded", "summary": "restored"}))
        }
    }));
    let doc = flow(None);
    let (_h, wf, events) = open(&r, a.clone(), Vec::new(), &doc);
    let run_id = start(&wf, &r);

    wf.devrun_drive(&run_id).unwrap();
    let refused = payloads(&events, rf_events::DISPUTE_REFUSED);
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["reason"], "unsupported");
    assert!(payloads(&events, rf_events::VERIFIED).is_empty());
    assert!(payloads(&events, rf_events::SETTLED).is_empty());
    let row = wf.devruns_get(json!({"run_id": run_id})).unwrap();
    assert_ne!(row["wait"]["reason_code"], REASON_DISPUTED);
    assert_no_content(&events);
}
