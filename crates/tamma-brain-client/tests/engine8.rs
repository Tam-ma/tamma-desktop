//! Engine 8 through the real driver ([`BrainService`]) against the mock Brain's cell rules
//! ([`CatalogStage`]), with an executor whose saved outputs can change between reads:
//!
//! * a seats or `for_each` step, or one with `output.local` `sections` or `documents`, that
//!   engine 8 does not support yet refuses before any call runs;
//! * `output.local` fields are held to their caps here and never sent; a step that declares
//!   nothing else fails when its reply never fits;
//! * a repair turn corrects the reply only: the step's work happens once;
//! * a `match` step hashes its locked output once and fills its brief from those same bytes;
//! * a repair turn on a `match` step rechecks the hash first;
//! * a step gets one repair turn in all (unless its flow names another number), and any
//!   report that does not fit makes the step's report invalid and stops its later calls;
//! * so does saved output that cannot be hashed for the report or for the lock, and a lock that
//!   cannot be kept; a step that fails after it locked takes the lock back;
//! * a review the executor sends back keeps the progress it computed, for the cell to route on.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::mock::{CatalogStage, MockBrain};
use tamma_brain_client::protocol::{ActionOutcome, DocumentKind, ExactCall, StepDirective};
use tamma_brain_client::{
    Artifact, BrainClientError, BrainConfig, BrainResult, BrainService, CallOutcome, CallStatus,
    ConfigureParams, ExactCallExecutor, LocalStageOutput, RegisterParams, ReportValue, RetryPolicy,
    RunStartParams, SavedRow, StepContext,
};
use zeroize::Zeroizing;

const SEAT: &str = "h.e30.s";
const MARKER: &str = "SENTINEL-engine8-BRIEF";
const FLOW: &str = "made-up-engine8-driver";

type OnTurn = Box<dyn Fn(&Scripted, &str) + Send + Sync>;

/// Runs provider turns from a queue of replies and keeps each turn's reply as its stage's saved
/// output (as the daemon does). A stage's reads can be scripted to change between reads.
#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<String>>,
    /// `(stage, brief)` of every turn, in order.
    turns: Mutex<Vec<(String, String)>>,
    /// The tools of every turn, in order.
    tools: Mutex<Vec<Vec<String>>>,
    /// How often the step's work was done: a turn does it whenever it may edit.
    work_done: Mutex<usize>,
    /// The replies a repair turn was given to correct.
    corrected: Mutex<Vec<String>>,
    /// This executor cannot correct a reply without repeating the work.
    never_corrects: bool,
    saved: Mutex<HashMap<String, String>>,
    /// The store cut every output it was given.
    truncates: bool,
    /// What the n-th read of a stage returns (the last entry from then on), in place of `saved`.
    reads_script: Mutex<HashMap<String, Vec<String>>>,
    reads: Mutex<HashMap<String, usize>>,
    locks: Mutex<HashMap<(String, String), SavedRow>>,
    /// The store refuses every lock.
    refuses_locks: bool,
    /// How each step that locked ended, and each run whose locks went.
    settled: Mutex<Vec<bool>>,
    ended: Mutex<Vec<String>>,
    /// The `git_action` that fails.
    failing_git: Option<&'static str>,
    on_turn: Mutex<Option<OnTurn>>,
    calls: Mutex<usize>,
    /// The key of every `git_action`, in order. Each one is done.
    git_actions: Mutex<Vec<String>>,
    /// Every turn is a review the executor sends back with this computed progress (as the
    /// daemon does for a rejecting review).
    sends_back: Mutex<Option<&'static str>>,
}

impl Scripted {
    fn replying(replies: &[Value]) -> Arc<Self> {
        Arc::new(Scripted {
            replies: Mutex::new(replies.iter().map(Value::to_string).collect()),
            ..Default::default()
        })
    }

    fn save(&self, stage: &str, text: &str) {
        self.saved
            .lock()
            .unwrap()
            .insert(stage.to_owned(), text.to_owned());
    }

    fn reads_of(&self, stage: &str) -> usize {
        self.reads.lock().unwrap().get(stage).copied().unwrap_or(0)
    }

    /// The stage of every turn, in order (never the briefs).
    fn stages(&self) -> Vec<String> {
        self.turns().into_iter().map(|(stage, _)| stage).collect()
    }

    fn turns(&self) -> Vec<(String, String)> {
        self.turns.lock().unwrap().clone()
    }
}

impl ExactCallExecutor for Scripted {
    fn execute(&self, ctx: &StepContext<'_>, call: &ExactCall) -> CallOutcome {
        *self.calls.lock().unwrap() += 1;
        let stage = ctx.directive.stage_id.clone();
        if let ExactCall::GitAction { action_key, .. } = call {
            self.git_actions.lock().unwrap().push(action_key.clone());
            if self.failing_git == Some(action_key.as_str()) {
                return CallOutcome::failed("git_action.failed");
            }
            return CallOutcome {
                action_outcome: Some(ActionOutcome::Done),
                ..Default::default()
            };
        }
        let ExactCall::ProviderTurn { allowed_tools, .. } = call else {
            return CallOutcome::blocked("unsupported");
        };
        if allowed_tools.iter().any(|t| t == "edit") {
            *self.work_done.lock().unwrap() += 1;
        }
        self.tools.lock().unwrap().push(allowed_tools.clone());
        self.turns
            .lock()
            .unwrap()
            .push((stage.clone(), ctx.directive.compiled_brief.clone()));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a scripted reply for every turn");
        self.save(&stage, &reply);
        if let Some(hook) = self.on_turn.lock().unwrap().as_ref() {
            hook(self, &stage);
        }
        let mut o = CallOutcome {
            artifacts: vec![Artifact {
                kind: DocumentKind::Plan,
                bytes: Zeroizing::new(reply.into_bytes()),
                summary: "turn".into(),
            }],
            ..Default::default()
        };
        if let Some(progress) = *self.sends_back.lock().unwrap() {
            o.status = CallStatus::NeedsRevision;
            o.review_approved = Some(false);
            o.report
                .insert("progress".into(), ReportValue::Text(progress.into()));
            o.result = Some(progress.into());
        }
        o
    }

    fn correct_reply(
        &self,
        ctx: &StepContext<'_>,
        call: &ExactCall,
        previous_reply: &str,
    ) -> Option<CallOutcome> {
        if self.never_corrects {
            return None;
        }
        self.corrected
            .lock()
            .unwrap()
            .push(previous_reply.to_owned());
        let mut call = call.clone();
        if let ExactCall::ProviderTurn { allowed_tools, .. } = &mut call {
            allowed_tools.retain(|t| t == "read");
        }
        Some(self.execute(ctx, &call))
    }

    fn sent_hash(&self, _run_id: &str, sha256: &str) -> Option<String> {
        Some(sent_hash(sha256))
    }

    fn saved_step_output(&self, run_id: &str, row: &SavedRow) -> LocalStageOutput {
        assert_eq!(
            row.role, "planner",
            "a turn's output is saved under its role"
        );
        self.local_stage_output(run_id, &row.stage_id)
    }

    fn local_stage_output(&self, _run_id: &str, stage_id: &str) -> LocalStageOutput {
        let n = {
            let mut reads = self.reads.lock().unwrap();
            let n = reads.entry(stage_id.to_owned()).or_insert(0);
            *n += 1;
            *n
        };
        if let Some(script) = self.reads_script.lock().unwrap().get(stage_id) {
            return LocalStageOutput::Present(script[(n - 1).min(script.len() - 1)].clone());
        }
        match self.saved.lock().unwrap().get(stage_id) {
            Some(_) if self.truncates => LocalStageOutput::Truncated,
            Some(text) => LocalStageOutput::Present(text.clone()),
            None => LocalStageOutput::Missing,
        }
    }

    fn settle_hash_lock(&self, _run_id: &str, _name: &str, succeeded: bool) -> BrainResult<()> {
        self.settled.lock().unwrap().push(succeeded);
        Ok(())
    }

    fn drop_hash_locks(&self, run_id: &str) {
        self.ended.lock().unwrap().push(run_id.to_owned());
    }

    fn keep_hash_lock(&self, run_id: &str, name: &str, row: &SavedRow) -> BrainResult<()> {
        if self.refuses_locks {
            return Err(BrainClientError::Local("no store".into()));
        }
        self.locks
            .lock()
            .unwrap()
            .insert((run_id.to_owned(), name.to_owned()), row.clone());
        Ok(())
    }

    fn hash_lock(&self, run_id: &str, name: &str) -> Option<SavedRow> {
        self.locks
            .lock()
            .unwrap()
            .get(&(run_id.to_owned(), name.to_owned()))
            .cloned()
    }
}

fn turn() -> Value {
    json!({"type": "provider_turn", "role": "planner", "tier": "balanced", "allowed_tools": ["read"]})
}

/// A step directive; `extra` sets engine 8 and the other fields under test.
fn step(stage: &str, extra: Value) -> StepDirective {
    let mut d = json!({
        "step_id": format!("step-{stage}"), "step_seq": 0, "stage_id": stage,
        "pack_version": "made-up@1.0.0", "workflow_version": "1", "role": "planner",
        "compiled_brief": format!("## {stage}\n"), "acceptance_checks": [],
        "exact_calls": [turn()], "max_retries": 0, "directive_hash": "0".repeat(64),
        "expires_at_ms": 0, "watermark_id": "wm-engine8",
    });
    for (k, v) in extra.as_object().unwrap() {
        d[k] = v.clone();
    }
    serde_json::from_value(d).unwrap()
}

/// The hash of `text` as [`Scripted`] lets a receipt carry it: never the text's own.
fn sent(text: &str) -> String {
    sent_hash(&tamma_brain_client::step_output::output_hash(text))
}

fn sent_hash(sha256: &str) -> String {
    tamma_brain_client::device::sha256_hex(format!("the run's key {sha256}").as_bytes())
}

async fn paid(dir: &std::path::Path, mock: &MockBrain, exec: Arc<Scripted>) -> BrainService {
    let mut cfg = BrainConfig::new(dir.join("brain"));
    cfg.retry = RetryPolicy {
        attempts: 2,
        base: Duration::from_millis(5),
        max: Duration::from_millis(10),
    };
    cfg.event_poll = Duration::from_millis(20);
    let svc = BrainService::open(cfg, exec).unwrap();
    svc.configure(ConfigureParams {
        tamma_ai_enabled: Some(true),
        brain_url: Some(mock.url()),
        engine: None,
    })
    .unwrap();
    svc.accept_workflow_consent().unwrap();
    svc.set_session(serde_json::from_value(json!({"seat_jwt": SEAT})).unwrap())
        .await
        .unwrap();
    svc.register_device(RegisterParams { label: None })
        .await
        .unwrap();
    svc
}

/// Runs `stages` to its end with `exec`; returns the run's status and the receipts.
async fn run(stages: Vec<CatalogStage>, exec: Arc<Scripted>) -> (Value, Vec<Value>) {
    let mock = MockBrain::start(SEAT, MARKER).await.unwrap();
    mock.set_catalog_flow(FLOW, stages);
    let dir = tempfile::tempdir().unwrap();
    let svc = paid(dir.path(), &mock, exec.clone()).await;
    let p: RunStartParams = serde_json::from_value(json!({
        "workflow_id": FLOW, "issue": {"title": "Made-up engine 8 run"}, "wait": true,
    }))
    .unwrap();
    let result = svc.run_from_chat(p, exec).await.unwrap();
    (result, mock.receipts())
}

fn draft_locking() -> CatalogStage {
    CatalogStage::Step(Box::new(step(
        "draft",
        json!({"output": {"report": {"kind": {"enum": ["bug", "feature"]}}},
               "hash": {"lock": "proposal"}}),
    )))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seats_for_each_or_local_lists_step_with_engine_8_refuses_before_any_call() {
    let cases = [
        (
            "seats with a report",
            json!({"seats": ["reviewer", "tester"], "pass": "majority",
                   "output": {"report": {"kind": {"enum": ["bug"]}}}}),
        ),
        (
            "seats with a hash",
            json!({"seats": ["reviewer"], "pass": "all", "hash": {"lock": "proposal"}}),
        ),
        (
            "for_each with a hash",
            json!({"for_each": {"from_stage": "find", "max": 3, "mode": "sequential",
                                "on_error": "stop"},
                   "hash": {"lock": "proposal"}}),
        ),
        (
            "for_each with local caps",
            json!({"for_each": {"from_stage": "find", "max": 3, "mode": "sequential",
                                "on_error": "stop"},
                   "output": {"local": {"summary": {"max_items": 2}}}}),
        ),
        (
            "a plain step with local sections",
            json!({"output": {"local": {"sections": ["scope", "risks"]}}}),
        ),
        (
            "a plain step with local documents next to caps",
            json!({"output": {"local": {"documents": ["plan"], "summary": {"max_chars": 9}}}}),
        ),
    ];
    for (case, extra) in cases {
        let exec = Scripted::replying(&[]);
        exec.save("find", "[\"a\", \"b\"]");
        let (result, receipts) = run(
            vec![CatalogStage::Step(Box::new(step("odd", extra)))],
            exec.clone(),
        )
        .await;
        assert_eq!(*exec.calls.lock().unwrap(), 0, "{case}: no call ran");
        assert_eq!(receipts.len(), 1, "{case}: {receipts:?}");
        assert_eq!(receipts[0]["status"], "blocked", "{case}: {receipts:?}");
        assert_eq!(receipts[0]["notes"], "unsupported", "{case}: {receipts:?}");
        assert!(receipts[0].get("report").is_none(), "{case}: {receipts:?}");
        assert!(receipts[0].get("hashes").is_none(), "{case}: {receipts:?}");
        assert_ne!(result["status"], "completed", "{case}: {result}");
    }
}

/// `draft` locks `{"kind": "bug"}`; `apply` must match it and fills its brief from it.
fn fill_flow() -> Vec<CatalogStage> {
    vec![
        draft_locking(),
        CatalogStage::Step(Box::new(step(
            "apply",
            json!({"hash": {"match": "proposal"},
                   "brief_fill": {"fill": "Apply the {draft.kind} change."}}),
        ))),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_match_step_fills_its_brief_from_the_exact_bytes_it_hashed() {
    let approved = json!({"kind": "bug"}).to_string();
    let changed = json!({"kind": "feature"}).to_string();

    // Unchanged: `apply` reads `draft` once (the lock read it once before), and its brief has
    // the approved value.
    let exec = Scripted::replying(&[json!({"kind": "bug"}), json!({"done": true})]);
    let (result, receipts) = run(fill_flow(), exec.clone()).await;
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(receipts[1]["hashes"], json!({"proposal": sent(&approved)}));
    let turns = exec.turns();
    assert_eq!(turns[1].0, "apply");
    assert!(
        turns[1].1 == "Apply the bug change.",
        "apply's brief is filled with the approved value"
    );
    assert_eq!(
        exec.reads_of("draft"),
        2,
        "one read for the lock, one for the match"
    );

    // The output changes between reads: the lock reads the approved text, the next read the
    // changed text, a later one the approved text again. `apply` must never run on the
    // changed values, and a match on the read it fills from fires `hash_changed`.
    let exec = Scripted::replying(&[json!({"kind": "bug"}), json!({"done": true})]);
    exec.reads_script.lock().unwrap().insert(
        "draft".into(),
        vec![approved.clone(), changed.clone(), approved.clone()],
    );
    let (result, receipts) = run(fill_flow(), exec.clone()).await;
    assert!(
        exec.turns()
            .iter()
            .all(|(stage, brief)| stage != "apply" || !brief.contains("feature")),
        "the step never runs on values that were not approved"
    );
    assert_eq!(exec.turns().len(), 1, "apply never ran");
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("hash_changed"), "{result}");
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sent(&changed)}),
        "{receipts:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repair_turn_on_a_match_step_rechecks_the_hash_first() {
    let approved = json!({"kind": "bug"}).to_string();
    let flow = vec![
        draft_locking(),
        CatalogStage::Step(Box::new(step(
            "apply",
            json!({"hash": {"match": "proposal"},
                   "output": {"report": {"done": {"bool": true}}}}),
        ))),
    ];
    // `apply`'s first reply does not fit; while it ran, `draft`'s saved output changed.
    let exec = Scripted::replying(&[
        json!({"kind": "bug"}),
        json!({"done": "maybe"}),
        json!({"done": true}),
    ]);
    *exec.on_turn.lock().unwrap() = Some(Box::new(|s: &Scripted, stage: &str| {
        if stage == "apply" {
            s.save("draft", "changed while apply ran");
        }
    }));
    let (result, receipts) = run(flow, exec.clone()).await;
    assert_eq!(
        exec.turns().len(),
        2,
        "no repair turn on changed content: {:?}",
        exec.stages()
    );
    assert_ne!(
        receipts[1]["hashes"],
        json!({"proposal": sent(&approved)}),
        "the receipt never claims the old hash: {receipts:?}"
    );
    assert_eq!(
        receipts[1]["hashes"],
        json!({"proposal": sent("changed while apply ran")}),
        "the receipt carries the current digest: {receipts:?}"
    );
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("hash_changed"), "{result}");
}

/// One step with two provider turns that must both report `kind`.
fn two_turns() -> Vec<CatalogStage> {
    vec![CatalogStage::Step(Box::new(step(
        "draft",
        json!({"exact_calls": [turn(), turn()],
               "output": {"report": {"kind": {"enum": ["bug", "feature"]}}}}),
    )))]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_gets_one_repair_turn_in_all_and_any_invalid_report_spoils_it() {
    let bad = json!({"kind": "chore"});
    let good = json!({"kind": "bug"});

    // The first turn uses the step's one repair; the second turn's bad reply gets none.
    let exec = Scripted::replying(&[bad.clone(), good.clone(), bad.clone(), good.clone()]);
    let (result, receipts) = run(two_turns(), exec.clone()).await;
    assert_eq!(
        exec.turns().len(),
        3,
        "one repair for the step: {:?}",
        exec.stages()
    );
    assert_eq!(result["status"], "escalated", "{result}");
    assert!(result.to_string().contains("output_invalid"), "{result}");
    assert!(receipts[0].get("report").is_none(), "{receipts:?}");

    // The first turn's report stays wrong after its repair: the second turn does not run.
    let exec = Scripted::replying(&[bad.clone(), bad.clone(), good.clone()]);
    let (result, receipts) = run(two_turns(), exec.clone()).await;
    assert_eq!(exec.turns().len(), 2, "{:?}", exec.stages());
    assert_eq!(result["status"], "escalated", "{result}");
    // A step whose later call did not run failed, and its receipt says why.
    assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
    assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
    assert!(receipts[0].get("report").is_none(), "{receipts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_flow_names_how_many_repair_turns_a_step_gets() {
    let bad = json!({"kind": "chore"});
    let flow = |turns: u64| {
        vec![CatalogStage::Step(Box::new(step(
            "draft",
            json!({"output": {"report": {"kind": {"enum": ["bug", "feature"]}},
                              "repair_turns": turns}}),
        )))]
    };
    for (turns, ran) in [(0, 1), (2, 3)] {
        let exec = Scripted::replying(&[bad.clone(), bad.clone(), bad.clone(), bad.clone()]);
        let (result, receipts) = run(flow(turns), exec.clone()).await;
        assert_eq!(exec.turns().len(), ran, "repair_turns {turns}");
        assert!(result.to_string().contains("output_invalid"), "{result}");
        assert!(receipts[0].get("report").is_none(), "{receipts:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_sent_back_keeps_its_computed_progress_and_result_for_the_cell() {
    let flow = vec![CatalogStage::Step(Box::new(step(
        "review",
        json!({"output": {"report": {"progress": {"enum": ["approved", "progress", "stuck"]}},
                          "result_from": "progress"}}),
    )))];
    let exec = Scripted::replying(&[json!({"verdict": "request_changes"})]);
    *exec.sends_back.lock().unwrap() = Some("stuck");
    let (_result, receipts) = run(flow, exec.clone()).await;
    assert_eq!(
        exec.turns().len(),
        1,
        "a reply sent back gets no repair turn"
    );
    assert_eq!(receipts.len(), 1, "{receipts:?}");
    assert_eq!(receipts[0]["status"], "needs_revision", "{receipts:?}");
    assert_eq!(
        receipts[0]["report"],
        json!({"progress": "stuck"}),
        "{receipts:?}"
    );
    assert_eq!(receipts[0]["result"], "stuck", "{receipts:?}");
    assert!(receipts[0]
        .get("notes")
        .is_none_or(|n| !n.to_string().contains("output_invalid")));
}

const LOCAL_CANARY: &str = "CANARY-LOCAL-VALUE-1173";

/// A provider turn that may edit: [`Scripted`] counts each one as the step's work done.
fn editing_turn() -> Value {
    json!({"type": "provider_turn", "role": "planner", "tier": "balanced",
           "allowed_tools": ["read", "edit"]})
}

fn one_step(extra: Value) -> Vec<CatalogStage> {
    vec![CatalogStage::Step(Box::new(step("draft", extra)))]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_with_only_local_fields_passes_when_they_keep_to_their_caps() {
    let flow = || {
        one_step(json!({"output": {"local": {
            "for_approval": {"max_chars": 40}, "follow_up": {"max_items": 1}}}}))
    };
    for reply in [
        json!({"for_approval": LOCAL_CANARY, "follow_up": [{"question": LOCAL_CANARY}]}),
        json!({"for_approval": "", "follow_up": []}),
    ] {
        let exec = Scripted::replying(&[reply]);
        let (result, receipts) = run(flow(), exec.clone()).await;
        assert_eq!(result["status"], "completed", "{result}");
        assert_eq!(exec.turns().len(), 1);
        assert!(
            exec.turns()[0]
                .1
                .contains("\"for_approval\": a text of at most 40"),
            "the brief names the field and its cap"
        );
        assert_eq!(receipts[0]["status"], "succeeded");
        assert!(receipts[0].get("report").is_none());
        assert!(
            !json!([result, receipts]).to_string().contains(LOCAL_CANARY),
            "no local value leaves this computer"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_with_only_local_fields_that_never_fit_reports_failed_with_a_code() {
    let too_long = json!({"for_approval": LOCAL_CANARY});
    let exec = Scripted::replying(&[too_long.clone(), too_long.clone(), json!({})]);
    // A second call after the bad reply must not run either.
    let flow = one_step(json!({"exact_calls": [turn(), turn()],
                               "output": {"local": {"for_approval": {"max_chars": 5}}}}));
    let (result, receipts) = run(flow, exec.clone()).await;
    assert_eq!(exec.turns().len(), 2, "the turn and its one repair");
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["status"], "failed");
    assert_eq!(receipts[0]["notes"], "output_invalid");
    assert_ne!(result["status"], "completed");
    assert!(
        !json!([result, receipts]).to_string().contains(LOCAL_CANARY),
        "no local value leaves this computer"
    );
    assert!(
        !exec.turns()[1].1.contains(LOCAL_CANARY),
        "a problem line names the field and its cap, never the value"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repair_turn_corrects_the_reply_and_never_repeats_the_steps_work() {
    let bad = json!({"kind": "chore", "for_approval": "ok"});
    let good = json!({"kind": "bug", "for_approval": "ok"});
    let extra = json!({"exact_calls": [editing_turn()],
        "output": {"report": {"kind": {"enum": ["bug", "feature"]}},
                   "local": {"for_approval": {"max_chars": 5}}, "repair_turns": 2}});
    let exec = Scripted::replying(&[bad.clone(), bad.clone(), good]);
    let (result, receipts) = run(one_step(extra.clone()), exec.clone()).await;
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(receipts[0]["report"], json!({"kind": "bug"}));
    assert_eq!(exec.turns().len(), 3, "the turn and two repairs");
    assert_eq!(*exec.work_done.lock().unwrap(), 1, "the work was done once");
    assert_eq!(
        *exec.tools.lock().unwrap(),
        [vec!["read", "edit"], vec!["read"], vec!["read"]]
    );
    assert_eq!(
        *exec.corrected.lock().unwrap(),
        [bad.to_string(), bad.to_string()],
        "each repair gets the reply it corrects"
    );
    let brief = &exec.turns()[1].1;
    assert!(
        brief.contains("Do not do any of it again") && !brief.contains("Do the step again"),
        "the repair turn asks for the reply only"
    );

    // An executor that cannot correct the reply alone leaves it invalid: no second turn.
    let exec = Arc::new(Scripted {
        replies: Mutex::new([bad.to_string()].into()),
        never_corrects: true,
        ..Default::default()
    });
    let (result, receipts) = run(one_step(extra), exec.clone()).await;
    assert_eq!(exec.turns().len(), 1);
    assert_eq!(*exec.work_done.lock().unwrap(), 1);
    assert!(result.to_string().contains("output_invalid"), "{result}");
    assert!(receipts[0].get("report").is_none());
}

/// A push after a report nobody could read acts on nothing: it never runs, whether it is one of
/// the step's own calls or one of its `after_calls`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_that_stays_invalid_stops_the_steps_later_calls() {
    let push = json!({"type": "git_action", "action_key": "push"});
    let flow = |after: bool| {
        let mut extra = json!({"exact_calls": [turn(), push.clone()],
            "output": {"report": {"kind": {"enum": ["bug", "feature"]}}}});
        if after {
            extra["after_calls"] = json!(1);
        }
        vec![CatalogStage::Step(Box::new(step("draft", extra)))]
    };
    let bad = json!({"kind": "chore"});
    let good = json!({"kind": "bug"});
    for after in [false, true] {
        let exec = Scripted::replying(&[bad.clone(), bad.clone()]);
        let (result, receipts) = run(flow(after), exec.clone()).await;
        assert!(
            exec.git_actions.lock().unwrap().is_empty(),
            "after {after}: nothing was pushed"
        );
        assert_ne!(result["status"], "completed", "after {after}: {result}");
        assert_eq!(receipts[0]["notes"], "output_invalid", "{receipts:?}");
        assert!(receipts[0].get("report").is_none(), "{receipts:?}");
        assert!(
            receipts[0].get("action_outcome").is_none(),
            "no word of an action that did not run: {receipts:?}"
        );
        assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
        if after {
            assert_eq!(
                receipts[0]["calls"],
                json!([{"id": "call-0", "status": "skipped"}]),
                "{receipts:?}"
            );
        }

        // A reply its repair turn put right goes on to the push, once.
        let exec = Scripted::replying(&[bad.clone(), good.clone()]);
        let (result, receipts) = run(flow(after), exec.clone()).await;
        assert_eq!(result["status"], "completed", "after {after}: {result}");
        assert_eq!(*exec.git_actions.lock().unwrap(), ["push"]);
        assert_eq!(receipts[0]["report"], good, "{receipts:?}");
    }
}

/// A field that can never work stops the step before any call: a name the saved result has for
/// itself, one name in both places, and caps larger than what is kept of a step.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_declaration_that_can_never_work_runs_nothing() {
    let mut large = serde_json::Map::new();
    for i in 0..7 {
        large.insert(format!("f{i}"), json!({"max_chars": 10_000}));
    }
    for (case, output) in [
        (
            "a local result field",
            json!({"local": {"files": {"max_items": 3}}}),
        ),
        (
            "a reported status",
            json!({"report": {"status": {"enum": ["done"]}}}),
        ),
        (
            "a reported summary",
            json!({"report": {"summary": {"enum": ["ok"]}}}),
        ),
        (
            "one name in both",
            json!({"report": {"kind": {"bool": true}}, "local": {"kind": {"max_chars": 3}}}),
        ),
        ("caps that cannot be kept", json!({"local": large})),
    ] {
        let exec = Scripted::replying(&[]);
        let (result, receipts) = run(one_step(json!({"output": output})), exec.clone()).await;
        assert_eq!(*exec.calls.lock().unwrap(), 0, "{case}: no call ran");
        assert_eq!(receipts[0]["status"], "failed", "{case}: {receipts:?}");
        assert_eq!(
            receipts[0]["notes"], "output_invalid",
            "{case}: {receipts:?}"
        );
        assert_ne!(result["status"], "completed", "{case}: {result}");
    }
}

/// A turn whose saved output is not whole for a local field, a `sha256` field or the lock ends the
/// step there: nothing is committed or pushed, as own calls or as `after_calls`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_that_cannot_be_hashed_stops_the_steps_later_calls() {
    let git = |key: &str| json!({"type": "git_action", "action_key": key});
    let report = json!({"report": {"kind": {"enum": ["bug"]}, "digest": {"sha256": true}}});
    let local = json!({"local": {"kind": {"max_chars": 10}}});
    let lock = json!({"lock": "proposal"});
    for (case, output, hash, note) in [
        ("a local field", Some(&local), None, "output_invalid"),
        (
            "a local field and a lock",
            Some(&local),
            Some(&lock),
            "output_invalid",
        ),
        ("a field", Some(&report), None, "output_invalid"),
        ("a lock", None, Some(&lock), "hash_missing"),
        ("both", Some(&report), Some(&lock), "output_invalid"),
    ] {
        for after in [false, true] {
            let flow = || {
                let mut extra = json!({"exact_calls": [turn(), git("commit"), git("push")]});
                if let Some(output) = output {
                    extra["output"] = output.clone();
                }
                if let Some(hash) = hash {
                    extra["hash"] = hash.clone();
                }
                if after {
                    extra["after_calls"] = json!(2);
                }
                vec![CatalogStage::Step(Box::new(step("draft", extra)))]
            };
            let reply = json!({"kind": "bug"});
            let exec = Arc::new(Scripted {
                replies: Mutex::new([reply.to_string()].into()),
                truncates: true,
                ..Default::default()
            });
            let (result, receipts) = run(flow(), exec.clone()).await;
            let case = format!("{case}, after {after}");
            assert!(
                exec.git_actions.lock().unwrap().is_empty(),
                "{case}: nothing was committed or pushed"
            );
            assert_eq!(exec.turns().len(), 1, "{case}: no repair turn");
            assert_ne!(result["status"], "completed", "{case}: {result}");
            assert_eq!(receipts[0]["status"], "failed", "{case}: {receipts:?}");
            assert_eq!(receipts[0]["notes"], note, "{case}: {receipts:?}");
            for absent in ["report", "result", "hashes", "action_outcome"] {
                assert!(receipts[0].get(absent).is_none(), "{case}: {receipts:?}");
            }
            assert!(exec.locks.lock().unwrap().is_empty(), "{case}: no lock");
            if after {
                assert_eq!(
                    receipts[0]["calls"],
                    json!([{"id": "call-0", "status": "skipped"},
                           {"id": "call-1", "status": "skipped"}]),
                    "{case}: {receipts:?}"
                );
            }

            // Kept whole, the step goes on, and reports the hash of what the turn saved.
            let exec = Scripted::replying(std::slice::from_ref(&reply));
            let (result, receipts) = run(flow(), exec.clone()).await;
            assert_eq!(result["status"], "completed", "{case}: {result}");
            assert_eq!(*exec.git_actions.lock().unwrap(), ["commit", "push"]);
            let sha = sent(&reply.to_string());
            if output == Some(&report) {
                assert_eq!(receipts[0]["report"]["digest"], sha, "{case}: {receipts:?}");
            }
            if hash.is_some() {
                assert_eq!(
                    receipts[0]["hashes"]["proposal"], sha,
                    "{case}: {receipts:?}"
                );
            }
        }
    }
}

/// The lock is kept before the step's later calls: a store that refuses it means no commit and no
/// push, as own calls or as `after_calls`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_that_cannot_be_kept_stops_the_steps_later_calls() {
    for after in [0, 2] {
        let exec = Arc::new(Scripted {
            replies: Mutex::new(["the plan".to_owned()].into()),
            refuses_locks: true,
            ..Default::default()
        });
        let (result, receipts) = run(locking_then_git(after), exec.clone()).await;
        assert!(exec.git_actions.lock().unwrap().is_empty(), "after {after}");
        assert_eq!(receipts[0]["status"], "failed", "{receipts:?}");
        assert_eq!(receipts[0]["notes"], "hash_missing", "{receipts:?}");
        assert!(receipts[0].get("hashes").is_none(), "{receipts:?}");
        assert!(exec.settled.lock().unwrap().is_empty(), "nothing to undo");
        assert_ne!(result["status"], "completed", "{result}");
    }
}

/// A later call that fails takes the lock back. However the run ends, its locks go.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_step_locks_nothing_and_a_run_that_ended_keeps_no_locks() {
    for after in [0, 2] {
        for failing_git in [None, Some("push")] {
            let exec = Arc::new(Scripted {
                replies: Mutex::new(["the plan".to_owned()].into()),
                failing_git,
                ..Default::default()
            });
            let (result, receipts) = run(locking_then_git(after), exec.clone()).await;
            let case = format!("after {after}, failing {failing_git:?}");
            let works = failing_git.is_none();
            assert_eq!(*exec.git_actions.lock().unwrap(), ["commit", "push"]);
            assert_eq!(*exec.settled.lock().unwrap(), [works], "{case}");
            assert_eq!(receipts[0].get("hashes").is_some(), works, "{case}");
            assert_eq!(result["status"] == "completed", works, "{case}: {result}");
            assert_eq!(exec.ended.lock().unwrap().len(), 1, "{case}");
        }
    }
}

/// `[turn, commit, push]` that locks the turn's output, with the last `after` as `after_calls`.
fn locking_then_git(after: u32) -> Vec<CatalogStage> {
    let git = |key: &str| json!({"type": "git_action", "action_key": key});
    let mut extra = json!({
        "exact_calls": [turn(), git("commit"), git("push")], "hash": {"lock": "proposal"},
    });
    if after > 0 {
        extra["after_calls"] = json!(after);
    }
    vec![CatalogStage::Step(Box::new(step("draft", extra)))]
}
