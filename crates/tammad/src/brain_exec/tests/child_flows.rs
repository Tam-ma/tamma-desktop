//! Child flows (`spawn_sub_workflows`) through the real Brain-client driver and
//! [`DaemonExecutor`], against the loopback mock Brain and a scripted provider account.
//!
//! Results pass both ways on this computer, and never leave it:
//! - **Parent to child:** a child gets its fixed `inputs` and the outputs of the caller's
//!   stages it names (`SubWorkflowSpawn.reads_stages`), next to its own `reads_stages`.
//! - **Child to parent:** a later stage of the caller reads the child's final output under the
//!   caller's stage id, and so does a later child.
//! - A child that names a stage with no saved output never runs a step that changes something
//!   without it (`inputs.stage_missing`); a read-only step is told it is not available.
//! - After a restart while a child runs, the next run reads its own outputs, never the old run's.
//! - A `for_each` result names each child by its number, and one that did not complete makes
//!   the result incomplete, so an editing step stops on it.
//! - A parent step stopped by a restart after the children ended finds their results under
//!   the same run id.

use super::reads_stages::{directive_for, enable_researcher_and_devops_roles};
use super::triage_run::{reply, world, World};
use super::*;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use tamma_brain_client::mock::{MockChildFlow, MockSubFlowStage};
use tamma_brain_client::protocol::{Role, StepDirective};

const PARENT: &str = "made-up-parent-flow";

/// The briefs each stage's turn got, in order.
type Briefs = Arc<StdMutex<Vec<(String, String)>>>;

/// A child step whose brief is filled locally from the child's inputs.
fn filled(mut d: StepDirective, template: &str) -> StepDirective {
    d.brief_fill = Some(json!({ "fill": template }));
    d
}

/// The made-up flows: the parent's `gather`, its child `understand` (reads `gather`, takes
/// `target`, then reads its own `look`), its child `verify` (reads `understand`), and the
/// parent's `write` (reads both children, and changes files).
fn install_flows(w: &World) {
    w.mock.set_playbook_directives(
        PARENT,
        vec![
            directive_for(1, "gather", Role::Researcher, &["read"], &[]),
            directive_for(2, "understand", Role::Researcher, &[], &[]),
            directive_for(3, "verify", Role::Researcher, &[], &[]),
            directive_for(
                4,
                "write",
                Role::Developer,
                &["read", "edit"],
                &["understand", "verify"],
            ),
        ],
    );
    w.mock.set_flow_child(
        PARENT,
        "understand",
        MockChildFlow {
            workflow_id: "made-up-understand".into(),
            inputs: Some(BTreeMap::from([("target".to_owned(), json!("docs"))])),
            reads_stages: vec!["gather".into()],
            escalates: false,
            steps: vec![
                filled(
                    directive_for(1, "look", Role::Researcher, &["read", "edit"], &[]),
                    "## look\nLook at {input.target}.",
                ),
                directive_for(2, "sum", Role::Researcher, &["read"], &["look"]),
            ],
        },
    );
    w.mock.set_flow_child(
        PARENT,
        "verify",
        MockChildFlow {
            workflow_id: "made-up-verify".into(),
            inputs: None,
            reads_stages: vec!["understand".into()],
            escalates: false,
            steps: vec![directive_for(
                1,
                "check",
                Role::Researcher,
                &["read", "edit"],
                &[],
            )],
        },
    );
}

/// What each stage answers in round `round`: `<STAGE>-OUT-<round>`.
fn out(stage: &str, round: usize) -> String {
    format!("{}-OUT-{round}", stage.to_ascii_uppercase())
}

/// Queues `stages.len()` turns that each record their brief and answer [`out`].
fn script_turns(w: &World, briefs: &Briefs, round: &Arc<AtomicUsize>, stages: usize) {
    for _ in 0..stages {
        let (briefs, round) = (briefs.clone(), round.clone());
        w.account.next_turn_from(move |req| {
            let stage = stage_of(&req.input);
            briefs
                .lock()
                .unwrap()
                .push((stage.clone(), req.input.clone()));
            reply(out(&stage, round.load(Ordering::SeqCst)))
        });
    }
}

/// The stages of the made-up flows; each brief has a `## <stage>` line.
const STAGES: [&str; 10] = [
    "gather", "look", "sum", "check", "write", "peek", "part1", "part2", "part3", "report",
];

/// The stage a turn is for: the first `## <stage>` line of its input (earlier outputs never
/// hold one).
fn stage_of(input: &str) -> String {
    input
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .map(str::trim)
        .find(|s| STAGES.contains(s))
        .unwrap_or("?")
        .to_owned()
}

fn brief<'a>(briefs: &'a [(String, String)], stage: &str) -> &'a str {
    let found: Vec<&str> = briefs
        .iter()
        .filter(|(s, _)| s == stage)
        .map(|(_, b)| b.as_str())
        .collect();
    assert_eq!(found.len(), 1, "one turn of {stage}: {briefs:#?}");
    found[0]
}

async fn run(w: &World, exec: Arc<DaemonExecutor>) -> serde_json::Value {
    let params = serde_json::from_value(json!({
        "workflow_id": PARENT,
        "issue": {"title": "Made-up child flow run", "summary": "made up"},
        "wait": true,
    }))
    .unwrap();
    w.svc.run_from_chat(params, exec).await.unwrap()
}

/// What of `brief` is outside every `<tamma-stage-output …>` fence: step outputs reach a
/// turn only as fenced, untrusted data.
fn outside_fences(brief: &str) -> String {
    let (open, close) = (
        "<tamma-stage-output untrusted=\"true\">",
        "</tamma-stage-output>",
    );
    let mut rest = brief;
    let mut outside = String::new();
    while let Some(at) = rest.find(open) {
        outside.push_str(&rest[..at]);
        let after = &rest[at + open.len()..];
        let end = after.find(close).expect("a fence is closed");
        rest = &after[end + close.len()..];
    }
    outside.push_str(rest);
    outside
}

/// `brief` holds each of `texts`, and only inside a stage-output fence.
fn assert_fenced(brief: &str, texts: &[String]) {
    let outside = outside_fences(brief);
    for text in texts {
        assert!(brief.contains(text.as_str()), "{text} is given:\n{brief}");
        assert!(
            !outside.contains(text.as_str()),
            "{text} is given only as fenced data:\n{brief}"
        );
    }
}

/// No step output, and no input text, reached the Brain.
fn assert_outputs_stay_local(w: &World, rounds: &[usize]) {
    let wire = serde_json::to_string(&w.mock.request_bodies()).unwrap();
    for round in rounds {
        for stage in ["gather", "look", "sum", "check", "write"] {
            assert!(
                !wire.contains(&out(stage, *round)),
                "{stage} output left this computer"
            );
        }
    }
    assert!(!wire.contains("Look at docs"), "the filled brief left");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_flows_read_the_callers_stages_and_the_caller_reads_their_results() {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    install_flows(&w);
    let briefs: Briefs = Arc::default();
    let round = Arc::new(AtomicUsize::new(1));
    script_turns(&w, &briefs, &round, 5);

    let result = run(&w, w.plain_executor(w.work())).await;
    assert_eq!(result["status"], "completed", "{result}");
    assert!(w.mock.fan_in_verified(), "each child was reported");

    let briefs = briefs.lock().unwrap().clone();
    let order: Vec<&str> = briefs.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(order, ["gather", "look", "sum", "check", "write"]);

    // Every output a step reads is fenced as untrusted data, the caller's and the child's.
    assert_fenced(brief(&briefs, "look"), &[out("gather", 1)]);
    assert_fenced(brief(&briefs, "sum"), &[out("look", 1), out("gather", 1)]);
    assert_fenced(brief(&briefs, "check"), &[out("sum", 1)]);
    assert_fenced(brief(&briefs, "write"), &[out("sum", 1), out("check", 1)]);

    // Parent to child: the child's first step has its fixed input and the caller's `gather`.
    let look = brief(&briefs, "look");
    assert!(look.contains("Look at docs."), "the child's input:\n{look}");
    assert!(
        look.contains(&out("gather", 1)),
        "the child reads the caller's stage `gather`:\n{look}"
    );
    // The child's own `reads_stages` still work, next to the caller's stages.
    let sum = brief(&briefs, "sum");
    assert!(sum.contains(&out("look", 1)), "own stage:\n{sum}");
    assert!(sum.contains(&out("gather", 1)), "caller's stage:\n{sum}");

    // A later child reads the earlier child's result under the caller's stage id.
    let check = brief(&briefs, "check");
    assert!(
        check.contains(&out("sum", 1)),
        "the second child reads `understand`, the first child's final output:\n{check}"
    );

    // Child to parent: the caller's later stage reads both children's results.
    let write = brief(&briefs, "write");
    assert!(
        write.contains(&out("sum", 1)) && write.contains(&out("check", 1)),
        "the caller reads `understand` and `verify`:\n{write}"
    );
    assert!(
        !write.contains("NOT AVAILABLE"),
        "every stage `write` names is there:\n{write}"
    );
    assert_outputs_stay_local(&w, &[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_without_a_named_callers_output_never_changes_anything() {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    w.mock.set_playbook_directives(
        PARENT,
        vec![
            directive_for(1, "gather", Role::Researcher, &["read"], &[]),
            directive_for(2, "understand", Role::Researcher, &[], &[]),
        ],
    );
    // `skipped` is a stage of the caller that never saved an output (the cell still names
    // it, so the client sees it is missing).
    w.mock.set_flow_child(
        PARENT,
        "understand",
        MockChildFlow {
            workflow_id: "made-up-understand".into(),
            inputs: None,
            reads_stages: vec!["skipped".into()],
            escalates: false,
            steps: vec![
                directive_for(1, "look", Role::Researcher, &["read", "edit"], &[]),
                directive_for(2, "peek", Role::Researcher, &["read"], &[]),
            ],
        },
    );
    let briefs: Briefs = Arc::default();
    let round = Arc::new(AtomicUsize::new(1));
    script_turns(&w, &briefs, &round, 2);

    let result = run(&w, w.plain_executor(w.work())).await;
    // The made-up cell goes on past a blocked step (the real one routes it).
    assert_eq!(result["status"], "completed", "{result}");
    let briefs = briefs.lock().unwrap().clone();
    let order: Vec<&str> = briefs.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        order,
        ["gather", "peek"],
        "the editing step `look` never ran without `skipped`"
    );
    let receipts = w.mock.receipts();
    assert!(
        receipts
            .iter()
            .any(|r| r["status"] == "blocked" && r.to_string().contains("inputs.stage_missing")),
        "the editing step stopped with a coded reason: {receipts:?}"
    );
    let peek = brief(&briefs, "peek");
    assert!(
        peek.contains("Output of the calling flow's stage 'skipped'")
            && peek.contains("NOT AVAILABLE"),
        "a read-only step is told the caller's stage is not available:\n{peek}"
    );
}

/// A stop while a child runs. Today the work engine then starts a fresh continuation run on
/// the same local work run, and so it does after #1094 too: `/workflows/active` lists no
/// children, so a run stopped in a child is not resumed. This test starts that next run by
/// hand (`run_from_chat`), as the engine's continuation does, and does not drive the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_restart_while_a_child_runs_results_still_pass_both_ways() {
    let mut w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    install_flows(&w);
    let row = w.work();
    let briefs: Briefs = Arc::default();
    let round = Arc::new(AtomicUsize::new(1));

    // Run 1: `gather`, then the daemon stops while the child's first turn runs.
    script_turns(&w, &briefs, &round, 1);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    {
        let (briefs, round) = (briefs.clone(), round.clone());
        w.account.next_turn_from(move |req| {
            let stage = stage_of(&req.input);
            briefs
                .lock()
                .unwrap()
                .push((stage.clone(), req.input.clone()));
            let _ = started_tx.send(());
            // The turn is still running when the daemon stops.
            std::thread::sleep(std::time::Duration::from_millis(500));
            reply(out(&stage, round.load(Ordering::SeqCst)))
        });
    }
    let exec = w.plain_executor(row.clone());
    let (first, ()) = tokio::join!(run(&w, exec), async {
        started_rx.await.unwrap();
        w.svc.shutdown(std::time::Duration::from_secs(20)).await;
    });
    assert_ne!(first["status"], "completed", "{first}");
    assert_eq!(
        briefs
            .lock()
            .unwrap()
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>(),
        ["gather", "look"]
    );

    // The next daemon: the Brain client opens again, and the work goes on in a new run on
    // the same local work run.
    w.restart_brain().await;
    briefs.lock().unwrap().clear();
    round.store(2, Ordering::SeqCst);
    script_turns(&w, &briefs, &round, 5);
    let second = run(&w, w.plain_executor(row)).await;
    assert_eq!(second["status"], "completed", "{second}");

    let briefs = briefs.lock().unwrap().clone();
    let look = brief(&briefs, "look");
    assert!(
        look.contains(&out("gather", 2)) && !look.contains(&out("gather", 1)),
        "the new child reads the new run's `gather`, never the stopped run's:\n{look}"
    );
    let check = brief(&briefs, "check");
    assert!(
        check.contains(&out("sum", 2)) && !check.contains(&out("look", 1)),
        "{check}"
    );
    let write = brief(&briefs, "write");
    assert!(
        write.contains(&out("sum", 2)) && write.contains(&out("check", 2)),
        "the caller reads the new children's results:\n{write}"
    );
    assert!(
        !write.contains(&out("look", 1)) && !write.contains("NOT AVAILABLE"),
        "{write}"
    );
    assert_outputs_stay_local(&w, &[1, 2]);
}

/// A child of a `for_each` stage, with one step `stage`.
fn part(stage: &str, escalates: bool) -> MockChildFlow {
    MockChildFlow {
        workflow_id: "made-up-part".into(),
        inputs: None,
        reads_stages: Vec::new(),
        escalates,
        steps: vec![directive_for(1, stage, Role::Researcher, &["read"], &[])],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_for_each_result_names_each_child_and_marks_one_that_did_not_complete() {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    w.mock.set_playbook_directives(
        PARENT,
        vec![
            directive_for(1, "gather", Role::Researcher, &["read"], &[]),
            directive_for(2, "parts", Role::Researcher, &[], &[]),
            directive_for(3, "report", Role::Researcher, &["read"], &["parts"]),
            directive_for(4, "write", Role::Developer, &["read", "edit"], &["parts"]),
        ],
    );
    // Child 2 of 3 escalates after its step saved an output; the stage goes on past it.
    w.mock.set_flow_children(
        PARENT,
        "parts",
        MockSubFlowStage {
            children: vec![
                part("part1", false),
                part("part2", true),
                part("part3", false),
            ],
            continue_on_error: true,
        },
    );
    let briefs: Briefs = Arc::default();
    let round = Arc::new(AtomicUsize::new(1));
    script_turns(&w, &briefs, &round, 5);

    let result = run(&w, w.plain_executor(w.work())).await;
    assert_eq!(result["status"], "completed", "{result}");
    let briefs = briefs.lock().unwrap().clone();
    let order: Vec<&str> = briefs.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(
        order,
        ["gather", "part1", "part2", "part3", "report"],
        "the editing step `write` never ran on an incomplete result"
    );

    let report = brief(&briefs, "report");
    assert_fenced(report, &[out("part1", 1), out("part3", 1)]);
    let at = |text: &str| {
        report
            .find(text)
            .unwrap_or_else(|| panic!("{text}:\n{report}"))
    };
    // Each result under its own child's number, child 3 still the third.
    assert!(at("Result of child 1 of 3:") < at(&out("part1", 1)));
    assert!(at("Result of child 3 of 3:") < at(&out("part3", 1)));
    assert!(
        report.contains("Result of child 2 of 3:\nNOT AVAILABLE"),
        "the child that escalated is named as missing:\n{report}"
    );
    assert!(
        !report.contains(&out("part2", 1)),
        "an escalated child's output is not a result:\n{report}"
    );
    let receipts = w.mock.receipts();
    assert!(
        receipts
            .iter()
            .any(|r| r["status"] == "blocked" && r.to_string().contains("inputs.stage_truncated")),
        "the editing step stopped on the incomplete result: {receipts:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_parent_step_stopped_by_a_restart_reads_the_children_under_the_same_run() {
    let mut w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    install_flows(&w);
    let row = w.work();
    let briefs: Briefs = Arc::default();
    let round = Arc::new(AtomicUsize::new(1));
    script_turns(&w, &briefs, &round, 4);
    // The daemon stops while the parent's `write` runs, after both children ended.
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    w.account.next_turn_from(move |_| {
        let _ = started_tx.send(());
        std::thread::sleep(std::time::Duration::from_millis(500));
        reply("cut off".into())
    });
    let (first, ()) = tokio::join!(run(&w, w.plain_executor(row.clone())), async {
        started_rx.await.unwrap();
        w.svc.shutdown(std::time::Duration::from_secs(20)).await;
    });
    assert_ne!(first["status"], "completed", "{first}");
    let parent = first["run_id"]
        .as_str()
        .expect("the parent's run id")
        .to_owned();

    // What a resume of the same run (#1094) needs from here: after the restart, a new
    // executor on the same work run hands `write` the children's results under that run id.
    w.restart_brain().await;
    let exec = w.plain_executor(row);
    let seen: Briefs = Arc::default();
    script_turns(&w, &seen, &round, 1);
    let write = directive_for(
        4,
        "write",
        Role::Developer,
        &["read", "edit"],
        &["understand", "verify"],
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let outcome = tokio::task::block_in_place(|| {
        exec.execute(
            &tamma_brain_client::driver::StepContext {
                run_id: &parent,
                depth: 0,
                directive: &write,
                cancel: &cancel,
            },
            &write.exact_calls[0],
        )
    });
    assert_eq!(
        outcome.status,
        tamma_brain_client::driver::CallStatus::Succeeded,
        "{:?}",
        outcome.note
    );
    let seen = seen.lock().unwrap().clone();
    assert_fenced(brief(&seen, "write"), &[out("sum", 1), out("check", 1)]);
}

#[test]
fn an_executor_without_a_store_never_hands_a_child_its_callers_stages() {
    let exec = DaemonExecutor::new(
        None,
        None,
        Weak::new(),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let err = exec
        .link_child_reads("p", "c", &["gather".to_owned()])
        .unwrap_err();
    assert_eq!(err.stable_code(), "BRAIN.LOCAL_STATE");
    // Nothing to keep the result in: a later step that names the stage finds it missing.
    exec.keep_child_result("p", "understand", 2, &[]).unwrap();
}
