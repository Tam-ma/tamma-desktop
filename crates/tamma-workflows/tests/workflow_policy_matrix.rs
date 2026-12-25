//! Exercise the token and decision payloads consumed by the next workflow step.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use tamma_workflows::decision::{planned_action_from_catalog, DecisionKind};
use tamma_workflows::devruns::receipt::{CodingCheck, CodingReceipt, Status};
use tamma_workflows::devruns::{
    coding, debug, DevBackend, DevDecision, Kind, LocalBackend, StepReceipt,
};
use tamma_workflows::governance::{shipped_catalog, AutonomyPolicy};

/// Keep iteration and the exhaustive match in one place. Adding an enum variant
/// requires adding its expected choices before the test compiles.
macro_rules! decision_cases {
    ($($kind:ident => $choices:expr),+ $(,)?) => {{
        use DecisionKind::*;
        [$($kind),+].map(|kind| {
            let choices: &[&str] = match kind { $($kind => $choices),+ };
            (kind, choices)
        })
    }};
}

#[test]
fn planned_decisions_offer_the_choices_the_resolver_can_consume() {
    for (kind, expected) in decision_cases!(
        ToolApproval => &["allow_once", "deny"],
        PlanAcceptance => &["accept", "request_revision"],
        ReviewAcceptance => &["accept", "request_revision", "reject"],
        Failure => &["retry", "debug", "switch_agent", "stop_escalate"],
        HelpRequest => &[],
        Completion => &["done", "not_finished"],
        PeerRequest => &["accept", "deny"],
        TriageSize => &["small", "medium", "large", "split"],
        FailureRecovery => &["retry", "repair", "replan", "ask_person"],
        ReviewResult => &["fix", "answer", "decline", "ask_person"],
        VerifyRepair => &["once_more", "stop_and_ask"],
        NotificationLevel => &["quiet", "normal", "urgent"],
    ) {
        let plan = planned_action_from_catalog(
            "Read project file",
            kind,
            shipped_catalog(),
            &AutonomyPolicy::default(),
            "tool:file_read",
            40,
        );
        assert_eq!(plan.request.kind, kind);
        assert_eq!(plan.request.choices.kind, kind);
        let options = plan.request.choices.legal_for_dial(40);
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            expected,
            "{kind}"
        );
    }
}

#[test]
fn each_required_coding_check_independently_requests_its_missing_evidence() {
    let backend = LocalBackend {
        kind: Kind::Coding,
        wait_secs: 60,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    };
    for stage in coding::STAGE_IDS {
        let mut state = coding::State::initial(&[], 60);
        stage.clone_into(&mut state.stage);
        let token = serde_json::to_string(&state).unwrap();
        let checks: Vec<_> = coding::required_checks(stage)
            .iter()
            .map(|id| CodingCheck {
                id: (*id).into(),
                status: "done".into(),
                evidence: "verified by the test command".into(),
            })
            .collect();
        for omitted in &checks {
            let mut receipt = StepReceipt::succeeded();
            receipt.coding = Some(CodingReceipt {
                checks: Some(
                    checks
                        .iter()
                        .filter(|c| c.id != omitted.id)
                        .cloned()
                        .collect(),
                ),
                ..Default::default()
            });
            let next = backend.next_step(&token, 1, stage, &receipt, 0).unwrap();
            let retry: coding::State = serde_json::from_str(&next.token).unwrap();
            assert_eq!(retry.stage, stage);
            assert_eq!(
                coding::evidence_gaps(stage, receipt.coding.as_ref()),
                [omitted.id.as_str()]
            );
            assert!(retry.last_notes.as_deref().unwrap().contains(&omitted.id));
            assert_eq!(next.decision, retry.decision());
            assert!(matches!(
                next.decision,
                DevDecision::Execute { step_seq: 2, .. }
            ));
        }
    }
}

#[test]
fn a_failed_stage_receipt_is_consumed_once_even_when_it_retries_the_same_stage() {
    let mut debug_stages = debug::EVIDENCE_STAGES.to_vec();
    debug_stages.extend([debug::ROOT_CAUSE_REVIEW, debug::REVIEW]);
    for (kind, stages) in [
        (Kind::Coding, coding::STAGE_IDS.as_slice()),
        (Kind::Debug, debug_stages.as_slice()),
    ] {
        let backend = LocalBackend {
            kind,
            wait_secs: 60,
            review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
        };
        for &stage in stages {
            let token = match kind {
                Kind::Coding => {
                    let mut s = coding::State::initial(&[], 60);
                    stage.clone_into(&mut s.stage);
                    serde_json::to_string(&s).unwrap()
                }
                Kind::Debug => {
                    let mut s = debug::State::initial(60);
                    stage.clone_into(&mut s.stage);
                    serde_json::to_string(&s).unwrap()
                }
            };
            for status in [
                Status::Failed,
                Status::NeedsRevision,
                Status::Blocked,
                Status::Succeeded,
            ] {
                // No evidence is attached, even when the producer reports success.
                let receipt = StepReceipt::with_status(status);
                let next = backend.next_step(&token, 1, stage, &receipt, 0).unwrap();
                // A coding step that reported it is blocked is asked about at once (tamma
                // #873), never run again first; the receipt is still consumed once.
                if kind == Kind::Coding && status == Status::Blocked {
                    assert!(
                        matches!(&next.decision, DevDecision::Await(w) if w.reason_code.as_deref() == Some(debug::REPEATING)),
                        "{kind:?} {stage} {status:?}"
                    );
                    let duplicate = backend
                        .next_step(&next.token, 1, stage, &receipt, 0)
                        .unwrap();
                    assert!(duplicate.stale);
                    assert_eq!(duplicate.decision, next.decision);
                    continue;
                }
                let expected = match status {
                    Status::Failed | Status::NeedsRevision => match (kind, stage) {
                        (
                            Kind::Coding,
                            coding::VERIFY | coding::SELF_REVIEW | coding::RED_REVIEW,
                        ) => coding::GREEN,
                        _ => stage,
                    },
                    Status::Succeeded if kind == Kind::Coding && stage == coding::RED_REVIEW => {
                        coding::GREEN
                    }
                    Status::Succeeded | Status::Blocked => stage,
                };
                assert!(
                    matches!(&next.decision, DevDecision::Execute {stage_id, step_seq: 2, ..} if stage_id == expected),
                    "{kind:?} {stage} {status:?}: {:?}",
                    next.decision
                );
                assert!(!next.stale);
                let duplicate = backend
                    .next_step(&next.token, 1, stage, &receipt, 0)
                    .unwrap();
                assert!(duplicate.stale);
                assert_eq!(duplicate.token, next.token);
                assert_eq!(duplicate.decision, next.decision);
            }
        }
    }
}

#[test]
fn every_document_revision_transition_returns_the_state_or_a_structured_conflict() {
    use tamma_workflows::documents::DocumentState::{self, *};
    for &from in DocumentState::ALL {
        let legal: &[DocumentState] = match from {
            Draft => &[Validated, Rejected, Escalated],
            Validated => &[Reviewed, Accepted, Rejected, Escalated],
            Reviewed => &[Accepted, Rejected, Escalated],
            Accepted | Rejected => &[],
            Escalated => &[Accepted],
        };
        // An escalation stops automatic progress. A person's approval can still settle it.
        assert_eq!(from.is_terminal(), legal.is_empty() || from == Escalated);
        for &to in DocumentState::ALL {
            let transition = from.transition(to);
            if legal.contains(&to) {
                assert_eq!(transition.unwrap(), to);
            } else {
                let error = transition.unwrap_err();
                assert_eq!(
                    error.stable_code(),
                    Some("DOCUMENT.STATE.ILLEGAL_TRANSITION")
                );
                assert_eq!(error.code, tamma_core::ErrorCode::Conflict);
            }
        }
    }
}

#[test]
fn debug_receipts_progress_from_thin_evidence_to_a_reviewed_fix() {
    use debug::{
        EXPERIMENT, FIX, GATHER, HYPOTHESIZE, INSTRUMENT, INTAKE, REPRODUCE, REVIEW, ROOT_CAUSE,
        ROOT_CAUSE_REVIEW, VERIFY,
    };
    use serde_json::json;
    use tamma_workflows::devruns::receipt::DebugCheck;
    use tamma_workflows::devruns::{DocKind, DocSummary};
    let backend = LocalBackend {
        kind: Kind::Debug,
        wait_secs: 60,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    };
    let mut state = debug::State::initial(60);
    for (stage, fields, expected) in [
        (
            INTAKE,
            json!({"environment":"local","verdict":"ready"}),
            GATHER,
        ),
        (GATHER, json!({"evidence":"thin"}), INSTRUMENT),
        (INSTRUMENT, json!({"instrumentation_added":true}), GATHER),
        (GATHER, json!({"evidence":"enough"}), REPRODUCE),
        (REPRODUCE, json!({"reproduced":true}), HYPOTHESIZE),
        (
            HYPOTHESIZE,
            json!({"hypotheses":[{"id":"h1","rank":1}]}),
            EXPERIMENT,
        ),
        (
            EXPERIMENT,
            json!({"instrumentation_added":false,"results":[{"id":"h1","result":"confirmed","variables":1,"predicted":true}]}),
            ROOT_CAUSE,
        ),
        (
            ROOT_CAUSE,
            json!({"sections":debug::ROOT_CAUSE_SECTIONS}),
            ROOT_CAUSE_REVIEW,
        ),
        (ROOT_CAUSE_REVIEW, json!({}), FIX),
        (
            FIX,
            json!({"repro_passed":true,"instrumentation":"removed"}),
            VERIFY,
        ),
        (
            VERIFY,
            json!({"matches_root_cause":true,"repro_passed":true,"masking":[]}),
            REVIEW,
        ),
        (REVIEW, json!({}), "complete"),
    ] {
        let DevDecision::Execute {
            stage_id, step_seq, ..
        } = state.decision()
        else {
            panic!("expected {stage}")
        };
        assert_eq!(stage_id, stage);
        let mut receipt = StepReceipt::succeeded();
        let mut evidence: tamma_workflows::devruns::receipt::DebugReceipt =
            serde_json::from_value(fields).unwrap();
        if let Some((required, _)) = debug::required_checks(stage) {
            evidence.checks = Some(
                required
                    .iter()
                    .map(|code| DebugCheck {
                        check: (*code).into(),
                        status: "done".into(),
                        commands: 1,
                    })
                    .collect(),
            );
        }
        receipt.debug = Some(evidence);
        receipt
            .documents
            .push(DocSummary::of(DocKind::TestReport, stage));
        if stage == FIX {
            receipt
                .documents
                .push(DocSummary::of(DocKind::Patch, "change"));
        }
        receipt.tests_passed = matches!(stage, FIX | VERIFY).then_some(true);
        receipt.review_approved = matches!(stage, ROOT_CAUSE_REVIEW | REVIEW).then_some(true);
        let next = backend
            .next_step(
                &serde_json::to_string(&state).unwrap(),
                step_seq,
                &stage_id,
                &receipt,
                0,
            )
            .unwrap();
        state = serde_json::from_str(&next.token).unwrap();
        assert_eq!(state.stage, expected, "after {stage}: {:?}", state.missing);
        assert_eq!(next.decision, state.decision());
    }
    assert!(matches!(state.decision(), DevDecision::Complete { .. }));
    assert_eq!(state.confirmed_id.as_deref(), Some("h1"));
    assert_eq!(
        state.instrumentation_disposition.as_deref(),
        Some("removed")
    );
}

#[test]
fn debug_wire_rejects_a_zero_hypothesis_id() {
    use tamma_workflows::devruns::receipt::{DebugReceipt, HypothesisRef};
    let mut receipt = StepReceipt::succeeded();
    receipt.debug = Some(DebugReceipt {
        hypotheses: Some(vec![HypothesisRef {
            id: "h0".into(),
            rank: 1,
        }]),
        ..Default::default()
    });
    assert!(!debug::receipt_valid(&receipt));
}

#[test]
fn each_document_acceptance_routes_its_catalog_action_and_carries_the_reviewed_revision() {
    use tamma_workflows::decision::acceptance_request;
    use tamma_workflows::documents::DocumentTypeKey;
    use tamma_workflows::governance::resolve_threshold;

    let policy = AutonomyPolicy::default();
    let catalog = shipped_catalog();
    for &document in DocumentTypeKey::ALL {
        // Built-in levels only: a document's acceptance is its catalog action at the dial.
        let threshold =
            resolve_threshold(catalog, &policy, &document.action_key(), policy.global_dial);
        let request = acceptance_request(
            "project",
            "run",
            document,
            &threshold,
            "doc",
            u32::MAX,
            Some("plan"),
        );
        let descriptor = catalog.get(&document.action_key()).unwrap();
        assert_eq!(request.action.primary.action_id, descriptor.key);
        assert_eq!(request.action.primary.level, Some(threshold.min_autonomy));
        assert_eq!(request.abstract_view.counts.revisions, u16::MAX);
        assert_eq!(request.concrete.subject_id.as_deref(), Some("doc"));
        let expected = if matches!(document, DocumentTypeKey::Plan | DocumentTypeKey::WorkBrief) {
            DecisionKind::PlanAcceptance
        } else {
            DecisionKind::ReviewAcceptance
        };
        assert_eq!(request.kind, expected);
        assert!(request
            .choices
            .contains(request.concrete.baseline_choice.as_ref().unwrap()));
    }
}

#[test]
fn asking_for_changes_invalidates_the_old_requirements_approval() {
    use tamma_workflows::requirements::{
        policy, DocRef, LocalBackend, ReqDecision, ReqReceipt, RequirementsBackend, Verdict,
    };
    let backend = LocalBackend { wait_secs: 60 };
    let initial = serde_json::to_string(&policy::State::initial(60)).unwrap();
    let proceed = ReqReceipt {
        verdict: Some(Verdict::Proceed),
        ..ReqReceipt::succeeded()
    };
    let draft = backend
        .next_step("run", &initial, 1, policy::ASSESS, &proceed, 0)
        .unwrap();
    let document = |byte: &str| DocRef {
        sha256: byte.repeat(64),
        byte_len: 42,
    };
    let write = |doc| ReqReceipt {
        document: Some(doc),
        ..ReqReceipt::succeeded()
    };
    let first = backend
        .next_step(
            "run",
            &draft.token,
            2,
            policy::WRITE,
            &write(document("a")),
            0,
        )
        .unwrap();
    let ReqDecision::Await(first_wait) = first.decision else {
        panic!("missing first approval")
    };
    let change = backend
        .respond(
            "req-1",
            &first.token,
            &first_wait.wait_id,
            "change",
            None,
            0,
        )
        .unwrap();
    let reassess = backend
        .next_step(
            "run",
            &change.token,
            3,
            policy::INCORPORATE,
            &ReqReceipt::succeeded(),
            0,
        )
        .unwrap();
    let rewrite = backend
        .next_step("run", &reassess.token, 4, policy::ASSESS, &proceed, 0)
        .unwrap();
    let second = backend
        .next_step(
            "run",
            &rewrite.token,
            5,
            policy::WRITE,
            &write(document("b")),
            0,
        )
        .unwrap();
    let ReqDecision::Await(second_wait) = &second.decision else {
        panic!("missing second approval")
    };
    assert_ne!(second_wait.wait_id, first_wait.wait_id);
    let stale = backend
        .respond(
            "req-1",
            &second.token,
            &first_wait.wait_id,
            "approve",
            None,
            1,
        )
        .unwrap();
    assert_eq!(stale.decision, second.decision);
    let approved = backend
        .respond(
            "req-1",
            &stale.token,
            &second_wait.wait_id,
            "approve",
            None,
            1,
        )
        .unwrap();
    assert!(
        matches!(approved.decision,ReqDecision::Complete{document:Some(ref doc),..} if *doc == document("b"))
    );
}

#[test]
fn each_catalog_stage_can_only_read_outputs_from_preceding_stages_of_the_right_type() {
    use std::collections::HashMap;
    use tamma_workflows::documents::DocumentTypeKey;
    use tamma_workflows::engine::{catalog, definition, StageDef};
    use tamma_workflows::repo_hygiene::LocalOp::*;
    let cloud = [
        "tamma-ai.issue-to-pr",
        "tamma-ai.bugfix-fast",
        "tamma-ai.parallel-feature",
    ]
    .map(|id| definition(id).unwrap());
    for workflow in catalog().into_iter().chain(cloud) {
        let mut previous = HashMap::new();
        for stage in &workflow.stages {
            let (document, mutating) = match stage {
                StageDef::Lifecycle { spec, review_of } => {
                    for input in &spec.input_stages {
                        assert!(
                            previous.contains_key(input.as_str()),
                            "{} -> {}",
                            input,
                            stage.id()
                        );
                    }
                    if let Some(input) = review_of {
                        assert_eq!(previous[input.as_str()], None);
                    }
                    (Some(spec.document_type), false)
                }
                StageDef::Implement {
                    plan_stage,
                    test_spec_stage,
                    ..
                } => {
                    assert_eq!(previous[plan_stage.as_str()], Some(DocumentTypeKey::Plan));
                    assert_eq!(
                        previous[test_spec_stage.as_str()],
                        Some(DocumentTypeKey::TestSpec)
                    );
                    (None, true)
                }
                StageDef::VisualVerify {
                    implement_stage,
                    plan_stage,
                    test_spec_stage,
                    ..
                } => {
                    assert_eq!(previous[implement_stage.as_str()], None);
                    assert_eq!(previous[plan_stage.as_str()], Some(DocumentTypeKey::Plan));
                    assert_eq!(
                        previous[test_spec_stage.as_str()],
                        Some(DocumentTypeKey::TestSpec)
                    );
                    (None, true)
                }
                StageDef::Effect { .. } | StageDef::Cloud { .. } => (None, true),
                StageDef::Local { op, .. } => (
                    None,
                    match op {
                        HygieneApply | CommitRun | CommitPush | WriteDocs => true,
                        HygieneCheck | HygienePropose | HygieneApprove | HygieneReport
                        | CommitStage | CommitCheck | CommitApprove | CommitReport
                        | StatusClassify | StatusGather | StatusReconcile | StatusAnswer
                        | StatusFixStale => false,
                    },
                ),
                // A shared local flow's step: each primitive says here whether it mutates.
                StageDef::Action { action, .. } => (
                    None,
                    match action.as_str() {
                        "repos.record" | "verify_gate" => true,
                        "repos.find" | "repos.report" => false,
                        other => panic!("say whether the primitive {other} mutates"),
                    },
                ),
                StageDef::Model { tools, review, .. } => (
                    None,
                    !*review && matches!(tools, tamma_workflows::shared_flows::ModelTools::Edit),
                ),
            };
            assert_eq!(stage.mutating(), mutating, "{}", stage.id());
            assert!(previous.insert(stage.id(), document).is_none());
        }
    }
}

#[test]
fn revision_notes_and_checklists_reach_the_next_coding_turn() {
    use tamma_workflows::devruns::stages::default_brief;
    for stage in coding::STAGE_IDS {
        let brief = default_brief(Kind::Coding, stage, &[]);
        for id in coding::required_checks(stage) {
            assert!(brief.contains(&format!("`{id}`")));
            assert!(!coding::check_text(stage, id).is_empty());
        }
        let mut state = coding::State::initial(&[], 60);
        stage.clone_into(&mut state.stage);
        state.is_revision = true;
        let state = state
            .with_notes(Some("  Fix the boundary\nthen verify.  "))
            .with_notes(Some(" "));
        let DevDecision::Execute { brief, .. } = state.decision() else {
            panic!("missing {stage} turn")
        };
        assert!(brief.contains("> Fix the boundary\n> then verify."));
    }
}

#[test]
fn lint_and_test_output_references_reopen_distinct_files_for_the_same_step() {
    use tamma_workflows::devruns::test_report::{
        lint_output_filename, save_full_output, test_output_filename,
    };
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap()
        .success());
    let test = test_output_filename("run/1", "Verify", 2);
    let lint = lint_output_filename("run/1", "Verify", 2);
    let a = save_full_output(root, None, &test, "all tests passed").unwrap();
    let b = save_full_output(root, None, &lint, "lint failed").unwrap();
    assert_ne!(a, b);
    assert_eq!(
        std::fs::read_to_string(root.join(a)).unwrap(),
        "all tests passed"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(b)).unwrap(),
        "lint failed"
    );
}

#[test]
fn cancelled_debug_tokens_remain_terminal_when_a_late_receipt_arrives() {
    let backend = LocalBackend {
        kind: Kind::Debug,
        wait_secs: 60,
        review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
    };
    let token = serde_json::to_string(&debug::State::initial(60)).unwrap();
    let stopped = backend.cancel(&token).unwrap();
    assert!(matches!(&stopped.decision,DevDecision::Halt{code,..} if code=="cancelled"));
    let late = backend
        .next_step(
            &stopped.token,
            1,
            debug::INTAKE,
            &StepReceipt::succeeded(),
            1,
        )
        .unwrap();
    assert!(late.stale);
    assert_eq!(late.token, stopped.token);
    assert_eq!(
        backend.cancel(&late.token).unwrap().decision,
        stopped.decision
    );
}

#[test]
fn persisted_lifecycle_outcomes_decode_using_their_wire_spelling() {
    use tamma_workflows::documents::LifecycleOutcome;
    for &outcome in LifecycleOutcome::ALL {
        let wire = serde_json::to_value(outcome).unwrap();
        assert_eq!(
            LifecycleOutcome::parse(wire.as_str().unwrap()),
            Some(outcome)
        );
    }
    assert_eq!(LifecycleOutcome::parse("unrecognised"), None);
}

#[test]
fn repeated_input_ids_are_distinct_only_when_their_document_kinds_differ() {
    use tamma_workflows::inputs::{InputKind, InputSet};
    let mut set = InputSet::new("adl.issue-to-pr", "implement", "implementer");
    for kind in [InputKind::Plan, InputKind::TestSpec, InputKind::Plan] {
        set.add(kind, "source-1");
    }
    assert_eq!(set.items().len(), 2);
    assert_eq!(
        set.kinds(),
        [InputKind::Plan, InputKind::TestSpec].into_iter().collect()
    );
    assert_eq!(set.payload()["total"], 2);
    for item in set.items() {
        assert_eq!(set.payload()["counts"][item.kind.as_str()], 1);
    }
}

#[test]
fn a_legacy_action_resolves_to_the_catalog_entry_and_the_environment_note_reflects_the_turn() {
    use tamma_workflows::governance::{canonical_id, environment_facts_note};
    let id = canonical_id("document-type:plan").unwrap();
    assert_eq!(id, "doc.accept.plan");
    assert_eq!(shipped_catalog().get(id).unwrap().key, id);
    assert_eq!(canonical_id("not-an-action"), None);
    let policy = AutonomyPolicy {
        global_dial: 100,
        ..Default::default()
    };
    let note = environment_facts_note(&policy, true, false, true);
    assert!(
        note.contains("dial 100, verified OS sandbox, read-only turn"),
        "{note}"
    );
    assert!(
        note.contains("running the confirmed project checks"),
        "{note}"
    );
}

#[test]
fn local_backends_identify_their_runs_and_need_no_remote_session() {
    use tamma_workflows::requirements::{LocalBackend as LocalRequirements, RequirementsBackend};
    for kind in [Kind::Coding, Kind::Debug] {
        let backend = LocalBackend {
            kind,
            wait_secs: 60,
            review_round_cap: tamma_workflows::devruns::coding::DEFAULT_REVIEW_ROUND_CAP,
        };
        let expected = match kind {
            Kind::Coding => "adl.coding",
            Kind::Debug => "adl.debug",
        };
        assert_eq!(backend.kind(), kind);
        assert_eq!(backend.workflow_id(), expected);
        assert_eq!(backend.engine(), "local");
        assert!(backend.available());
        assert!(backend.active(Some("local-thread")).unwrap().is_none());
    }
    let requirements = LocalRequirements::default();
    assert_eq!(requirements.engine(), "local");
    assert!(requirements.available());
    assert!(requirements.active(Some("local-thread")).unwrap().is_none());
}
