//! A "local run" covers only programs the rules know stay on this computer.
//!
//! The Orchestrator's model maps a call the rules could not read, and the engine decides by
//! the levels of the actions it names. Before this change the model could name
//! `shell.run.local` (40) for a deploy CLI the command map does not list, and the engine ran
//! it, in a step with edit tools or without: a change outside this computer on the model's
//! word. A program run the rules read themselves (`node server.js`) is untouched: running and
//! testing apps never asks at the default dial (owner's rule), and below its level it goes the
//! normal way.
use super::judged_tests::{ask_at, ask_in, FakeJudge};
use super::*;

/// The model's list: one part, run locally.
const LOCAL_RUN: &str = r#"{"parts":[{"part":1,"actions":[{"action":"shell.run.local"}]}]}"#;

#[test]
fn a_deploy_the_model_calls_a_local_run_never_runs() {
    let run = Run::new();
    let judge = FakeJudge::new(LOCAL_RUN);
    run.judged_by(judge, Duration::from_secs(60));
    let mut ran = Vec::new();
    for (i, command) in ["flyctl deploy", "acme-cloud push --all"]
        .iter()
        .enumerate()
    {
        for edits in [false, true] {
            let req = bash(&format!("deploy-{i}-{edits}"), command);
            let workflow = format!("wf-local-run-{i}-{edits}");
            let stage = if edits { "implement" } else { "verify" };
            let (_, decision, a) = ask_in(&run, &workflow, stage, edits, &req);
            if decision.is_allow() || a["routing"]["judge"]["outcome"] == "allowed" {
                ran.push((*command, edits));
            }
        }
    }
    assert!(ran.is_empty(), "allowed on the model's word: {ran:?}");
}

#[test]
fn a_local_server_runs_at_the_default_dial_in_a_step_without_edit_tools() {
    let run = Run::new();
    let (judge, _release) = FakeJudge::held(LOCAL_RUN);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    std::fs::write(run.root_path().join("server.js"), "export {}\n").unwrap();
    let req = bash("server", "node server.js");
    let (turn, decision, a) = ask_in(&run, "wf-server-75", "verify", false, &req);
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a}");
    assert!(!carded(&turn, "server"), "the person was asked");
    assert_eq!(a["routing"]["answer"], "local_run", "{a}");
    // Below the run's level, it goes the normal way: the person, by the level, never an
    // Orchestrator allow.
    let level = a["level"].as_u64().unwrap();
    let dial = u8::try_from(level - 1).unwrap();
    let req = bash("server-low", "node server.js");
    let (_, decision, a) = ask_at(&run, "wf-server-low", "verify", false, &req, dial);
    assert!(!decision.is_allow(), "{a}");
    assert_eq!(a["routing"]["to"], "person", "{a}");
    assert_eq!(a["routing"]["rule"], "above_dial", "{a}");
    assert_eq!(judge.calls(), 0);
}
