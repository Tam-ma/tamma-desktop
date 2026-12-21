//! Epic D15 Wave 1 — Story D15-6 Contract Tests (`CT-7` and `CT-4`).
//!
//! * `CT-7`: Unified `escalation` lifecycle (`ESCALATION.OPENED` -> `REMINDED` -> `TIER_RAISED`
//!   -> `RESOLVED`), Hard Stop guard (never auto-resumes stopped runs across escalation resolution
//!   or daemon restarts), delayed follow-up (*Continue* or *Leave it* with 0 auto-resumed turns),
//!   cross-tier control-plane parity (`Local`, `Lite`, `Full`), mid-run steer/skip,
//!   insist-once-never-force on risky skips, and unconditional refusal of broken pins / secret
//!   pushes / sandbox escapes.
//! * `CT-4`: Computed Proof-of-Done receipts (`CoverageProof`, `MutationProof`, `PerfDeltaProof`,
//!   `StabilityProof`, `DbProof`, `ToolProof`) computed deterministically from realistic tool
//!   output fixtures, enforcing `#[serde(deny_unknown_fields)]` and zero paths/secrets/free-text
//!   crossing the wire.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use tamma_workflows::escalation::{
    ControlPlaneCoordinator, EscalationStatus, EscalationTier, InterruptionChoice,
    InterruptionScope, InterruptionStatus, InterventionBoundary, InterventionKind,
    InterventionOutcome, RunStatus, SafetyDecision, SafetyInvariant, Tier, ESCALATION_OPENED,
    ESCALATION_REMINDED, ESCALATION_RESOLVED, ESCALATION_TIER_RAISED, FLOW_INTERRUPTION_RECORDED,
    NEEDS_HUMAN_LABEL, ORC_MESSAGE_APPENDED,
};
use tamma_workflows::proofs::{
    compute_perf_delta, compute_stability, compute_tool_proof, decode_wire_proof_receipt,
    parse_bench_samples_ns, parse_cargo_mutants, parse_db_migration_output, parse_lcov,
    parse_llvm_cov_summary, parse_stability_log, parse_stryker, parse_vitest_coverage_summary,
    CoverageProof, DbProof, MutationProof, PerfDeltaProof, ProofReceipt, Sha256Hex, StabilityProof,
    ToolCheckKind, ToolProof,
};

/// Assemble a home-style path at runtime so source never holds a literal home prefix.
fn fake_home_path(tail: &str) -> String {
    format!("{}/{tail}", ["", "Users", "canary_dev"].join("/"))
}

/// Assemble a synthetic GitHub-shaped token at runtime (never as a literal prefix in source).
fn fake_gh_token() -> String {
    format!("{}_{}", ["gh", "p"].concat(), "9Zx8Yw7Vu6Ts5Rq4Po3Nm2Lk1J")
}

// =============================================================================================
// CT-7: Escalation lifecycle, Hard Stop guard, Restart & Delayed Follow-Up across ALL 3 tiers
// =============================================================================================

#[test]
fn ct7_stop_during_active_escalation_never_auto_resumes_across_restart_all_tiers() {
    for tier in Tier::ALL {
        let mut cp = ControlPlaneCoordinator::new();
        let run_id = format!("run-{}", tier.as_str());
        let project_id = format!("proj-{}", tier.as_str());

        // 1. Start + stage transition narration.
        let token = cp
            .start_run(&run_id, &project_id, tier, "plan")
            .expect("start_run");
        let child_token = token.child_token();
        cp.advance_stage(&run_id, "implement")
            .expect("advance_stage");
        assert_eq!(cp.execute_turn(&run_id, "implement").unwrap(), 1);

        let narrations = cp.events_of(ORC_MESSAGE_APPENDED);
        assert_eq!(narrations.len(), 2, "start + stage transition narrated");
        assert_eq!(narrations[0].payload["projectId"], project_id);
        assert_eq!(narrations[0].payload["author"], "orc");
        assert_eq!(narrations[0].payload["runId"], run_id);
        assert_eq!(narrations[0].payload["tier"], tier.as_str());

        // 2. Open escalation -> Remind -> Raise tier (L1 -> L2 -> L3).
        let esc = cp
            .open_escalation(&run_id, "review_deadlock", 1_000)
            .expect("open_escalation");
        assert_eq!(esc.status, EscalationStatus::Opened);
        assert_eq!(esc.escalation_tier, EscalationTier::L1);
        assert!(esc.needs_human_active);
        assert!(!esc.needs_human_cleared);
        assert!(cp
            .run(&run_id)
            .unwrap()
            .active_labels
            .contains(NEEDS_HUMAN_LABEL));

        let esc = cp
            .remind_escalation(&esc.escalation_id, 2_000)
            .expect("remind");
        assert_eq!(esc.status, EscalationStatus::Reminded);
        assert_eq!(esc.reminder_count, 1);

        let esc = cp
            .raise_escalation_tier(&esc.escalation_id, None, 3_000)
            .expect("raise L1->L2");
        assert_eq!(esc.status, EscalationStatus::TierRaised);
        assert_eq!(esc.escalation_tier, EscalationTier::L2);

        let esc = cp
            .raise_escalation_tier(&esc.escalation_id, Some(EscalationTier::L3), 4_000)
            .expect("raise L2->L3");
        assert_eq!(esc.escalation_tier, EscalationTier::L3);

        // 3. User clicks Stop during active escalation.
        let intr = cp
            .stop_run(&run_id, "user_clicked_stop", 5_000)
            .expect("stop_run");
        assert_eq!(intr.scope, InterruptionScope::Run);
        assert_eq!(intr.status, InterruptionStatus::Open);
        assert!(token.is_cancelled(), "run CancellationToken cancelled");
        assert!(
            child_token.is_cancelled(),
            "child CancellationToken cancelled"
        );
        assert_eq!(cp.run(&run_id).unwrap().status, RunStatus::Stopped);
        assert_eq!(
            cp.run(&run_id).unwrap().remote_cancel_requested,
            matches!(tier, Tier::Lite | Tier::Full),
            "Lite and Full request remote cancel; Local stays offline"
        );

        // 4. Escalation resolves AFTER Stop -> clears `tamma:needs-human` (`needs_human_cleared: true`),
        //    but Hard Stop guard blocks auto-resume!
        let res = cp
            .resolve_escalation(&esc.escalation_id, "human:alice", 6_500)
            .expect("resolve_escalation");
        assert!(res.needs_human_cleared);
        assert!(res.stop_guard_engaged);
        assert!(!res.auto_resumed, "MUST NEVER auto-resume a Stopped run");
        assert_eq!(
            res.open_interruption_id.as_deref(),
            Some(intr.interruption_id.as_str())
        );

        let resolved_esc = cp.escalation(&esc.escalation_id).unwrap();
        assert_eq!(resolved_esc.status, EscalationStatus::Resolved);
        assert!(!resolved_esc.needs_human_active);
        assert!(resolved_esc.needs_human_cleared);
        assert_eq!(resolved_esc.resolution_duration_ms, Some(5_500));
        assert!(
            !cp.run(&run_id)
                .unwrap()
                .active_labels
                .contains(NEEDS_HUMAN_LABEL),
            "tamma:needs-human label cleared"
        );
        assert_eq!(cp.run(&run_id).unwrap().status, RunStatus::Stopped);
        assert_eq!(cp.run(&run_id).unwrap().resumed_turns, 0);
        assert!(
            cp.execute_turn(&run_id, "implement").is_err(),
            "cannot execute turn while Stopped"
        );

        // Verify exact escalation event sequence emitted.
        assert_eq!(cp.events_of(ESCALATION_OPENED).len(), 1);
        assert_eq!(cp.events_of(ESCALATION_REMINDED).len(), 1);
        assert_eq!(cp.events_of(ESCALATION_TIER_RAISED).len(), 2);
        let resolved_events = cp.events_of(ESCALATION_RESOLVED);
        assert_eq!(resolved_events.len(), 1);
        assert_eq!(
            resolved_events[0].payload["needs_human_cleared"],
            json!(true)
        );
        assert_eq!(
            resolved_events[0].payload["stop_guard_engaged"],
            json!(true)
        );
        assert_eq!(resolved_events[0].payload["auto_resumed"], json!(false));

        // 5. Simulate daemon restart (serialize -> drop -> restore).
        let persisted = cp.to_json().expect("serialize snapshot");
        drop(cp);
        let mut restored = ControlPlaneCoordinator::from_json(&persisted).expect("restore");

        assert!(
            restored.is_cancelled(&run_id),
            "restored Stopped run keeps cancelled CancellationToken"
        );
        assert_eq!(restored.run(&run_id).unwrap().status, RunStatus::Stopped);
        assert_eq!(
            restored.run(&run_id).unwrap().resumed_turns,
            0,
            "0 auto-resumed turns after daemon restart"
        );
        assert_eq!(restored.open_interruptions(&project_id).len(), 1);
        assert!(
            restored.execute_turn(&run_id, "implement").is_err(),
            "still refuses turns after daemon restart"
        );

        // 6. Delayed follow-up asks explicit *Continue or Leave it* with 0 auto-resumed turns.
        let prompt = restored
            .delayed_followup(&project_id)
            .expect("delayed_followup must find open interruption");
        assert_eq!(prompt.interruption_id, intr.interruption_id);
        assert_eq!(
            prompt.choices,
            [InterruptionChoice::Continue, InterruptionChoice::LeaveIt]
        );
        assert_eq!(
            restored.run(&run_id).unwrap().resumed_turns,
            0,
            "delayed follow-up itself MUST NOT auto-resume"
        );
        let last_msg = restored
            .events_of(ORC_MESSAGE_APPENDED)
            .last()
            .copied()
            .expect("follow-up narration");
        assert_eq!(last_msg.payload["asks"], json!(true));
        assert_eq!(last_msg.payload["options"], json!(["Continue", "Leave it"]));

        // 7a. Explicit LeaveIt closes the run cleanly with 0 resumed turns.
        let mut leave_branch =
            ControlPlaneCoordinator::from_json(&restored.to_json().unwrap()).unwrap();
        let left = leave_branch
            .choose_interruption(&intr.interruption_id, InterruptionChoice::LeaveIt, 9_000)
            .expect("choose LeaveIt");
        assert_eq!(left.status, InterruptionStatus::LeftIt);
        assert_eq!(left.choice, Some(InterruptionChoice::LeaveIt));
        assert_eq!(
            leave_branch.run(&run_id).unwrap().status,
            RunStatus::Cancelled
        );
        assert_eq!(leave_branch.run(&run_id).unwrap().resumed_turns, 0);
        assert!(leave_branch.delayed_followup(&project_id).is_none());

        // 7b. Explicit Continue resumes cleanly with a fresh uncancelled token.
        let continued = restored
            .choose_interruption(&intr.interruption_id, InterruptionChoice::Continue, 9_000)
            .expect("choose Continue");
        assert_eq!(continued.status, InterruptionStatus::Continued);
        assert_eq!(continued.choice, Some(InterruptionChoice::Continue));
        assert!(!restored.is_cancelled(&run_id));
        assert_eq!(restored.run(&run_id).unwrap().status, RunStatus::Running);
        assert_eq!(restored.run(&run_id).unwrap().resumed_turns, 1);
        assert_eq!(restored.execute_turn(&run_id, "implement").unwrap(), 2);
        assert!(restored.delayed_followup(&project_id).is_none());
    }
}

#[test]
fn ct7_stop_before_escalation_also_blocks_auto_resume_while_unstopped_resumes() {
    let mut cp = ControlPlaneCoordinator::new();
    // Run A: stopped BEFORE escalation opens -> never auto-resumes on resolve.
    cp.start_run("run-stopped-first", "proj-a", Tier::Local, "verify")
        .unwrap();
    cp.stop_run("run-stopped-first", "user_stop", 100).unwrap();
    let esc_a = cp
        .open_escalation("run-stopped-first", "late_webhook", 200)
        .unwrap();
    let res_a = cp
        .resolve_escalation(&esc_a.escalation_id, "human:bob", 300)
        .unwrap();
    assert!(res_a.needs_human_cleared);
    assert!(res_a.stop_guard_engaged);
    assert!(!res_a.auto_resumed);
    assert_eq!(
        cp.run("run-stopped-first").unwrap().status,
        RunStatus::Stopped
    );

    // Run B: NOT stopped -> escalation resolve clears needs-human and resumes cleanly.
    cp.start_run("run-normal", "proj-b", Tier::Full, "review")
        .unwrap();
    let esc_b = cp
        .open_escalation("run-normal", "ambiguity_high", 400)
        .unwrap();
    assert_eq!(
        cp.run("run-normal").unwrap().status,
        RunStatus::PausedForEscalation
    );
    let res_b = cp
        .resolve_escalation(&esc_b.escalation_id, "human:carol", 500)
        .unwrap();
    assert!(res_b.needs_human_cleared);
    assert!(!res_b.stop_guard_engaged);
    assert!(res_b.auto_resumed);
    assert_eq!(cp.run("run-normal").unwrap().status, RunStatus::Running);
    assert_eq!(cp.execute_turn("run-normal", "review").unwrap(), 1);
}

#[test]
fn ct7_cross_tier_intervene_insist_once_never_force_and_unconditional_safety_refusal() {
    let expected_boundaries = [
        (Tier::Local, InterventionBoundary::CurrentStage),
        (Tier::Lite, InterventionBoundary::NextStepBoundary),
        (Tier::Full, InterventionBoundary::BrainDirective),
    ];

    for (tier, expected_boundary) in expected_boundaries {
        let mut cp = ControlPlaneCoordinator::new();
        let run_id = format!("int-{}", tier.as_str());
        let project_id = format!("proj-int-{}", tier.as_str());
        cp.start_run(&run_id, &project_id, tier, "coding").unwrap();

        // 1. Mid-run steer honored at the tier's boundary with narration.
        let steered = cp
            .intervene(
                &run_id,
                InterventionKind::Steer {
                    instruction: "Focus on the parser edge cases first".to_owned(),
                },
                1_000,
            )
            .expect("steer");
        assert_eq!(
            steered,
            InterventionOutcome::Steered {
                boundary: expected_boundary,
                stage_id: "coding".to_owned(),
            }
        );
        assert_eq!(cp.run(&run_id).unwrap().steer_instructions.len(), 1);

        // 2. Non-risky step skip succeeds immediately and records step-scoped interruption.
        let safe_skip = cp
            .intervene(
                &run_id,
                InterventionKind::SkipStep {
                    step_id: "optional.docs".to_owned(),
                    risky: false,
                    risk_reason: None,
                    confirmed: false,
                },
                2_000,
            )
            .expect("safe skip");
        match safe_skip {
            InterventionOutcome::Skipped {
                boundary,
                step_id,
                respected_after_insistence,
                ..
            } => {
                assert_eq!(boundary, expected_boundary);
                assert_eq!(step_id, "optional.docs");
                assert!(!respected_after_insistence);
            }
            other => panic!("expected immediate Skipped for safe step, got {other:?}"),
        }

        // 3. Risky step skip: insists ONCE (even if caller sets confirmed=true on attempt 1),
        //    then respects confirmed choice on attempt 2 (never forces!).
        let first_attempt = cp
            .intervene(
                &run_id,
                InterventionKind::SkipStep {
                    step_id: "verify.mutation".to_owned(),
                    risky: true,
                    risk_reason: Some("mutation testing guards against weak assertions".to_owned()),
                    confirmed: true, // Premature confirm on first ask still gets one insistence.
                },
                3_000,
            )
            .expect("risky skip attempt 1");
        assert!(
            matches!(first_attempt, InterventionOutcome::InsistOnce { ref step_id, .. } if step_id == "verify.mutation"),
            "first risky skip must insist once: {first_attempt:?}"
        );
        assert!(
            !cp.run(&run_id)
                .unwrap()
                .skipped_steps
                .contains(&"verify.mutation".to_owned()),
            "step not skipped before confirmation"
        );

        let second_attempt = cp
            .intervene(
                &run_id,
                InterventionKind::SkipStep {
                    step_id: "verify.mutation".to_owned(),
                    risky: true,
                    risk_reason: None,
                    confirmed: true,
                },
                4_000,
            )
            .expect("risky skip attempt 2");
        match second_attempt {
            InterventionOutcome::Skipped {
                boundary,
                step_id,
                respected_after_insistence,
                ..
            } => {
                assert_eq!(boundary, expected_boundary);
                assert_eq!(step_id, "verify.mutation");
                assert!(respected_after_insistence);
            }
            other => panic!("second confirmed attempt must respect user choice, got {other:?}"),
        }
        assert!(cp
            .run(&run_id)
            .unwrap()
            .skipped_steps
            .contains(&"verify.mutation".to_owned()));

        // 4. Risky skip declined after insistence -> step kept.
        let warn_again = cp
            .intervene(
                &run_id,
                InterventionKind::SkipStep {
                    step_id: "verify.tests".to_owned(),
                    risky: true,
                    risk_reason: Some("tests validate acceptance criteria".to_owned()),
                    confirmed: false,
                },
                5_000,
            )
            .expect("insist on verify.tests");
        assert!(matches!(warn_again, InterventionOutcome::InsistOnce { .. }));
        let kept = cp
            .intervene(
                &run_id,
                InterventionKind::DeclineRiskySkip {
                    step_id: "verify.tests".to_owned(),
                },
                5_500,
            )
            .expect("decline risky skip");
        assert_eq!(
            kept,
            InterventionOutcome::KeptStep {
                step_id: "verify.tests".to_owned()
            }
        );
        assert!(!cp
            .run(&run_id)
            .unwrap()
            .skipped_steps
            .contains(&"verify.tests".to_owned()));

        // Verify step-scoped FLOW.INTERRUPTION.RECORDED events were recorded for both skipped steps.
        let step_interruptions: Vec<_> = cp
            .events_of(FLOW_INTERRUPTION_RECORDED)
            .into_iter()
            .filter(|e| e.payload["scope"] == "step")
            .collect();
        assert_eq!(step_interruptions.len(), 2);

        // 5. Hard local safety invariants: UNCONDITIONAL refusal even with `user_insisted = true`.
        let pin_refusal = cp
            .guard_check_pin(
                &run_id,
                "base_test_command",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                true,
            )
            .expect("guard_check_pin");
        assert!(matches!(
            pin_refusal,
            SafetyDecision::Refused {
                invariant: SafetyInvariant::BrokenPin { .. },
                unconditional: true,
                ..
            }
        ));

        let secret_payload = format!("export GITHUB_TOKEN={}", fake_gh_token());
        let secret_refusal = cp
            .guard_secret_push(&run_id, &secret_payload, true)
            .expect("guard_secret_push");
        assert!(matches!(
            secret_refusal,
            SafetyDecision::Refused {
                invariant: SafetyInvariant::SecretPush { .. },
                unconditional: true,
                ..
            }
        ));

        let sandbox_refusal = cp
            .enforce_safety_invariant(&run_id, Some(SafetyInvariant::SandboxEscape), true)
            .expect("sandbox refusal");
        assert!(matches!(
            sandbox_refusal,
            SafetyDecision::Refused {
                invariant: SafetyInvariant::SandboxEscape,
                unconditional: true,
                ..
            }
        ));

        // Clean check pin & clean push are allowed.
        let clean_pin = cp
            .guard_check_pin(&run_id, "base_test_command", "deadbeef", "deadbeef", false)
            .unwrap();
        assert_eq!(clean_pin, SafetyDecision::Allowed);
        let clean_push = cp
            .guard_secret_push(
                &run_id,
                "pub fn add(a: i32, b: i32) -> i32 { a + b }",
                false,
            )
            .unwrap();
        assert_eq!(clean_push, SafetyDecision::Allowed);
    }
}

// =============================================================================================
// CT-4: Computed Proof-of-Done Receipts — Exact Calculations & Strict Wire Privacy
// =============================================================================================

#[test]
fn ct4_coverage_proof_parses_lcov_llvm_cov_and_vitest_without_leaking_paths() {
    let secret_path = fake_home_path("private-repo/src/billing/secrets.rs");

    // 1. LCOV fixture across two files with line + branch counts.
    let lcov_fixture = format!(
        "TN:unit\n\
         SF:{secret_path}\n\
         DA:1,3\nDA:2,3\nDA:3,0\n\
         LF:40\nLH:36\n\
         BRF:10\nBRH:8\n\
         end_of_record\n\
         SF:/srv/build/crate/src/parser.rs\n\
         LF:60\nLH:51\n\
         BRF:10\nBRH:9\n\
         end_of_record\n"
    );
    let lcov = parse_lcov(&lcov_fixture, 85.0, Some(91.25)).expect("parse_lcov");
    assert_eq!(lcov.lines_covered, 87);
    assert_eq!(lcov.lines_total, 100);
    assert_eq!(lcov.line_pct, 87.0);
    assert_eq!(lcov.branches_covered, Some(17));
    assert_eq!(lcov.branches_total, Some(20));
    assert_eq!(lcov.branch_pct, Some(85.0));
    assert_eq!(lcov.diff_coverage_pct, Some(91.25));
    assert!(lcov.threshold_met);

    let wire = serde_json::to_string(&ProofReceipt::Coverage(lcov.clone())).unwrap();
    assert!(!wire.contains("canary_dev") && !wire.contains("billing") && !wire.contains(".rs"));
    assert_eq!(
        decode_wire_proof_receipt(&wire).unwrap(),
        ProofReceipt::Coverage(lcov)
    );

    // 2. cargo-llvm-cov summary table fixture.
    let llvm_cov_fixture = format!(
        "Filename                      Regions    Missed Regions     Cover   Functions  Missed Functions  Executed       Lines      Missed Lines     Cover    Branches   Missed Branches     Cover\n\
         -----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------\n\
         {secret_path}                      50                 5    90.00%          10                 1    90.00%          80                 8    90.00%          20                 2    90.00%\n\
         src/engine.rs                      70                 7    90.00%          15                 1    93.33%         120                12    90.00%          20                 4    80.00%\n\
         -----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------\n\
         TOTAL                             120                12    90.00%          25                 2    92.00%         200                20    90.00%          40                 6    85.00%\n"
    );
    let llvm = parse_llvm_cov_summary(&llvm_cov_fixture, 85.0, Some(88.5)).expect("llvm-cov");
    assert_eq!(llvm.lines_covered, 180);
    assert_eq!(llvm.lines_total, 200);
    assert_eq!(llvm.line_pct, 90.0);
    assert_eq!(llvm.branches_covered, Some(34));
    assert_eq!(llvm.branches_total, Some(40));
    assert_eq!(llvm.branch_pct, Some(85.0));
    assert!(llvm.threshold_met);

    // 3. Vitest JSON + text summary fixtures.
    let vitest_json = json!({
        "total": {
            "lines": { "total": 250, "covered": 215, "skipped": 0, "pct": 86.0 },
            "branches": { "total": 80, "covered": 64, "skipped": 0, "pct": 80.0 }
        },
        secret_path: {
            "lines": { "total": 250, "covered": 215, "skipped": 0, "pct": 86.0 }
        }
    })
    .to_string();
    let vitest_j = parse_vitest_coverage_summary(&vitest_json, 80.0, Some(90.0)).unwrap();
    assert_eq!(vitest_j.lines_covered, 215);
    assert_eq!(vitest_j.lines_total, 250);
    assert_eq!(vitest_j.line_pct, 86.0);
    assert_eq!(vitest_j.branch_pct, Some(80.0));
    assert!(vitest_j.threshold_met);

    let vitest_table = "\
        ----------|---------|----------|---------|---------|-------------------\n\
        File      | % Stmts | % Branch | % Funcs | % Lines | Uncovered Line #s\n\
        ----------|---------|----------|---------|---------|-------------------\n\
        All files |   91.66 |    83.33 |   88.88 |   92.50 |                  \n\
         auth.ts  |   91.66 |    83.33 |   88.88 |   92.50 | 14,29            \n";
    let vitest_t = parse_vitest_coverage_summary(vitest_table, 95.0, None).unwrap();
    assert_eq!(vitest_t.line_pct, 92.5);
    assert_eq!(vitest_t.branch_pct, Some(83.33));
    assert!(!vitest_t.threshold_met, "92.50% < 95.0% threshold");
}

#[test]
fn ct4_mutation_proof_parses_cargo_mutants_and_stryker_fixtures() {
    let cargo_mutants_summary = format!(
        "Found 42 mutants to test\n\
         MISSED   {}:44:12: replace == with != in verify_pin\n\
         42 mutants tested in 1m 12s: 34 caught, 4 missed, 2 timeouts, 2 unviable\n",
        fake_home_path("repo/src/pin.rs")
    );
    let cm = parse_cargo_mutants(&cargo_mutants_summary).expect("parse_cargo_mutants");
    assert_eq!(cm.killed, 34);
    assert_eq!(cm.survived, 4);
    assert_eq!(cm.timeout, 2);
    assert_eq!(cm.total, 40);
    assert_eq!(cm.score_pct, 85.0);

    let wire = serde_json::to_string(&ProofReceipt::Mutation(cm.clone())).unwrap();
    assert!(!wire.contains("canary_dev") && !wire.contains("verify_pin"));
    assert_eq!(
        decode_wire_proof_receipt(&wire).unwrap(),
        ProofReceipt::Mutation(cm)
    );

    let stryker_table = "\
        ------------|---------|----------|-----------|------------|----------|---------|\n\
        File        | % score | # killed | # timeout | # survived | # no cov | # error |\n\
        ------------|---------|----------|-----------|------------|----------|---------|\n\
        All files   |   80.00 |       16 |         1 |          3 |        0 |       0 |\n\
         src/a.ts   |   80.00 |       16 |         1 |          3 |        0 |       0 |\n";
    let st = parse_stryker(stryker_table).expect("parse_stryker");
    assert_eq!(st.killed, 16);
    assert_eq!(st.timeout, 1);
    assert_eq!(st.survived, 3);
    assert_eq!(st.total, 20);
    assert_eq!(st.score_pct, 80.0);
}

#[test]
fn ct4_perf_delta_stability_db_and_tool_proofs_compute_exact_numbers() {
    // 1. PerfDeltaProof from realistic cargo bench lines.
    let base_bench = "\
        test bench_parse_1 ... bench:   1,000 ns/iter (+/- 12)\n\
        test bench_parse_2 ... bench:   1,010 ns/iter (+/- 10)\n\
        test bench_parse_3 ... bench:   1,020 ns/iter (+/- 11)\n\
        test bench_parse_4 ... bench:   1,030 ns/iter (+/- 14)\n\
        test bench_parse_5 ... bench:   1,040 ns/iter (+/- 15)\n";
    let cand_bench = "\
        test bench_parse_1 ... bench:   1,200 ns/iter (+/- 18)\n\
        test bench_parse_2 ... bench:   1,220 ns/iter (+/- 16)\n\
        test bench_parse_3 ... bench:   1,240 ns/iter (+/- 14)\n\
        test bench_parse_4 ... bench:   1,260 ns/iter (+/- 19)\n\
        test bench_parse_5 ... bench:   1,280 ns/iter (+/- 20)\n";
    let base_samples = parse_bench_samples_ns(base_bench).unwrap();
    let cand_samples = parse_bench_samples_ns(cand_bench).unwrap();
    let perf = compute_perf_delta(&base_samples, &cand_samples, 5.0).unwrap();
    assert_eq!(perf.baseline_p50_ns, 1_020);
    assert_eq!(perf.baseline_p95_ns, 1_040);
    assert_eq!(perf.baseline_mean_ns, 1_020.0);
    assert_eq!(perf.candidate_p50_ns, 1_240);
    assert_eq!(perf.candidate_p95_ns, 1_280);
    assert_eq!(perf.candidate_mean_ns, 1_240.0);
    assert_eq!(perf.delta_pct, 21.57);
    assert!(perf.beyond_noise);
    assert!(perf.regression);
    assert_eq!(perf.sample_count, 5);

    // Improvement case is never flagged as regression.
    let improved = compute_perf_delta(&cand_samples, &base_samples, 5.0).unwrap();
    assert!(improved.delta_pct < 0.0);
    assert!(!improved.regression);

    // 2. StabilityProof from multi-run runner log (19 pass, 1 fail -> 500 bps).
    let mut log = String::new();
    for i in 1..=19 {
        log.push_str(&format!("run {i}: PASS\n"));
    }
    log.push_str(&format!(
        "run 20: FAIL in {}:99\n",
        fake_home_path("repo/tests/flaky.rs")
    ));
    let stab = parse_stability_log(&log).unwrap();
    assert_eq!(stab.runs, 20);
    assert_eq!(stab.passed, 19);
    assert_eq!(stab.failed, 1);
    assert_eq!(stab.flake_rate_bps, 500);
    assert!(stab.race_clean);

    let race_log = format!(
        "run 1: PASS\nWARNING: DATA RACE at {}:18\nrun 2: PASS\n",
        fake_home_path("repo/src/cache.rs")
    );
    let racy = parse_stability_log(&race_log).unwrap();
    assert!(!racy.race_clean);
    assert_eq!(
        compute_stability(&[true, true, false, true], true)
            .unwrap()
            .flake_rate_bps,
        2500
    );

    // 3. DbProof from realistic migration dry-run + rollback output containing sensitive URI.
    let db_log = format!(
        "Connecting to postgres://admin:supersecretpass@db.internal:5432/prod\n\
         Applying {path}\n\
         Applied 3 migrations\n\
         rows_before=12500\n\
         rows_after=12500\n\
         rollback_verified=true\n",
        path = fake_home_path("repo/migrations/0042_add_idx.sql")
    );
    let db = parse_db_migration_output(&db_log).unwrap();
    assert_eq!(db.migration_count, 3);
    assert_eq!(db.row_count_before, 12_500);
    assert_eq!(db.row_count_after, 12_500);
    assert!(db.rollback_verified);
    let db_wire = serde_json::to_string(&ProofReceipt::DbProof(db.clone())).unwrap();
    assert!(
        !db_wire.contains("supersecretpass")
            && !db_wire.contains("postgres")
            && !db_wire.contains("0042_add_idx")
    );
    assert_eq!(
        decode_wire_proof_receipt(&db_wire).unwrap(),
        ProofReceipt::DbProof(db)
    );

    // 4. ToolProof from realistic cargo test output containing canary paths & synthetic token.
    let tool_output = format!(
        "   Compiling secret-crate v0.1.0 ({path})\n\
         DEBUG token={tok}\n\
         test result: ok. 18 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out\n",
        path = fake_home_path("secret-crate"),
        tok = fake_gh_token()
    );
    let tool = compute_tool_proof(ToolCheckKind::TestSuite, 101, 4_321, &tool_output);
    assert_eq!(tool.check_kind, ToolCheckKind::TestSuite);
    assert_eq!(tool.exit_code, 101);
    assert_eq!(tool.passed_count, 18);
    assert_eq!(tool.failed_count, 2);
    assert_eq!(tool.duration_ms, 4_321);
    assert_eq!(
        tool.output_sha256,
        Sha256Hex::digest(tool_output.as_bytes())
    );
    let tool_wire = serde_json::to_string(&ProofReceipt::ToolProof(tool.clone())).unwrap();
    assert!(
        !tool_wire.contains("secret-crate")
            && !tool_wire.contains("canary_dev")
            && !tool_wire.contains(&fake_gh_token()),
        "ToolProof wire JSON must never leak paths or secrets: {tool_wire}"
    );
    assert_eq!(
        decode_wire_proof_receipt(&tool_wire).unwrap(),
        ProofReceipt::ToolProof(tool)
    );
}

#[test]
fn ct4_deny_unknown_fields_rejects_paths_secrets_and_free_text_on_every_proof_struct() {
    // Unknown field rejected on CoverageProof.
    assert!(serde_json::from_value::<CoverageProof>(json!({
        "line_pct": 90.0,
        "lines_covered": 9,
        "lines_total": 10,
        "threshold_met": true,
        "file_path": "/src/lib.rs"
    }))
    .is_err());

    // Unknown field rejected on MutationProof.
    assert!(serde_json::from_value::<MutationProof>(json!({
        "killed": 9,
        "survived": 1,
        "timeout": 0,
        "total": 10,
        "score_pct": 90.0,
        "diff": "--- a/x.rs"
    }))
    .is_err());

    // Unknown field rejected on PerfDeltaProof.
    assert!(serde_json::from_value::<PerfDeltaProof>(json!({
        "baseline_p50_ns": 100,
        "baseline_p95_ns": 120,
        "baseline_mean_ns": 105.0,
        "candidate_p50_ns": 95,
        "candidate_p95_ns": 110,
        "candidate_mean_ns": 98.0,
        "delta_pct": -6.67,
        "beyond_noise": true,
        "regression": false,
        "sample_count": 5,
        "benchmark_name": "secret_bench"
    }))
    .is_err());

    // Unknown field rejected on StabilityProof.
    assert!(serde_json::from_value::<StabilityProof>(json!({
        "runs": 10,
        "passed": 10,
        "failed": 0,
        "flake_rate_bps": 0,
        "race_clean": true,
        "stderr": "trace"
    }))
    .is_err());

    // Unknown field rejected on DbProof.
    assert!(serde_json::from_value::<DbProof>(json!({
        "migration_count": 2,
        "row_count_before": 10,
        "row_count_after": 10,
        "rollback_verified": true,
        "sql": "ALTER TABLE users ..."
    }))
    .is_err());

    // Unknown field rejected on ToolProof, AND free-text/path rejected in output_sha256.
    let valid_hash = "0".repeat(64);
    assert!(serde_json::from_value::<ToolProof>(json!({
        "check_kind": "test_suite",
        "exit_code": 0,
        "passed_count": 5,
        "failed_count": 0,
        "duration_ms": 100,
        "output_sha256": valid_hash,
        "stdout": "all passed"
    }))
    .is_err());

    for bad_digest in [
        "/etc/passwd",
        "free text summary",
        "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789",
        "short_hex",
    ] {
        assert!(
            serde_json::from_value::<ToolProof>(json!({
                "check_kind": "linter",
                "exit_code": 0,
                "passed_count": 1,
                "failed_count": 0,
                "duration_ms": 10,
                "output_sha256": bad_digest
            }))
            .is_err(),
            "output_sha256 must reject `{bad_digest}`"
        );
    }

    // Outer envelope rejects unknown fields and known secrets.
    let bad_envelope = json!({
        "kind": "db_proof",
        "proof": {
            "migration_count": 1,
            "row_count_before": 5,
            "row_count_after": 5,
            "rollback_verified": true
        },
        "note": "free text smuggling attempt"
    })
    .to_string();
    assert!(decode_wire_proof_receipt(&bad_envelope).is_err());

    // Held SecretValue anywhere in raw wire JSON is rejected.
    let _held = tamma_secrets::SecretValue::new("ct4-wire-held-secret-998877").unwrap();
    let secret_wire = json!({
        "kind": "db_proof",
        "proof": {
            "migration_count": 1,
            "row_count_before": 5,
            "row_count_after": 5,
            "rollback_verified": true,
            "leak": "ct4-wire-held-secret-998877"
        }
    })
    .to_string();
    assert!(decode_wire_proof_receipt(&secret_wire).is_err());

    // Invalid bounds (e.g. flake_rate_bps > 10_000, line_pct > 100, mismatched total) rejected.
    let bad_bounds = json!({
        "kind": "stability",
        "proof": {
            "runs": 10,
            "passed": 10,
            "failed": 0,
            "flake_rate_bps": 15_000,
            "race_clean": true
        }
    })
    .to_string();
    assert!(decode_wire_proof_receipt(&bad_bounds).is_err());
}
