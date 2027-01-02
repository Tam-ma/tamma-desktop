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
            timeout_ms: None,
        }],
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: 0,
        watermark_id: "wm-reads-stages".into(),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        reads_stages: reads_stages.iter().map(|s| (*s).to_owned()).collect(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_stages_enforces_cross_run_isolation_non_provider_calls_mixed_directives_and_no_workflow(
) {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    let exec = w.executor("#44");
    let cancel = CancellationToken::new();

    // Cross-crate constant parity (N7).
    assert_eq!(
        tamma_workflows::cloud_inputs::MAX_READS_STAGES,
        tamma_brain_client::protocol::limits::MAX_READS_STAGES
    );

    // B1: Output from run-A must NOT satisfy `reads_stages` for run-B (continuation or child).
    w.account.next_turn_from(|_| reply("RUN_A_FINDING".into()));
    let understand = directive_for(1, "understand", Role::Researcher, &["read"], &[]);
    let out1 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-A",
                depth: 0,
                directive: &understand,
                cancel: &cancel,
            },
            &understand.exact_calls[0],
        )
    });
    assert_eq!(out1.status, CallStatus::Succeeded);

    let apply_b = directive_for(2, "apply", Role::Devops, &["read", "edit"], &["understand"]);
    let out_b = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-B",
                depth: 0,
                directive: &apply_b,
                cancel: &cancel,
            },
            &apply_b.exact_calls[0],
        )
    });
    assert_eq!(out_b.status, CallStatus::Blocked);
    assert_eq!(out_b.note.as_deref(), Some("inputs.stage_missing"));

    // B4a: A standalone `GitAction` (`push`) with missing `reads_stages` stops closed.
    let mut git_only = directive_for(3, "deliver", Role::Devops, &["read"], &["never_ran"]);
    git_only.exact_calls = vec![ExactCall::GitAction {
        action_key: "push".into(),
        base_ref: None,
        allow_detached: None,
    }];
    let out_git = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-A",
                depth: 0,
                directive: &git_only,
                cancel: &cancel,
            },
            &git_only.exact_calls[0],
        )
    });
    assert_eq!(out_git.status, CallStatus::Blocked);
    assert_eq!(out_git.note.as_deref(), Some("inputs.stage_missing"));

    // B4b: Mixed directive (read-only ProviderTurn + mutating GitAction) stops BEFORE the
    // read-only turn runs when a declared stage is missing.
    let mut mixed = directive_for(4, "mixed_deliver", Role::Devops, &["read"], &["never_ran"]);
    mixed.exact_calls.push(ExactCall::GitAction {
        action_key: "commit".into(),
        base_ref: None,
        allow_detached: None,
    });
    let out_mixed = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-A",
                depth: 0,
                directive: &mixed,
                cancel: &cancel,
            },
            &mixed.exact_calls[0],
        )
    });
    assert_eq!(out_mixed.status, CallStatus::Blocked);
    assert_eq!(out_mixed.note.as_deref(), Some("inputs.stage_missing"));

    // B4c: All four desktop-triage bookkeeping write stages (including `split.create`) must
    // stop closed when a declared `reads_stages` output is missing, even with empty exact_calls
    // or a read-only turn.
    for (idx, stage_id) in [
        "triage.mark",
        "split.create",
        "labels.write",
        "triage.unmark",
    ]
    .iter()
    .enumerate()
    {
        let mut triage_dir = directive_for(
            20 + idx as u32,
            stage_id,
            Role::Orchestrator,
            &["read"],
            &["split.decompose"],
        );
        triage_dir.exact_calls.clear();
        let call = tamma_brain_client::driver::default_turn(&triage_dir);
        let out_triage = tokio::task::block_in_place(|| {
            exec.execute(
                &StepContext {
                    run_id: "run-A",
                    depth: 0,
                    directive: &triage_dir,
                    cancel: &cancel,
                },
                &call,
            )
        });
        assert_eq!(
            out_triage.status,
            CallStatus::Blocked,
            "triage bookkeeping stage {stage_id} must block on missing reads_stages"
        );
        assert_eq!(
            out_triage.note.as_deref(),
            Some("inputs.stage_missing"),
            "{stage_id}"
        );
    }

    // B4d: A VerifyGate with missing reads_stages also stops closed instead of ignoring it silently.
    let mut gate_dir = directive_for(30, "verify_step", Role::Tester, &["read"], &["never_ran"]);
    gate_dir.exact_calls = vec![ExactCall::VerifyGate {
        gate_id: "g1".into(),
        required_checks: vec!["tests".into()],
        checks: vec![],
    }];
    let out_gate = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-A",
                depth: 0,
                directive: &gate_dir,
                cancel: &cancel,
            },
            &gate_dir.exact_calls[0],
        )
    });
    assert_eq!(out_gate.status, CallStatus::Blocked);
    assert_eq!(out_gate.note.as_deref(), Some("inputs.stage_missing"));

    // B5: Workflow-less executor (standalone brain.run.start) validates malformed lists,
    // blocks mutating steps, and injects an explicit NOT AVAILABLE note on read-only steps.
    let standalone_dir = tempfile::tempdir().unwrap();
    let standalone = DaemonExecutor::new(
        Some(Arc::clone(&w.hub)),
        Some(standalone_dir.path().to_path_buf()),
        Arc::downgrade(&w.wf),
        None,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let bad_standalone = directive_for(1, "self_loop", Role::Devops, &["read"], &["self_loop"]);
    let out_bad_sa = tokio::task::block_in_place(|| {
        standalone.execute(
            &StepContext {
                run_id: "run-sa",
                depth: 0,
                directive: &bad_standalone,
                cancel: &cancel,
            },
            &bad_standalone.exact_calls[0],
        )
    });
    assert_eq!(out_bad_sa.status, CallStatus::Blocked);
    assert_eq!(
        out_bad_sa.note.as_deref(),
        Some("inputs.invalid_reads_stages")
    );

    let mut_standalone = directive_for(2, "mut_sa", Role::Devops, &["read", "edit"], &["missing"]);
    let out_mut_sa = tokio::task::block_in_place(|| {
        standalone.execute(
            &StepContext {
                run_id: "run-sa",
                depth: 0,
                directive: &mut_standalone,
                cancel: &cancel,
            },
            &mut_standalone.exact_calls[0],
        )
    });
    assert_eq!(out_mut_sa.status, CallStatus::Blocked);
    assert_eq!(out_mut_sa.note.as_deref(), Some("inputs.stage_missing"));

    let seen_sa = Arc::new(Mutex::new(String::new()));
    let seen_sa_c = Arc::clone(&seen_sa);
    w.account.next_turn_from(move |req| {
        *seen_sa_c.lock().unwrap() = req.input.clone();
        reply("standalone ro ok".into())
    });
    let ro_standalone = directive_for(3, "ro_sa", Role::Devops, &["read"], &["earlier_stage"]);
    let out_ro_sa = tokio::task::block_in_place(|| {
        standalone.execute(
            &StepContext {
                run_id: "run-sa",
                depth: 0,
                directive: &ro_standalone,
                cancel: &cancel,
            },
            &ro_standalone.exact_calls[0],
        )
    });
    assert_eq!(out_ro_sa.status, CallStatus::Succeeded);
    let sa_prompt = seen_sa.lock().unwrap().clone();
    assert!(
        sa_prompt.contains("earlier_stage") && sa_prompt.contains("NOT AVAILABLE"),
        "workflow-less read-only step must still receive explicit missing-stage note:\n{sa_prompt}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn specialized_drivers_and_coding_child_reject_reads_stages_and_omit_capability() {
    use tamma_brain_client::protocol::{
        Decision, RunContext, RunOrigin, SubWorkflowSpawn, CAPABILITY_READS_STAGES,
    };

    // B3: Debug, coding, and requirements start requests omit `reads_stages`.
    let ctx = RunContext {
        device_id: "dev".into(),
        thread_id: "thr".into(),
        project_id: Some("proj".into()),
        request_id: Some("req".into()),
        origin: RunOrigin::Chat,
    };
    let req_start = tamma_brain_client::requirements::start_request(ctx.clone(), "r1");
    assert!(
        req_start
            .capabilities
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|c| c == CAPABILITY_READS_STAGES),
        "desktop-requirements advertises reads_stages"
    );
    for wf_id in [
        tamma_brain_client::devruns::DESKTOP_DEBUG_WORKFLOW_ID,
        tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID,
    ] {
        let dev_start = tamma_brain_client::devruns::start_request(wf_id, ctx.clone(), &[], "r2");
        assert!(
            dev_start
                .capabilities
                .as_deref()
                .unwrap_or_default()
                .iter()
                .any(|c| c == CAPABILITY_READS_STAGES),
            "{wf_id} advertises reads_stages"
        );
    }

    // B3: Debug/coding pass valid `reads_stages` to the step and halt on invalid ones; the
    // requirements mapper passes its own earlier stages and halts on any other.
    let d_with_reads = directive_for(1, "step", Role::Developer, &["read"], &["prior"]);
    assert!(matches!(
        crate::brain_devruns::decision(
            tamma_workflows::devruns::Kind::Coding,
            Decision::Execute(d_with_reads.clone())),
        tamma_workflows::devruns::DevDecision::Execute { reads_stages, .. }
            if reads_stages == ["prior"]
    ));
    let d_reads_itself = directive_for(1, "step", Role::Developer, &["read"], &["step"]);
    assert!(matches!(
        crate::brain_devruns::decision(
            tamma_workflows::devruns::Kind::Coding,
            Decision::Execute(d_reads_itself)),
        tamma_workflows::devruns::DevDecision::Halt { code, .. }
            if code == "inputs.invalid_reads_stages"
    ));
    assert!(matches!(
        crate::brain_requirements::decision(Decision::Execute(d_with_reads.clone())),
        tamma_workflows::requirements::ReqDecision::Halt { code, .. }
            if code == "inputs.invalid_reads_stages"
    ));
    let write_reads = directive_for(
        1,
        "write",
        Role::ProductOwner,
        &["read"],
        &["assess", "ask"],
    );
    assert!(matches!(
        crate::brain_requirements::decision(Decision::Execute(write_reads)),
        tamma_workflows::requirements::ReqDecision::Execute { reads_stages, .. }
            if reads_stages == ["assess", "ask"]
    ));
    let write_reads_itself = directive_for(1, "write", Role::ProductOwner, &["read"], &["write"]);
    assert!(matches!(
        crate::brain_requirements::decision(Decision::Execute(write_reads_itself)),
        tamma_workflows::requirements::ReqDecision::Halt { code, .. }
            if code == "inputs.invalid_reads_stages"
    ));

    // B3: Coding child fails closed if parent's spawn directive carries `reads_stages`.
    let w = world().await;
    let exec = w.executor("#45");
    let cancel = CancellationToken::new();
    let spawn = SubWorkflowSpawn {
        child_run_id: "child-1".into(),
        child_run_token: "tok".into(),
        workflow_id: tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID.into(),
        role: Role::Developer,
        depth: 1,
        directive: d_with_reads,
        inputs: None,
        reads_stages: vec![],
        target: None,
    };
    let err =
        tokio::task::block_in_place(|| exec.run_child("parent-1", spawn, &cancel)).unwrap_err();
    assert!(
        matches!(err, tamma_brain_client::BrainClientError::Protocol(ref m) if m.contains("reads_stages")),
        "coding child must reject directive.reads_stages: {err:?}"
    );

    // Also fail closed when only the outer `SubWorkflowSpawn.reads_stages` is populated.
    let d_without_reads = directive_for(1, "implement", Role::Developer, &["read"], &[]);
    let spawn_outer = SubWorkflowSpawn {
        child_run_id: "child-2".into(),
        child_run_token: "tok".into(),
        workflow_id: tamma_brain_client::devruns::DESKTOP_CODING_WORKFLOW_ID.into(),
        role: Role::Developer,
        depth: 1,
        directive: d_without_reads,
        inputs: None,
        reads_stages: vec!["understand".into()],
        target: None,
    };
    let err_outer =
        tokio::task::block_in_place(|| exec.run_child("parent-1", spawn_outer, &cancel))
            .unwrap_err();
    assert!(
        matches!(err_outer, tamma_brain_client::BrainClientError::Protocol(ref m) if m.contains("reads_stages")),
        "coding child must reject outer spawn.reads_stages: {err_outer:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_local_output_save_fails_the_step_instead_of_leaving_stale_output() {
    let w = world().await;
    enable_researcher_and_devops_roles(&w.hub);
    let exec = w.executor("#46");
    let cancel = CancellationToken::new();

    // Attempt 1 succeeds and saves locally.
    w.account.next_turn_from(|_| reply("ATTEMPT_1_OK".into()));
    let u1 = directive_for(1, "understand", Role::Researcher, &["read"], &[]);
    let out1 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-save-fail",
                depth: 0,
                directive: &u1,
                cancel: &cancel,
            },
            &u1.exact_calls[0],
        )
    });
    assert_eq!(out1.status, CallStatus::Succeeded);

    // Make `receipts` writes (used by `inputs::keep`, prefix `inputs.kept.`) fail on attempt 2.
    let conn = rusqlite::Connection::open(&w.workflows_db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER block_keep_writes BEFORE INSERT ON receipts
         WHEN NEW.scope LIKE 'inputs.kept.%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;
         CREATE TRIGGER block_keep_updates BEFORE UPDATE ON receipts
         WHEN NEW.scope LIKE 'inputs.kept.%'
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();
    drop(conn);

    w.account
        .next_turn_from(|_| reply("ATTEMPT_2_UNSAVED".into()));
    let u2 = directive_for(2, "understand", Role::Researcher, &["read"], &[]);
    let out2 = tokio::task::block_in_place(|| {
        exec.execute(
            &StepContext {
                run_id: "run-save-fail",
                depth: 0,
                directive: &u2,
                cancel: &cancel,
            },
            &u2.exact_calls[0],
        )
    });
    assert_eq!(out2.status, CallStatus::Failed);
    assert_eq!(out2.note.as_deref(), Some("step.failed"));
}

/// Issue cycle: a review that asks for changes, then a check gate that fails, each send the
/// work back; the next step that names their stage reads why (the review's issues, the
/// failed check's output), and nothing of it goes into the receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_or_a_failed_check_that_sends_the_issue_cycle_back_reaches_the_next_prompt() {
    let w = world().await;
    // On unsandboxed Linux CI runners without user namespaces, `verify_gate` classifies a
    // non-git tempdir check as `test.run.unsandboxed_modified` (default 101). Opt in at 85 so
    // the fixture exercises failed-check feedback without stalling on an approval card.
    w.wf.governance_action_override_set(
        json!({
            "action_id": "test.run.unsandboxed_modified",
            "level": 85,
            "acknowledged": tamma_workflows::policy::ALWAYS_ASK_WARNING_ACK,
        }),
        "local:test",
    )
    .unwrap();
    let base = w.executor("#46");
    let mut row = base.workflow.clone().unwrap();
    row.params["test_command"] = json!(["false"]);
    row.params["confirmed_commands"] = json!([["false"]]);
    let tmp = tempfile::tempdir().unwrap();
    let wt = std::fs::canonicalize(tmp.path()).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"scripts":{"test":"node t.js"}}"#,
    )
    .unwrap();
    let exec = DaemonExecutor::new(
        Some(w.hub.clone()),
        Some(wt.clone()),
        Arc::downgrade(&w.wf),
        Some(row),
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    exec.worktree.set(wt).unwrap();
    let cancel = CancellationToken::new();
    let run = |d: &StepDirective| {
        tokio::task::block_in_place(|| {
            exec.execute(
                &StepContext {
                    run_id: "run-sent-back",
                    depth: 0,
                    directive: d,
                    cancel: &cancel,
                },
                &d.exact_calls[0],
            )
        })
    };
    let fix_prompt = |seq: u32, reads: &str| {
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_c = Arc::clone(&seen);
        w.account.next_turn_from(move |req| {
            *seen_c.lock().unwrap() = req.input.clone();
            reply("fixed".into())
        });
        let fix = directive_for(seq, "fix", Role::Developer, &["read", "edit"], &[reads]);
        let out = run(&fix);
        assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
        let prompt = seen.lock().unwrap().clone();
        prompt
    };

    // The review asks for changes.
    w.account.next_turn_from(|_| {
        reply(
            json!({"issues": [{"severity": "blocking", "file": "src/total.rs", "line": "3",
                "issue": "REVIEW-SAYS validate the total before saving", "fix": "check it"}],
                "summary": {"decision": "REQUEST_CHANGES", "text": "One blocking issue."}})
            .to_string(),
        )
    });
    let review = directive_for(1, "review", Role::Reviewer, &["read"], &[]);
    let out = run(&review);
    assert_eq!(out.status, CallStatus::NeedsRevision, "{:?}", out.note);
    let prompt = fix_prompt(2, "review");
    assert!(
        prompt.contains("REVIEW-SAYS validate the total before saving"),
        "{prompt}"
    );

    // The check gate fails: its result is saved and the next fix reads it.
    let mut gate = directive_for(3, "verify", Role::Tester, &[], &[]);
    gate.exact_calls = vec![ExactCall::VerifyGate {
        gate_id: "verify".into(),
        required_checks: vec!["test".into()],
        checks: vec![],
    }];
    let out = {
        // Explicit test-fixture opt-in for unsandboxed `world()` runners (Linux CI without user
        // namespaces, Windows, or sandbox-less test worlds).
        let _approver = {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_bg = stop.clone();
            let wf_bg = w.wf.clone();
            let wid = exec
                .workflow
                .as_ref()
                .map(|r| r.workflow_id.clone())
                .unwrap_or_default();
            let handle = std::thread::spawn(move || {
                while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Ok(inbox) =
                        wf_bg.task_inbox(json!({"workflow_id": wid, "state": "pending"}))
                    {
                        if let Some(tasks) = inbox["tasks"].as_array() {
                            for t in tasks {
                                if t["subject"]["computer_only"] == true {
                                    if let (Some(tid), Some(rev)) =
                                        (t["task_id"].as_str(), t["revision"].as_i64())
                                    {
                                        let _ = wf_bg.task_respond(
                                            json!({
                                                "task_id": tid,
                                                "expected_revision": rev,
                                                "command_id": format!("win-check-{tid}"),
                                                "response": "accept",
                                                "wait": false
                                            }),
                                            "local:test",
                                        );
                                    }
                                }
                            }
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            struct StopOnDrop(
                Arc<std::sync::atomic::AtomicBool>,
                Option<std::thread::JoinHandle<()>>,
            );
            impl Drop for StopOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                    if let Some(h) = self.1.take() {
                        let _ = h.join();
                    }
                }
            }
            StopOnDrop(stop, Some(handle))
        };
        run(&gate)
    };
    assert_eq!(out.status, CallStatus::NeedsRevision, "{:?}", out.note);
    assert!(out.note.as_deref().is_none_or(|n| !n.contains("test:")));
    let prompt = fix_prompt(4, "verify");
    assert!(
        prompt.contains("\"status\": \"needs_revision\"")
            && prompt.contains("\"tests_passed\": false"),
        "{prompt}"
    );

    // The gate ran under the tester's role, but its result is the app's own: a step that names
    // no stage never gets it as the test specification.
    let seen = Arc::new(Mutex::new(String::new()));
    let seen_c = Arc::clone(&seen);
    w.account.next_turn_from(move |req| {
        *seen_c.lock().unwrap() = req.input.clone();
        reply("fixed".into())
    });
    let implement = directive_for(5, "implement", Role::Implementer, &["read", "edit"], &[]);
    let out = run(&implement);
    assert_eq!(out.status, CallStatus::Succeeded, "{:?}", out.note);
    let prompt = seen.lock().unwrap().clone();
    assert!(
        !prompt.contains("\"tests_passed\": false"),
        "the gate's result reached a step that did not ask for it: {prompt}"
    );
}

/// Engine 8, `match`: the turn's inputs read the locked output in the same read that checks it
/// still hashes to the value the step was given. A row changed after the driver's check and
/// before the turn never reaches the model: the turn fails `hash_changed` without running. An
/// app call's later output of the locked stage is never read in place of the locked one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_match_turn_reads_exactly_its_locked_output_and_only_while_it_still_hashes_the_same() {
    let w = world().await;
    let exec = w.executor("#42");
    let cancel = CancellationToken::new();
    let run_id = "run-pin-1";
    let approved = "CANARY_APPROVED_PLAN_7731";
    let edited = "CANARY_EDITED_PLAN_7732";
    let app = "CANARY_APP_CHECKS_7733";
    let run = |d: &StepDirective| {
        tokio::task::block_in_place(|| {
            exec.execute(
                &StepContext {
                    run_id,
                    depth: 0,
                    directive: d,
                    cancel: &cancel,
                },
                &d.exact_calls[0],
            )
        })
    };

    // The planner's turn saves its plan, which is locked; an app call of the same step saves
    // its own output of the stage after it.
    w.account.next_turn_from(move |_| reply(approved.into()));
    let draft = directive_for(1, "draft", Role::Planner, &["read"], &[]);
    assert_eq!(run(&draft).status, CallStatus::Succeeded);
    let row = tamma_brain_client::SavedRow {
        stage_id: "draft".into(),
        step_seq: 1,
        role: "planner".into(),
    };
    exec.keep_hash_lock(run_id, "proposal", &row).unwrap();
    let wf = exec.workflow.as_ref().unwrap();
    w.wf.keep_cloud_output(
        wf,
        run_id,
        tamma_workflows::cloud_inputs::APP_ROLE,
        "draft",
        1,
        app,
    )
    .unwrap();

    let mut apply = directive_for(2, "apply", Role::Planner, &["read"], &["draft"]);
    apply.hash = Some(json!({"match": "proposal",
        "sha256": tamma_brain_client::step_output::output_hash(approved)}));
    let seen = Arc::new(Mutex::new(String::new()));
    let seen_c = Arc::clone(&seen);
    w.account.next_turn_from(move |req| {
        *seen_c.lock().unwrap() = req.input.clone();
        reply("applied".into())
    });
    assert_eq!(run(&apply).status, CallStatus::Succeeded);
    {
        let input = seen.lock().unwrap();
        assert!(input.contains(approved), "the locked output is read");
        assert!(
            !input.contains(app),
            "never the app's later output of the stage"
        );
    }

    // The locked row changes after the driver checked it, before the turn reads it.
    w.wf.keep_cloud_output(wf, run_id, "planner", "draft", 1, edited)
        .unwrap();
    let ran = Arc::new(Mutex::new(false));
    let ran_c = Arc::clone(&ran);
    w.account.next_turn_from(move |_| {
        *ran_c.lock().unwrap() = true;
        reply("applied".into())
    });
    let o = run(&apply);
    assert_eq!(
        (o.status, o.note.as_deref()),
        (CallStatus::Failed, Some("hash_changed"))
    );
    assert!(
        !*ran.lock().unwrap(),
        "the model never saw the changed output"
    );

    // A lock that is gone stops the turn too.
    let mut unlocked = apply.clone();
    unlocked.hash = Some(json!({"match": "other",
        "sha256": tamma_brain_client::step_output::output_hash(approved)}));
    let o = run(&unlocked);
    assert_eq!(
        (o.status, o.note.as_deref()),
        (CallStatus::Failed, Some("hash_missing"))
    );
    assert!(!*ran.lock().unwrap());
}
