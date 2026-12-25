//! A `commit` stage with nothing to commit (Tam-ma/tamma#893). When the step's
//! `accepts_action_outcomes` names `nothing_to_do` the receipt carries it; otherwise it is
//! `failed` with the note only. A
//! gateway that refuses the value with a 400 gets the same receipt once more without it, also
//! when Tamma stopped in between, and the step never runs again for that.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tamma_brain_client::client::{build_http, HttpSettings, RemoteWorkflowBrain};
use tamma_brain_client::device::DeviceIdentity;
use tamma_brain_client::driver::{
    CallOutcome, ExactCallExecutor, RemoteRunDriver, RetryPolicy, StepContext,
};
use tamma_brain_client::protocol::{
    capabilities_for, ActionOutcome, ExactCall, IssueContext, StartRunRequest, StepDirective,
    PROTOCOL_VERSION_V2,
};
use tamma_brain_client::store::{status, BrainStore};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const RUN: &str = "run-nothing";

/// What the scripted gateway does with a request.
enum Reply {
    Answer(u16, Value),
    /// It got the request and never answers.
    Hang,
}

/// A gateway that answers from a script, in order. It keeps each request it got.
struct Gateway {
    url: String,
    receipts: Arc<Mutex<Vec<Value>>>,
    hung: Arc<Notify>,
}

/// One HTTP request's path and JSON body.
async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<(String, Value)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = sock.read(&mut tmp).await.ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&tmp[..n]);
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
        let len: usize = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse().ok())
            .unwrap_or(0);
        if buf.len() >= end + 4 + len {
            let path = head.split_whitespace().nth(1)?.to_owned();
            let body = serde_json::from_slice(&buf[end + 4..end + 4 + len]).ok()?;
            return Some((path, body));
        }
    }
}

impl Gateway {
    async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let receipts = Arc::new(Mutex::new(Vec::new()));
        let hung = Arc::new(Notify::new());
        let (seen, hanging) = (receipts.clone(), hung.clone());
        tokio::spawn(async move {
            let mut replies = VecDeque::from(replies);
            let mut open = Vec::new();
            while let Ok((mut sock, _)) = listener.accept().await {
                let Some((path, body)) = read_request(&mut sock).await else {
                    continue;
                };
                if path.ends_with("/next-step") {
                    let step = json!([body["run_token"], body["step_seq"], body["receipt"]]);
                    seen.lock().unwrap().push(step);
                }
                match replies.pop_front() {
                    Some(Reply::Answer(code, body)) => {
                        let payload = body.to_string();
                        let head = format!(
                            "HTTP/1.1 {code} Scripted\r\ncontent-type: application/json\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(payload.as_bytes()).await;
                    }
                    // Past the end of the script nothing is answered: a request too many
                    // shows in `receipts`.
                    Some(Reply::Hang) | None => {
                        open.push(sock);
                        hanging.notify_one();
                    }
                }
            }
        });
        Gateway {
            url,
            receipts,
            hung,
        }
    }

    /// `[run_token, step_seq, receipt]` of every step reported, in order.
    fn receipts(&self) -> Vec<Value> {
        self.receipts.lock().unwrap().clone()
    }
}

/// An executor whose commit finds nothing to commit. It counts the calls it ran.
struct NothingToCommit(AtomicUsize);

impl NothingToCommit {
    fn new() -> Arc<Self> {
        Arc::new(NothingToCommit(AtomicUsize::new(0)))
    }

    fn calls(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl ExactCallExecutor for NothingToCommit {
    fn execute(&self, ctx: &StepContext<'_>, _call: &ExactCall) -> CallOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        match ctx.directive.stage_id.as_str() {
            "save_it" => CallOutcome::failed("git_action.nothing_to_commit"),
            "broken" => CallOutcome::failed("git_action.failed"),
            _ => CallOutcome {
                action_outcome: Some(ActionOutcome::Done),
                ..CallOutcome::default()
            },
        }
    }
}

/// A commit stage whose cell announces `nothing_to_do`.
fn commit_stage(stage: &str, step_seq: u32) -> Value {
    commit_stage_accepting(stage, step_seq, Some(json!(["nothing_to_do"])))
}

fn commit_stage_accepting(stage: &str, step_seq: u32, accepts: Option<Value>) -> Value {
    let mut step = json!({
        "step_id": format!("step-{stage}"), "step_seq": step_seq, "stage_id": stage,
        "pack_version": "made-up@1.0.0", "workflow_version": "1.0.0", "role": "orchestrator",
        "recommended_tier": "fast", "compiled_brief": "Save the made-up work.",
        "acceptance_checks": [],
        "exact_calls": [{"type": "git_action", "action_key": "commit"}],
        "max_retries": 0, "directive_hash": "a".repeat(64), "expires_at_ms": u64::MAX,
        "watermark_id": "wm-nothing",
    });
    if let Some(names) = accepts {
        step["accepts_action_outcomes"] = names;
    }
    step
}

fn started(stage: &str) -> Reply {
    started_with(commit_stage(stage, 1))
}

fn started_with(directive: Value) -> Reply {
    Reply::Answer(
        200,
        json!({
            "protocol_version": "v2", "run_id": RUN, "pack_version": "made-up@1.0.0",
            "workflow_version": "1.0.0", "run_token": "tok-1", "delivers_changes": true,
            "directive": directive,
        }),
    )
}

fn next(token: &str, decision: Value) -> Reply {
    Reply::Answer(
        200,
        json!({"protocol_version": "v2", "run_token": token, "decision": decision}),
    )
}

fn completed(token: &str) -> Reply {
    next(
        token,
        json!({"kind": "complete", "body": {
            "run_id": RUN, "steps_executed": 1, "receipt_chain_hash": "c".repeat(64)}}),
    )
}

fn refused() -> Reply {
    Reply::Answer(400, json!({"code": "bad_request", "message": "next-step"}))
}

fn driver(
    dir: &Path,
    gateway: &Gateway,
    store: Arc<BrainStore>,
    exec: Arc<NothingToCommit>,
) -> RemoteRunDriver {
    store.set_enabled(true).unwrap();
    store.accept_workflow_consent().unwrap();
    let vault = tamma_brain_client::MemorySeatVault::new();
    let device = Arc::new(DeviceIdentity::load_or_create(dir, &vault).unwrap());
    let client = RemoteWorkflowBrain::new(
        build_http(&HttpSettings::default()).unwrap(),
        gateway.url.clone(),
        device,
        Some(Zeroizing::new("test-seat-jwt".into())),
        store.clone(),
    );
    RemoteRunDriver::new(client, store, exec, CancellationToken::new()).with_retry(RetryPolicy {
        attempts: 1,
        base: Duration::from_millis(1),
        max: Duration::from_millis(1),
    })
}

fn start_request() -> StartRunRequest {
    StartRunRequest {
        workflow_id: "made-up-commit".into(),
        issue: IssueContext {
            title: "Made-up commit".into(),
            summary: String::new(),
            labels: Vec::new(),
            language: None,
        },
        client_request_id: Some("req-nothing-1".into()),
        protocol_version: Some(PROTOCOL_VERSION_V2.into()),
        run_context: None,
        capabilities: capabilities_for(Some(PROTOCOL_VERSION_V2)),
        follow_up_of: None,
        client_facts: None,
        inputs: BTreeMap::new(),
    }
}

/// Starts and drives a run. Returns the status it ended with and how many calls it ran.
async fn run(gateway: &Gateway) -> (&'static str, usize) {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let exec = NothingToCommit::new();
    let driver = driver(dir.path(), gateway, store, exec.clone());
    let (s, _) = driver.start(&start_request()).await.unwrap();
    let ended = driver.drive(s.run_id, s.run_token, s.directive, 0).await;
    (ended.status(), exec.calls())
}

/// The commit PR's receipt.
fn failed() -> Value {
    json!({"status": "failed", "notes": "git_action.nothing_to_commit"})
}

fn nothing_to_do() -> Value {
    json!({"status": "failed", "notes": "git_action.nothing_to_commit",
           "action_outcome": "nothing_to_do"})
}

#[tokio::test]
async fn a_step_that_announces_it_gets_the_outcome_and_any_other_the_failed_receipt() {
    for (accepts, receipt) in [
        (Some(json!(["nothing_to_do"])), nothing_to_do()),
        (
            Some(json!(["made_up_later", "nothing_to_do"])),
            nothing_to_do(),
        ),
        (None, failed()),
        (Some(json!([])), failed()),
        (Some(json!(["made_up_later"])), failed()),
    ] {
        let step = commit_stage_accepting("save_it", 1, accepts.clone());
        let gateway = Gateway::start(vec![started_with(step), completed("tok-2")]).await;
        assert_eq!(run(&gateway).await, (status::COMPLETED, 1), "{accepts:?}");
        assert_eq!(
            gateway.receipts(),
            [json!(["tok-1", 1, receipt])],
            "{accepts:?}"
        );
    }
}

/// Only a commit with nothing to commit has the outcome: another failure keeps its own code.
#[tokio::test]
async fn a_commit_that_failed_is_not_nothing_to_do() {
    let gateway = Gateway::start(vec![started("broken"), completed("tok-2")]).await;
    assert_eq!(run(&gateway).await, (status::COMPLETED, 1));
    assert_eq!(
        gateway.receipts(),
        [json!(["tok-1", 1, {"status": "failed", "notes": "git_action.failed"}])]
    );
}

/// Only a commit has it: the same note from another git action is a failure like any other.
#[tokio::test]
async fn another_git_action_never_has_the_outcome() {
    let mut step = commit_stage("save_it", 1);
    step["exact_calls"][0]["action_key"] = json!("status");
    let gateway = Gateway::start(vec![started_with(step), completed("tok-2")]).await;
    assert_eq!(run(&gateway).await, (status::COMPLETED, 1));
    assert_eq!(gateway.receipts(), [json!(["tok-1", 1, failed()])]);
}

/// A receipt kept for one step is not sent for another one, whatever its run token.
#[tokio::test]
async fn a_receipt_kept_for_another_step_is_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(BrainStore::open_in_memory().unwrap());
    let exec = NothingToCommit::new();
    let gateway = Gateway::start(vec![started("made"), completed("tok-2")]).await;
    let driver = driver(dir.path(), &gateway, store.clone(), exec.clone());
    let (s, _) = driver.start(&start_request()).await.unwrap();
    let other = serde_json::from_value(failed()).unwrap();
    store.keep_resend(RUN, 7, &other).unwrap();
    let ended = driver.drive(s.run_id, s.run_token, s.directive, 0).await;
    assert_eq!((ended.status(), exec.calls()), (status::COMPLETED, 1));
    assert_eq!(
        gateway.receipts(),
        [json!(["tok-1", 1, {"status": "succeeded", "action_outcome": "done"}])]
    );
}

/// A gateway rolled back in the middle of a run: the step is reported again once, without the
/// value, and the run goes on. Each later step goes by its own list: one that still names the
/// value has its own first try, and one that no longer does gets the failed receipt at once.
#[tokio::test]
async fn a_gateway_that_refuses_the_value_gets_the_failed_receipt_and_the_run_goes_on() {
    let gateway = Gateway::start(vec![
        started("save_it"),
        refused(),
        next(
            "tok-2",
            json!({"kind": "execute", "body": commit_stage("save_it", 2)}),
        ),
        refused(),
        next(
            "tok-3",
            json!({"kind": "execute", "body": commit_stage_accepting("save_it", 3, None)}),
        ),
        next(
            "tok-4",
            json!({"kind": "execute", "body": commit_stage("made", 4)}),
        ),
        completed("tok-5"),
    ])
    .await;
    assert_eq!(run(&gateway).await, (status::COMPLETED, 4));
    assert_eq!(
        gateway.receipts(),
        [
            json!(["tok-1", 1, nothing_to_do()]),
            json!(["tok-1", 1, failed()]),
            json!(["tok-2", 2, nothing_to_do()]),
            json!(["tok-2", 2, failed()]),
            json!(["tok-3", 3, failed()]),
            json!(["tok-4", 4, {"status": "succeeded", "action_outcome": "done"}]),
        ]
    );
}

#[tokio::test]
async fn any_other_refusal_stays_an_error_and_is_not_sent_again() {
    // (stage, announced on the step, the gateway's answers, receipts sent)
    for (stage, announced, answers, sent) in [
        // A 400 to a receipt without the value.
        ("made", true, vec![refused()], 1),
        ("save_it", false, vec![refused()], 1),
        // A second 400: the receipt without the value is refused too.
        ("save_it", true, vec![refused(), refused()], 2),
        // A 400 about something else in the receipt.
        (
            "save_it",
            true,
            vec![Reply::Answer(
                400,
                json!({"code": "invalid_report", "message": "x"}),
            )],
            1,
        ),
        // Not a 400.
        (
            "save_it",
            true,
            vec![Reply::Answer(
                409,
                json!({"code": "conflict", "message": "x"}),
            )],
            1,
        ),
    ] {
        let accepts = announced.then(|| json!(["nothing_to_do"]));
        let mut script = vec![started_with(commit_stage_accepting(stage, 1, accepts))];
        script.extend(answers);
        let gateway = Gateway::start(script).await;
        let (ended, calls) = run(&gateway).await;
        assert_eq!((ended, calls), (status::FAILED, 1), "{stage} {announced}");
        assert_eq!(gateway.receipts().len(), sent, "{stage} {announced}");
    }
}

/// Tamma is killed after the 400, with the second receipt on its way. A new driver on the same
/// folder, given the same step, reports it without the value: it neither sends the refused
/// value again nor runs the step (and so its commit) again.
#[tokio::test]
async fn a_stop_between_the_refusal_and_the_resend_loses_nothing_and_repeats_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(vec![
        started("save_it"),
        refused(),
        Reply::Hang,
        next(
            "tok-2",
            json!({"kind": "execute", "body": commit_stage("save_it", 2)}),
        ),
        completed("tok-3"),
    ])
    .await;
    {
        let store = Arc::new(BrainStore::open(dir.path()).unwrap());
        let exec = NothingToCommit::new();
        let first = driver(dir.path(), &gateway, store, exec.clone());
        let (s, _) = first.start(&start_request()).await.unwrap();
        tokio::select! {
            ended = first.drive(s.run_id, s.run_token, s.directive, 0) => {
                panic!("the run ended before the stop: {ended:?}")
            }
            () = gateway.hung.notified() => {}
        }
        assert_eq!(exec.calls(), 1);
    }

    // The restart.
    let store = Arc::new(BrainStore::open(dir.path()).unwrap());
    assert_eq!(store.interrupt_live_runs().unwrap(), 1);
    let row = store.run(RUN).unwrap().unwrap();
    let step: StepDirective = serde_json::from_value(commit_stage("save_it", 1)).unwrap();
    let exec = NothingToCommit::new();
    let second = driver(dir.path(), &gateway, store.clone(), exec.clone());
    let ended = second
        .drive(RUN.into(), row.run_token.unwrap(), step, 0)
        .await;

    assert_eq!(ended.status(), status::COMPLETED);
    assert_eq!(
        gateway.receipts(),
        [
            json!(["tok-1", 1, nothing_to_do()]),
            json!(["tok-1", 1, failed()]),
            json!(["tok-1", 1, failed()]),
            // The next step is its own: it ran, and nothing kept for step 1 is sent for it.
            json!(["tok-2", 2, nothing_to_do()]),
        ]
    );
    assert_eq!(
        exec.calls(),
        1,
        "only the second step ran after the restart"
    );
    assert_eq!(store.kept_resend(RUN, 1).unwrap(), None);
}
