//! End-to-end component tests for explicit `StepDirective.reads_stages` forwarding through
//! [`DaemonExecutor::execute`]:
//! - Reproduces the legacy role-based gap (researcher output dropped for a devops step when
//!   `reads_stages` is absent) and proves `reads_stages` delivers the local output on device.
//! - Verifies missing or truncated stage outputs stop mutating steps closed
//!   (`inputs.stage_missing` / `inputs.stage_truncated`) while allowing read-only steps to
//!   continue with an explicit note.
//! - Verifies loop-backs read the latest completed attempt and malformed lists fail closed.

use super::triage_run::{reply, world};
use super::*;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_brain_client::driver::{CallStatus, ExactCallExecutor, StepContext};
use tamma_brain_client::protocol::{ExactCall, ModelTier, Role, StepDirective};
use tokio_util::sync::CancellationToken;

fn directive_for(
    step_seq: u32,
    stage_id: &str,
    role: Role,
    allowed_tools: &[&str],
    reads_stages: &[&str],
) -> StepDirective {
    StepDirective {
        step_id: format!("step-{stage_id}-{step_seq}"),
        step_seq,
        stage_id: stage_id.to_owned(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("## {stage_id}\nMade-up test brief."),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role,
            tier: ModelTier::Balanced,
            allowed_tools: allowed_tools.iter().map(|s| (*s).to_owned()).collect(),
            max_turns: Some(4),
            skill: None,
        }],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-reads-stages".into(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        reads_stages: reads_stages.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn enable_researcher_and_devops_roles(hub: &ProviderHub) {
    let entries = json!([{"instance_id": "local", "model": "opus"}]);
    hub.set_roles(
        serde_json::from_value(json!({"roles": [
            {"role": "architect", "entries": entries},
            {"role": "reviewer", "entries": entries},
            {"role": "orchestrator", "entries": entries},
            {"role": "developer", "entries": entries},
            {"role": "product_owner", "entries": entries},
            {"role": "tester", "entries": entries},
            {"role": "pentester", "entries": entries},
            {"role": "devops", "entries": entries},
            {"role": "researcher", "entries": entries},
        ]}))
        .unwrap(),
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn researcher_output_reaches_devops_step_via_reads_stages_and_never_leaves_device() {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    let exec = w.executor("#42");
    let cancel = CancellationToken::new();
    let canary_v1 = "CANARY_RESEARCHER_FINDING_9042";
    let canary_v2 = "CANARY_RESEARCHER_FINDING_LOOP_9043";

    // Step 1: Researcher produces findings saved locally on this computer.
    w.account.next_turn_from(move |_| reply(canary_v1.into()));
    let understand = directive_for(1, "understand", Role::Researcher, &["read"], &[]);
    let out1 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-1",
                depth: 0,
                directive: &understand,
                cancel: &cancel,
            },
            &understand.exact_calls[0],
        )
    });
    assert_eq!(out1.status, CallStatus::Succeeded);

    // Step 2a (reproduces the legacy gap): without `reads_stages`, a Devops step does NOT
    // receive the Researcher stage's output.
    let seen_legacy = Arc::new(Mutex::new(String::new()));
    let seen_legacy_c = Arc::clone(&seen_legacy);
    w.account.next_turn_from(move |req| {
        *seen_legacy_c.lock().unwrap() = req.input.clone();
        reply("legacy check done".into())
    });
    let devops_legacy = directive_for(2, "check_legacy", Role::Devops, &["read"], &[]);
    let out_legacy = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-1",
                depth: 0,
                directive: &devops_legacy,
                cancel: &cancel,
            },
            &devops_legacy.exact_calls[0],
        )
    });
    assert_eq!(out_legacy.status, CallStatus::Succeeded);
    assert!(
        !seen_legacy.lock().unwrap().contains(canary_v1),
        "without reads_stages, legacy role lookup should not pass researcher output to devops"
    );

    // Step 2b: with `reads_stages: ["understand"]`, the mutating Devops step receives the
    // exact local findings while zero text leaves in the receipt outcome.
    let seen_explicit = Arc::new(Mutex::new(String::new()));
    let seen_explicit_c = Arc::clone(&seen_explicit);
    w.account.next_turn_from(move |req| {
        *seen_explicit_c.lock().unwrap() = req.input.clone();
        reply("applied plan safely".into())
    });
    let devops_apply = directive_for(3, "apply", Role::Devops, &["read", "edit"], &["understand"]);
    let out_apply = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-1",
                depth: 0,
                directive: &devops_apply,
                cancel: &cancel,
            },
            &devops_apply.exact_calls[0],
        )
    });
    assert_eq!(out_apply.status, CallStatus::Succeeded);
    let prompt = seen_explicit.lock().unwrap().clone();
    assert!(
        prompt.contains(canary_v1) && prompt.contains("<tamma-stage-output untrusted=\"true\">"),
        "devops step must receive researcher output via reads_stages:\n{prompt}"
    );
    assert!(
        out_apply
            .note
            .as_deref()
            .is_none_or(|n| !n.contains(canary_v1)),
        "receipt note must never carry local step output"
    );

    // Step 3 (loop-back): a newer attempt of `understand` supersedes the older output.
    w.account.next_turn_from(move |_| reply(canary_v2.into()));
    let understand_v2 = directive_for(4, "understand", Role::Researcher, &["read"], &[]);
    let out_v2 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-1",
                depth: 0,
                directive: &understand_v2,
                cancel: &cancel,
            },
            &understand_v2.exact_calls[0],
        )
    });
    assert_eq!(out_v2.status, CallStatus::Succeeded);

    let seen_loop = Arc::new(Mutex::new(String::new()));
    let seen_loop_c = Arc::clone(&seen_loop);
    w.account.next_turn_from(move |req| {
        *seen_loop_c.lock().unwrap() = req.input.clone();
        reply("re-applied".into())
    });
    let devops_loop = directive_for(5, "apply", Role::Devops, &["read"], &["understand"]);
    let out_loop = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-1",
                depth: 0,
                directive: &devops_loop,
                cancel: &cancel,
            },
            &devops_loop.exact_calls[0],
        )
    });
    assert_eq!(out_loop.status, CallStatus::Succeeded);
    let loop_prompt = seen_loop.lock().unwrap().clone();
    assert!(
        loop_prompt.contains(canary_v2) && !loop_prompt.contains(canary_v1),
        "loop-back must read only the latest completed attempt:\n{loop_prompt}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_stages_stops_mutating_step_on_missing_or_truncated_output_and_notes_read_only_step()
{
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    let exec = w.executor_with_a_confirmed_check("#43");
    let cancel = CancellationToken::new();

    // 1. Missing stage on a read-only step: continues with an explicit note.
    let seen_ro = Arc::new(Mutex::new(String::new()));
    let seen_ro_c = Arc::clone(&seen_ro);
    w.account.next_turn_from(move |req| {
        *seen_ro_c.lock().unwrap() = req.input.clone();
        reply("read-only handled missing stage".into())
    });
    let ro_missing = directive_for(1, "inspect", Role::Devops, &["read"], &["never_ran"]);
    let out_ro = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-2",
                depth: 0,
                directive: &ro_missing,
                cancel: &cancel,
            },
            &ro_missing.exact_calls[0],
        )
    });
    assert_eq!(out_ro.status, CallStatus::Succeeded);
    let ro_prompt = seen_ro.lock().unwrap().clone();
    assert!(
        ro_prompt.contains("never_ran") && ro_prompt.contains("NOT AVAILABLE"),
        "read-only step must receive explicit missing-stage note:\n{ro_prompt}"
    );

    // 2. Missing stage on mutating steps (`edit` and `bash`): stops closed with
    // `inputs.stage_missing` without invoking the provider account.
    for (seq, stage, tools) in [
        (2, "apply_edit", &["read", "edit"][..]),
        (3, "apply_bash", &["bash"][..]),
    ] {
        let mut_missing = directive_for(seq, stage, Role::Devops, tools, &["never_ran"]);
        let out_mut = tokio::task::block_in_place(|| {
            exec.execute(
                &StepContext {
                    run_id: "run-rs-2",
                    depth: 0,
                    directive: &mut_missing,
                    cancel: &cancel,
                },
                &mut_missing.exact_calls[0],
            )
        });
        assert_eq!(out_mut.status, CallStatus::Blocked, "{stage}");
        assert_eq!(
            out_mut.note.as_deref(),
            Some("inputs.stage_missing"),
            "{stage}"
        );
    }

    // 3. Truncated output (> 64 KiB): read-only step continues with a truncation warning;
    // mutating step stops closed with `inputs.stage_truncated`.
    let huge = "Z".repeat(tamma_workflows::cloud_inputs::MAX_TEXT + 1024);
    w.account.next_turn_from(move |_| reply(huge.clone()));
    let big_stage = directive_for(4, "big_scan", Role::Researcher, &["read"], &[]);
    let out_big = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-2",
                depth: 0,
                directive: &big_stage,
                cancel: &cancel,
            },
            &big_stage.exact_calls[0],
        )
    });
    assert_eq!(out_big.status, CallStatus::Succeeded);

    let seen_trunc = Arc::new(Mutex::new(String::new()));
    let seen_trunc_c = Arc::clone(&seen_trunc);
    w.account.next_turn_from(move |req| {
        *seen_trunc_c.lock().unwrap() = req.input.clone();
        reply("read-only noted truncation".into())
    });
    let ro_trunc = directive_for(5, "review_big", Role::Devops, &["read"], &["big_scan"]);
    let out_ro_trunc = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-2",
                depth: 0,
                directive: &ro_trunc,
                cancel: &cancel,
            },
            &ro_trunc.exact_calls[0],
        )
    });
    assert_eq!(out_ro_trunc.status, CallStatus::Succeeded);
    let trunc_prompt = seen_trunc.lock().unwrap().clone();
    assert!(
        trunc_prompt.contains("big_scan") && trunc_prompt.contains("TRUNCATED"),
        "read-only step must see explicit truncation warning:\n{trunc_prompt}"
    );

    let mut_trunc = directive_for(
        6,
        "apply_big",
        Role::Devops,
        &["read", "edit"],
        &["big_scan"],
    );
    let out_mut_trunc = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-2",
                depth: 0,
                directive: &mut_trunc,
                cancel: &cancel,
            },
            &mut_trunc.exact_calls[0],
        )
    });
    assert_eq!(out_mut_trunc.status, CallStatus::Blocked);
    assert_eq!(
        out_mut_trunc.note.as_deref(),
        Some("inputs.stage_truncated")
    );

    // 4. Malformed `reads_stages` (self-reference): stops closed with `inputs.invalid_reads_stages`.
    let self_ref = directive_for(7, "self_step", Role::Devops, &["read"], &["self_step"]);
    let out_bad = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-rs-2",
                depth: 0,
                directive: &self_ref,
                cancel: &cancel,
            },
            &self_ref.exact_calls[0],
        )
    });
    assert_eq!(out_bad.status, CallStatus::Blocked);
    assert_eq!(out_bad.note.as_deref(), Some("inputs.invalid_reads_stages"));
}
