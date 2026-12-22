//! Engine 10 daemon-level tests for multi-seat review execution (`DaemonExecutor`):
//! - strict cross-provider author exclusion (unfillable seats -> `Undecided`, zero turns on author),
//! - unknown author fails closed to `Undecided`,
//! - rejected panel with an approving seat never grants `delivery.approved` or clears `delivery.refused`,
//! - passing panel persists combined seat output and approves delivery,
//! - mutating `allowed_tools` on a seat review aborts closed.

use super::*;
use serde_json::json;
use tamma_brain_client::driver::{ExactCallExecutor, SeatReviewOutcome, StepContext};
use tamma_brain_client::protocol::{
    ExactCall, ModelTier, ReviewPassRule, ReviewVotes, Role, StepDirective,
};
use tamma_core::roles::CanonicalRole;
use tamma_providers::drivers::ScriptedFactory;
use tokio_util::sync::CancellationToken;

fn panel_directive(
    seats: Vec<CanonicalRole>,
    pass: ReviewPassRule,
    tools: Vec<String>,
) -> StepDirective {
    StepDirective {
        step_id: "step-seat-panel".into(),
        step_seq: 3,
        stage_id: "review_panel".into(),
        pack_version: "made-up@1.0.0".into(),
        workflow_version: "1".into(),
        role: Role::Reviewer,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: "Review the made-up widget change.".into(),
        acceptance_checks: Vec::new(),
        exact_calls: vec![ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: tools,
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        }],
        max_retries: 0,
        directive_hash: "c".repeat(64),
        expires_at_ms: u64::MAX,
        watermark_id: "wm-seats".into(),
        review_vote: Some(true),
        output_schema: Some("review_vote".into()),
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats,
        pass: Some(pass),
        count_targets: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seat_review_excludes_author_provider_and_routes_only_to_independent_provider() {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut cfg = crate::DaemonConfig::new(root);
    let pids = tamma_core::agent_pids::AgentPidRegistry::new();
    let factory = ScriptedFactory::new();
    cfg.providers.factory = factory.clone();
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(vec![(
        "HOME".into(),
        dir.path().to_string_lossy().into_owned(),
    )]);
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();

    let hub = Arc::new(
        ProviderHub::open(
            cfg.providers,
            tamma_providers::events::null_sink(),
            pids.clone(),
        )
        .unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "claude-author",
            "driver": "claude",
            "account_home": "isolated",
            "models": ["opus"]
        }))
        .unwrap(),
    )
    .unwrap();
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "codex-reviewer",
            "driver": "codex",
            "account_home": "isolated",
            "models": ["gpt-5"]
        }))
        .unwrap(),
    )
    .unwrap();

    // `reviewer` has both Claude and Codex ranked; `tester` has ONLY Claude ranked;
    // `architect` has Codex ranked.
    hub.set_roles(
        serde_json::from_value(json!({"roles": [
            {"role": "reviewer", "entries": [
                {"instance_id": "claude-author", "model": "opus"},
                {"instance_id": "codex-reviewer", "model": "gpt-5"}
            ]},
            {"role": "tester", "entries": [
                {"instance_id": "claude-author", "model": "opus"}
            ]},
            {"role": "architect", "entries": [
                {"instance_id": "codex-reviewer", "model": "gpt-5"}
            ]}
        ]}))
        .unwrap(),
    )
    .unwrap();

    let claude_acct = factory.account("claude-author");
    let codex_acct = factory.account("codex-reviewer");
    codex_acct.next_turn_from(|req| {
        assert!(req.input.contains("Review seat role: reviewer."));
        super::triage_run::reply(json!({"verdict": "approve", "issues": []}).to_string())
    });
    codex_acct.next_turn_from(|req| {
        assert!(req.input.contains("Review seat role: architect."));
        super::triage_run::reply(
            json!({
                "verdict": "request_changes",
                "issues": [{"id": "ARCH-1", "severity": "blocking", "description": "Missing boundary"}]
            })
            .to_string(),
        )
    });

    let wf =
        Arc::new(Workflows::open(cfg.workflows, super::shell_approvals::gate_events()).unwrap());
    wf.set_kicker(Arc::new(|_| {}));
    wf.governance_dial_set(json!({"value": 100}), "desktop")
        .unwrap();
    let workspace = dir.path().join("repo");
    std::fs::create_dir_all(&workspace).unwrap();
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj-seats",
                "brief": "Seat exclusion test",
                "dry_run": true,
                "wait": false
            }),
            "desktop",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.issue-to-pr".into(),
        definition_version: 1,
        project_id: "proj-seats".into(),
        issue_id: String::new(),
        correlation_id: wf_id,
        status: "running".into(),
        generation: started["generation"].as_i64().unwrap(),
        dry_run: true,
        graph: Vec::new(),
        stage_index: 0,
        params: json!({"brief": "Seat exclusion test"}),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: tamma_core::now_rfc3339(),
        updated_at: tamma_core::now_rfc3339(),
    };

    let exec = DaemonExecutor::new(
        Some(hub),
        Some(workspace),
        Arc::downgrade(&wf),
        Some(row.clone()),
        pids,
    );
    // Simulate that `claude-author` authored the change AND a prior delivery was refused.
    {
        let mut d = exec.delivery.lock().unwrap();
        d.authors.push(tamma_providers::model_kinds::TurnAuthor {
            provider_instance_id: "claude-author".into(),
            models: tamma_providers::model_kinds::TurnModels::default(),
        });
        d.refused = true;
    }

    let cancel = CancellationToken::new();
    let directive = panel_directive(
        vec![
            CanonicalRole::Reviewer,
            CanonicalRole::Tester,
            CanonicalRole::Architect,
        ],
        ReviewPassRule::Majority,
        vec!["read".into()],
    );
    let ctx = StepContext {
        run_id: "run-seats-daemon",
        depth: 0,
        directive: &directive,
        cancel: &cancel,
    };

    // Seat 0 (reviewer): skips `claude-author`, runs on `codex-reviewer`, votes approve.
    let seat0 = exec.execute_seat_review(
        &ctx,
        CanonicalRole::Reviewer,
        0,
        &ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        },
    );
    assert!(matches!(
        seat0,
        SeatReviewOutcome::Voted { approved: true, .. }
    ));
    // Individual approving seat MUST NOT set delivery.approved before panel finishes.
    assert!(!exec.delivery.lock().unwrap().approved);
    assert!(exec.delivery.lock().unwrap().refused);

    // Seat 1 (tester): only `claude-author` is ranked -> cannot fill without author provider -> Undecided.
    let seat1 = exec.execute_seat_review(
        &ctx,
        CanonicalRole::Tester,
        1,
        &ExactCall::ProviderTurn {
            role: Role::Tester,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        },
    );
    assert!(matches!(seat1, SeatReviewOutcome::Undecided { .. }));

    // Seat 2 (architect): runs on `codex-reviewer`, votes reject.
    let seat2 = exec.execute_seat_review(
        &ctx,
        CanonicalRole::Architect,
        2,
        &ExactCall::ProviderTurn {
            role: Role::Architect,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        },
    );
    assert!(matches!(
        seat2,
        SeatReviewOutcome::Voted {
            approved: false,
            ..
        }
    ));
    // Author provider MUST have executed zero turns; non-author provider executed both filled seats.
    assert!(claude_acct.requests().is_empty());
    assert_eq!(codex_acct.requests().len(), 2);

    // Panel tally is 1 approved, 1 rejected, 1 undecided -> majority fails (passed = false).
    let votes = ReviewVotes {
        approved: 1,
        rejected: 1,
        undecided: 1,
    };
    assert!(!ReviewPassRule::Majority.passes(votes, 3));
    exec.finish_seat_review(&ctx, false, votes).unwrap();
    // Rejected panel MUST keep delivery.approved == false and delivery.refused == true.
    assert!(!exec.delivery.lock().unwrap().approved);
    assert!(exec.delivery.lock().unwrap().refused);
    // Combined seat output was persisted locally under the stage id.
    let saved = wf
        .cloud_step_output_by_stage(&row.workflow_id, "run-seats-daemon", "review_panel")
        .unwrap()
        .expect("saved panel output");
    assert!(saved.text.contains("Seat: reviewer (approved)"));
    assert!(saved.text.contains("Seat: architect (rejected)"));

    // A passing panel updates delivery.approved = true and clears delivery.refused.
    exec.finish_seat_review(
        &ctx,
        true,
        ReviewVotes {
            approved: 2,
            rejected: 0,
            undecided: 1,
        },
    )
    .unwrap();
    assert!(exec.delivery.lock().unwrap().approved);
    assert!(!exec.delivery.lock().unwrap().refused);

    // Unknown author fails closed to Undecided without launching any turn.
    {
        let mut d = exec.delivery.lock().unwrap();
        d.authors.push(tamma_providers::model_kinds::TurnAuthor {
            provider_instance_id: "deleted-author".into(),
            models: tamma_providers::model_kinds::TurnModels::default(),
        });
    }
    let unknown_author_seat = exec.execute_seat_review(
        &ctx,
        CanonicalRole::Reviewer,
        0,
        &ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        },
    );
    assert!(matches!(
        unknown_author_seat,
        SeatReviewOutcome::Undecided { .. }
    ));

    // Mutating allowed_tools on a seat review aborts closed.
    let mutating_seat = exec.execute_seat_review(
        &ctx,
        CanonicalRole::Reviewer,
        0,
        &ExactCall::ProviderTurn {
            role: Role::Reviewer,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["edit".into()],
            max_turns: Some(4),
            skill: None,
            timeout_ms: None,
        },
    );
    match mutating_seat {
        SeatReviewOutcome::Aborted(o) => {
            assert_eq!(
                o.note.as_deref(),
                Some("provider_turn.invalid_tool_allowlist")
            );
        }
        other => panic!("expected Aborted for mutating seat tool, got {other:?}"),
    }
}
