//! Story D15-4 & Wave 6 closing (`D15-24`) contract tests (`CT-1a`, `CT-1b`, `CT-2`, `CT-4`) for
//! `schemas/flow-catalog.v1.json` proving 17/17 Local, 40/40 Lite, and 120/120 Full executable
//! parity, exact canonical tier role sets (8 ⊂ 10 ⊂ 15), and unified terminal-end /
//! `RUN.REOPENED` event invariants.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use tamma_core::roles::{is_legacy, CanonicalRole, Tier};
use tamma_workflows::engine;
use tamma_workflows::flow_catalog::{
    check_settings_roles_match, load_shipped, parse_catalog, validate_all, validate_ct1a,
    validate_ct1b_local, validate_ct1b_local_against, validate_ct2, validate_ct4_events, JobArea,
    LifecycleEventKind, Pool, ReasonCode, RunLifecycleEvent, RunStatus, TierCounts,
};

fn ev(
    run_id: &str,
    generation: u64,
    event_type: LifecycleEventKind,
    stage_id: Option<&str>,
    role: Option<&str>,
    reason_code: Option<ReasonCode>,
) -> RunLifecycleEvent {
    RunLifecycleEvent {
        definition_id: "adl.issue-to-pr".into(),
        run_id: run_id.into(),
        generation,
        event_type,
        status: event_type.expected_status(),
        outcome: "ok".into(),
        terminal: event_type.is_terminal(),
        turn_id: Some("turn-1".into()),
        stage_id: stage_id.map(str::to_owned),
        role: role.map(str::to_owned),
        reason_code,
    }
}

// ============================================================================
// CT-1a: Planned Tier Nesting, Uniqueness, Baseline Counts & Canonical Roles
// ============================================================================

#[test]
fn ct1a_shipped_catalog_satisfies_planned_nesting_and_baseline_counts() {
    let catalog = load_shipped().expect("shipped catalog parses");
    validate_ct1a(&catalog).expect("CT-1a passes on shipped catalog");

    assert_eq!(catalog.schema_version, 1);
    assert_eq!(catalog.jobs.len(), 120);
    let planned_counts = catalog.planned_counts();
    let impl_counts = catalog.implemented_counts();
    assert_eq!(
        planned_counts,
        TierCounts {
            local: 17,
            lite: 40,
            full: 120,
        }
    );
    // D15-24 Wave 6 closing gate: 17/17 Local, 40/40 Lite, 120/120 Full implemented (17 < 40 < 120)
    // with zero unimplemented jobs remaining.
    assert_eq!(impl_counts, planned_counts);
    assert!(impl_counts.local < impl_counts.lite && impl_counts.lite < impl_counts.full);
    let unimplemented: Vec<&str> = catalog
        .jobs
        .iter()
        .filter(|j| {
            let planned: BTreeSet<Tier> = j.planned_tiers.iter().copied().collect();
            let implemented: BTreeSet<Tier> = j.implemented_tiers.iter().copied().collect();
            implemented != planned
        })
        .map(|j| j.job_id.as_str())
        .collect();
    assert!(
        unimplemented.is_empty(),
        "D15-24 requires zero unimplemented jobs remaining, found: {unimplemented:?}"
    );

    // Every area's baseline counts match docs/spec/FLOW-CATALOG.md §5.
    let area_counts = |area: JobArea| -> (usize, usize, usize) {
        let in_area: Vec<_> = catalog.jobs.iter().filter(|j| j.area == area).collect();
        (
            in_area
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Local))
                .count(),
            in_area
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Lite))
                .count(),
            in_area
                .iter()
                .filter(|j| j.planned_tiers.contains(&Tier::Full))
                .count(),
        )
    };
    assert_eq!(area_counts(JobArea::UnderstandAndDesign), (6, 11, 16));
    assert_eq!(area_counts(JobArea::CodeAndTest), (4, 12, 14));
    assert_eq!(
        area_counts(JobArea::DebugPerformanceAndDatabases),
        (3, 5, 14)
    );
    assert_eq!(
        area_counts(JobArea::ReviewShipOpsSecurityAndSupport),
        (2, 7, 27)
    );
    assert_eq!(area_counts(JobArea::DevopsSreAndInfrastructure), (1, 1, 26));
    assert_eq!(area_counts(JobArea::DocsTeamPmScrumAndStatus), (1, 4, 23));

    // Confirm status-answer is present across all 3 tiers and Wave 0 triage uses orchestrator on Local.
    let status_answer = catalog
        .job("status-answer")
        .expect("status-answer must be in catalog");
    assert_eq!(
        status_answer.planned_tiers,
        vec![Tier::Local, Tier::Lite, Tier::Full]
    );
    assert_eq!(
        catalog.job("triage").unwrap().ai_roles_by_tier.local,
        vec!["orchestrator"]
    );

    // Confirm pool assignments match architecture doc examples.
    assert_eq!(catalog.job("requirements").unwrap().pool, Pool::Desktop);
    assert_eq!(catalog.job("debug").unwrap().pool, Pool::Desktop);
    assert_eq!(catalog.job("preview-env").unwrap().pool, Pool::Saas);
    assert_eq!(catalog.job("host-maintenance").unwrap().pool, Pool::Saas);
    assert_eq!(catalog.job("release-train").unwrap().pool, Pool::Saas);
    assert_eq!(catalog.job("work").unwrap().pool, Pool::Both);
}

#[test]
fn ct1a_rejects_local_job_missing_lite_counterpart() {
    let mut catalog = load_shipped().unwrap();
    let job = catalog
        .jobs
        .iter_mut()
        .find(|j| j.job_id == "triage")
        .unwrap();
    job.planned_tiers = vec![Tier::Local, Tier::Full];
    job.lite_id = None;
    job.ai_roles_by_tier.lite.clear();

    let err = validate_ct1a(&catalog).expect_err("must reject Local job without Lite");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-1a" && v.subject == "triage" && v.message.contains("Lite")),
        "{err:?}"
    );
}

#[test]
fn ct1a_rejects_equal_or_inverted_tier_counts() {
    let mut catalog = load_shipped().unwrap();
    // Promote all Lite-only jobs to Local so local_count == lite_count == 40.
    for job in &mut catalog.jobs {
        if job.planned_tiers.contains(&Tier::Lite) && !job.planned_tiers.contains(&Tier::Local) {
            job.planned_tiers.insert(0, Tier::Local);
            job.local_id = Some(format!("adl.{}", job.job_id));
        }
    }
    let err = validate_ct1a(&catalog).expect_err("must reject local_count == lite_count");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-1a" && v.subject == "tier_counts"),
        "{err:?}"
    );
}

#[test]
fn ct1a_rejects_duplicate_ids() {
    let mut catalog = load_shipped().unwrap();
    catalog.jobs[1].job_id = catalog.jobs[0].job_id.clone();
    catalog.jobs[1].local_id = catalog.jobs[0].local_id.clone();
    catalog.jobs[1].lite_id = catalog.jobs[0].lite_id.clone();
    catalog.jobs[1].full_id = catalog.jobs[0].full_id.clone();

    let err = validate_ct1a(&catalog).expect_err("must reject duplicate IDs");
    let joined: String = err
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("duplicate job_id"), "{joined}");
    assert!(joined.contains("duplicate local_id"), "{joined}");
    assert!(joined.contains("duplicate lite_id"), "{joined}");
    assert!(joined.contains("duplicate full_id"), "{joined}");
}

#[test]
fn ct1a_rejects_legacy_role_names() {
    for legacy in [
        "triager",
        "planner",
        "implementer",
        "repairer",
        "security",
        "analyst",
    ] {
        let mut catalog = load_shipped().unwrap();
        catalog
            .jobs
            .iter_mut()
            .find(|j| j.job_id == "triage")
            .unwrap()
            .ai_roles_by_tier
            .local = vec![legacy.into()];

        let err = validate_ct1a(&catalog)
            .expect_err(&format!("must reject legacy role `{legacy}` in CT-1a"));
        assert!(
            err.iter()
                .any(|v| v.message.contains(legacy) && v.message.contains("legacy")),
            "expected legacy diagnostic for `{legacy}`, got: {err:?}"
        );
    }
}

#[test]
fn parse_catalog_rejects_unknown_fields_and_malformed_json() {
    assert!(parse_catalog("{not json").is_err());
    let mut v: serde_json::Value =
        serde_json::from_str(tamma_workflows::flow_catalog::SHIPPED_CATALOG_JSON).unwrap();
    v["unexpected_top_field"] = serde_json::json!(true);
    assert!(
        parse_catalog(&v.to_string()).is_err(),
        "deny_unknown_fields must reject unknown keys"
    );
}

// ============================================================================
// CT-1b: Executable Tier Resolution (Local engine::catalog() / definition())
// ============================================================================

#[test]
fn ct1b_shipped_local_implemented_jobs_resolve_to_executable_definitions() {
    let catalog = load_shipped().unwrap();
    validate_ct1b_local(&catalog).expect("CT-1b passes for shipped Local definitions");

    let impl_counts = catalog.implemented_counts();
    let engine_catalog = engine::catalog();
    assert_eq!(impl_counts.local, engine_catalog.len());
    assert_eq!(
        impl_counts,
        TierCounts {
            local: 17,
            lite: 40,
            full: 120,
        }
    );
    assert_eq!(impl_counts, catalog.planned_counts());
    assert!(impl_counts.local < impl_counts.lite && impl_counts.lite < impl_counts.full);

    // Every catalog job must have full tier implementation parity (zero unimplemented jobs).
    for job in &catalog.jobs {
        let planned: BTreeSet<Tier> = job.planned_tiers.iter().copied().collect();
        let implemented: BTreeSet<Tier> = job.implemented_tiers.iter().copied().collect();
        assert_eq!(
            implemented, planned,
            "job `{}` has unimplemented planned tiers: planned={planned:?}, implemented={implemented:?}",
            job.job_id
        );
    }

    // Exact 17-for-17 bijection between catalog local_ids and engine::catalog() / engine::definition().
    let engine_ids: BTreeSet<&str> = engine_catalog.iter().map(|d| d.id.as_str()).collect();
    let mut catalog_local_ids = BTreeSet::new();
    for job in catalog
        .jobs
        .iter()
        .filter(|j| j.implemented_tiers.contains(&Tier::Local))
    {
        let local_id = job.local_id.as_deref().expect("local_id set");
        assert!(
            catalog_local_ids.insert(local_id),
            "duplicate Local catalog local_id `{local_id}`"
        );
        assert!(
            engine_ids.contains(local_id),
            "Local job `{}` (`{local_id}`) missing from engine::catalog()",
            job.job_id
        );
        let def = engine::definition(local_id).unwrap_or_else(|| {
            panic!(
                "engine::definition({local_id:?}) must resolve Local job `{}`",
                job.job_id
            )
        });
        assert_eq!(
            def.id, local_id,
            "engine::definition({local_id:?}) resolved to mismatched id `{}`",
            def.id
        );
        assert!(
            !def.stages.is_empty(),
            "Local flow `{local_id}` must have executable stages"
        );
    }
    assert_eq!(catalog_local_ids.len(), 17);
    assert_eq!(catalog_local_ids, engine_ids);

    // Verify all 3 adl.* aliases resolve cleanly to their canonical Local catalog IDs.
    for (alias, canonical_id) in [
        ("adl.git-commit-push", "git-commit-push"),
        ("adl.repo-hygiene", "repo-hygiene"),
        ("adl.status-answer", "status-answer"),
    ] {
        let def = engine::definition(alias)
            .unwrap_or_else(|| panic!("alias engine::definition({alias:?}) must resolve"));
        assert_eq!(
            def.id, canonical_id,
            "alias `{alias}` resolved to unexpected id `{}`",
            def.id
        );
    }
}

#[test]
fn ct1b_rejects_local_implemented_job_without_executable_definition() {
    let mut catalog = load_shipped().unwrap();
    // Mark a non-Local job (`adr`) as implemented locally with a nonexistent local_id.
    let adr = catalog.jobs.iter_mut().find(|j| j.job_id == "adr").unwrap();
    adr.local_id = Some("adl.adr-unimplemented".into());
    adr.implemented_tiers.push(Tier::Local);

    let err = validate_ct1b_local(&catalog)
        .expect_err("CT-1b must fail when catalog claims an unimplemented local flow");
    assert!(
        err.iter().any(|v| v.gate == "CT-1b"
            && v.subject == "adr"
            && v.message.contains("adl.adr-unimplemented")),
        "{err:?}"
    );
}

#[test]
fn ct1b_rejects_untracked_executable_local_definition() {
    let mut catalog = load_shipped().unwrap();
    // Remove `local` from `adl.plan` while engine::catalog() still ships it.
    let plan = catalog
        .jobs
        .iter_mut()
        .find(|j| j.job_id == "plan")
        .unwrap();
    plan.implemented_tiers.retain(|t| *t != Tier::Local);

    let err = validate_ct1b_local_against(&catalog, &engine::catalog(), |id| {
        engine::definition(id).is_some()
    })
    .expect_err("CT-1b must fail when engine::catalog() ships an untracked definition");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-1b" && v.subject == "adl.plan"),
        "{err:?}"
    );
}

// ============================================================================
// CT-2: Canonical Role Derivation & SettingsRoles(T) Equality
// ============================================================================

#[test]
fn ct2_shipped_catalog_derives_exact_canonical_tier_roles() {
    let catalog = load_shipped().unwrap();
    validate_ct2(&catalog).expect("CT-2 passes on shipped catalog");
    validate_all(&catalog).expect("combined validate_all passes");

    let planned_local = catalog.planned_ai_roles_for_tier(Tier::Local);
    let planned_lite = catalog.planned_ai_roles_for_tier(Tier::Lite);
    let planned_full = catalog.planned_ai_roles_for_tier(Tier::Full);
    let impl_local_set = catalog.implemented_ai_roles_for_tier(Tier::Local);
    let impl_lite_set = catalog.implemented_ai_roles_for_tier(Tier::Lite);
    let impl_full_set = catalog.implemented_ai_roles_for_tier(Tier::Full);

    let expected_local: BTreeSet<CanonicalRole> = [
        CanonicalRole::Orchestrator,
        CanonicalRole::ProductOwner,
        CanonicalRole::Researcher,
        CanonicalRole::Architect,
        CanonicalRole::UxDesigner,
        CanonicalRole::Developer,
        CanonicalRole::Tester,
        CanonicalRole::Reviewer,
    ]
    .into_iter()
    .collect();
    let expected_lite: BTreeSet<CanonicalRole> = expected_local
        .iter()
        .copied()
        .chain([CanonicalRole::TechWriter, CanonicalRole::Dba])
        .collect();
    let expected_full: BTreeSet<CanonicalRole> = CanonicalRole::ALL.into_iter().collect();

    // Exact canonical role sets for both planned and implemented tiers: 8 ⊂ 10 ⊂ 15.
    assert_eq!(planned_local, expected_local);
    assert_eq!(planned_lite, expected_lite);
    assert_eq!(planned_full, expected_full);
    assert_eq!(impl_local_set, expected_local);
    assert_eq!(impl_lite_set, expected_lite);
    assert_eq!(impl_full_set, expected_full);
    assert_eq!(impl_local_set.len(), 8);
    assert_eq!(impl_lite_set.len(), 10);
    assert_eq!(impl_full_set.len(), 15);
    assert!(impl_local_set.is_subset(&impl_lite_set) && impl_local_set.len() < impl_lite_set.len());
    assert!(impl_lite_set.is_subset(&impl_full_set) && impl_lite_set.len() < impl_full_set.len());

    // Zero legacy role names anywhere in canonical_roles or any job's tier role lists.
    for role in &catalog.canonical_roles {
        assert!(!is_legacy(role), "legacy role `{role}` in canonical_roles");
        assert!(
            CanonicalRole::parse(role).is_some(),
            "non-canonical role `{role}` in canonical_roles"
        );
    }
    for job in &catalog.jobs {
        for tier in Tier::ALL {
            for role in job.ai_roles_by_tier.for_tier(tier) {
                assert!(
                    !is_legacy(role),
                    "legacy role `{role}` in `{}` ({})",
                    job.job_id,
                    tier.as_str()
                );
                assert!(
                    CanonicalRole::parse(role).is_some(),
                    "non-canonical role `{role}` in `{}` ({})",
                    job.job_id,
                    tier.as_str()
                );
            }
        }
    }

    // SettingsRoles(T) exact equality across Local (8), Lite (10), and Full (15).
    let impl_local: Vec<CanonicalRole> = impl_local_set.into_iter().collect();
    let impl_lite: Vec<CanonicalRole> = impl_lite_set.into_iter().collect();
    let impl_full: Vec<CanonicalRole> = impl_full_set.into_iter().collect();
    check_settings_roles_match(&catalog, Tier::Local, &impl_local)
        .expect("exact SettingsRoles(Local) (8 roles) passes");
    check_settings_roles_match(&catalog, Tier::Lite, &impl_lite)
        .expect("exact SettingsRoles(Lite) (10 roles) passes");
    check_settings_roles_match(&catalog, Tier::Full, &impl_full)
        .expect("exact SettingsRoles(Full) (15 roles) passes");

    // Adding an unused role (e.g. `sre`) to Local settings must fail CT-2.
    let mut with_unused = impl_local.clone();
    with_unused.push(CanonicalRole::Sre);
    let err = check_settings_roles_match(&catalog, Tier::Local, &with_unused)
        .expect_err("unused role in Settings must fail CT-2");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-2" && v.message.contains("sre")),
        "{err:?}"
    );

    // Omitting a required role from Local settings must fail CT-2.
    let mut missing_one = impl_local;
    let dropped = missing_one.pop().unwrap();
    let err = check_settings_roles_match(&catalog, Tier::Local, &missing_one)
        .expect_err("missing implemented role in Settings must fail CT-2");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-2" && v.message.contains(dropped.as_str())),
        "{err:?}"
    );
}

#[test]
fn ct2_rejects_legacy_role_in_tier_roles() {
    let mut catalog = load_shipped().unwrap();
    catalog
        .jobs
        .iter_mut()
        .find(|j| j.job_id == "work")
        .unwrap()
        .ai_roles_by_tier
        .full
        .push("implementer".into());

    let err = validate_ct2(&catalog).expect_err("CT-2 must reject legacy role `implementer`");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-2" && v.message.contains("implementer")),
        "{err:?}"
    );
}

// ============================================================================
// CT-4: Unified Terminal Ends, RUN.REOPENED Generation & STAGE.STARTED.role
// ============================================================================

#[test]
fn ct4_accepts_valid_lifecycle_pause_terminal_and_reopened_generation() {
    let stream = vec![
        ev("run-1", 1, LifecycleEventKind::RunStarted, None, None, None),
        ev(
            "run-1",
            1,
            LifecycleEventKind::StageStarted,
            Some("plan"),
            Some("architect"),
            None,
        ),
        ev(
            "run-1",
            1,
            LifecycleEventKind::RunPaused,
            Some("plan"),
            None,
            Some(ReasonCode::AwaitingHuman),
        ),
        ev(
            "run-1",
            1,
            LifecycleEventKind::StageCompleted,
            Some("plan"),
            Some("architect"),
            None,
        ),
        ev(
            "run-1",
            1,
            LifecycleEventKind::RunCancelled,
            None,
            None,
            Some(ReasonCode::UserStopped),
        ),
        ev(
            "run-1",
            2,
            LifecycleEventKind::RunReopened,
            None,
            None,
            Some(ReasonCode::ReopenedByUser),
        ),
        ev(
            "run-1",
            2,
            LifecycleEventKind::StageStarted,
            Some("implement"),
            Some("developer"),
            None,
        ),
        ev(
            "run-1",
            2,
            LifecycleEventKind::StageCompleted,
            Some("implement"),
            Some("developer"),
            None,
        ),
        ev(
            "run-1",
            2,
            LifecycleEventKind::RunCompleted,
            None,
            None,
            Some(ReasonCode::Completed),
        ),
    ];

    validate_ct4_events(&stream).expect("valid pause + terminal + reopen stream passes CT-4");
}

#[test]
fn ct4_rejects_two_terminal_events_in_same_generation() {
    let stream = vec![
        ev("run-2", 1, LifecycleEventKind::RunStarted, None, None, None),
        ev(
            "run-2",
            1,
            LifecycleEventKind::RunFailed,
            None,
            None,
            Some(ReasonCode::Failed),
        ),
        ev(
            "run-2",
            1,
            LifecycleEventKind::RunCancelled,
            None,
            None,
            Some(ReasonCode::UserCancelled),
        ),
    ];

    let err = validate_ct4_events(&stream)
        .expect_err("two terminal events in one generation must fail CT-4");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("second terminal event")),
        "{err:?}"
    );
}

#[test]
fn ct4_rejects_reopen_without_incrementing_generation_or_before_terminal() {
    // Reopen keeping same generation (1 -> 1) must fail.
    let same_gen = vec![
        ev("run-3", 1, LifecycleEventKind::RunStarted, None, None, None),
        ev(
            "run-3",
            1,
            LifecycleEventKind::RunHalted,
            None,
            None,
            Some(ReasonCode::HaltedSafety),
        ),
        ev(
            "run-3",
            1,
            LifecycleEventKind::RunReopened,
            None,
            None,
            Some(ReasonCode::ReopenedByUser),
        ),
    ];
    let err = validate_ct4_events(&same_gen).expect_err("reopen without generation+1 must fail");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("must increment generation")),
        "{err:?}"
    );

    // Reopen before any terminal event must fail.
    let before_terminal = vec![
        ev("run-4", 1, LifecycleEventKind::RunStarted, None, None, None),
        ev(
            "run-4",
            2,
            LifecycleEventKind::RunReopened,
            None,
            None,
            Some(ReasonCode::ReopenedByUser),
        ),
    ];
    let err =
        validate_ct4_events(&before_terminal).expect_err("reopen before terminal end must fail");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("before it has reached a terminal end")),
        "{err:?}"
    );
}

#[test]
fn ct4_rejects_missing_or_legacy_stage_started_role_and_mismatched_terminal_flag() {
    // Missing role on STAGE.STARTED
    let missing_role = vec![ev(
        "run-5",
        1,
        LifecycleEventKind::StageStarted,
        Some("triage"),
        None,
        None,
    )];
    let err =
        validate_ct4_events(&missing_role).expect_err("STAGE.STARTED without role must fail CT-4");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("canonical role")),
        "{err:?}"
    );

    // Legacy role on STAGE.STARTED
    let legacy_role = vec![ev(
        "run-6",
        1,
        LifecycleEventKind::StageStarted,
        Some("triage"),
        Some("triager"),
        None,
    )];
    let err = validate_ct4_events(&legacy_role)
        .expect_err("STAGE.STARTED with legacy role must fail CT-4");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("triager")),
        "{err:?}"
    );

    // RUN.PAUSED wrongly marked terminal: true
    let mut bad_pause = ev(
        "run-7",
        1,
        LifecycleEventKind::RunPaused,
        None,
        None,
        Some(ReasonCode::AwaitingHuman),
    );
    bad_pause.terminal = true;
    bad_pause.status = RunStatus::Paused;
    let err = validate_ct4_events(&[bad_pause])
        .expect_err("RUN.PAUSED with terminal=true must fail CT-4");
    assert!(
        err.iter()
            .any(|v| v.gate == "CT-4" && v.message.contains("terminal=false")),
        "{err:?}"
    );

    // Event JSON with unknown field is rejected by deny_unknown_fields.
    let bad_json = r#"{
        "definitionId": "adl.plan",
        "runId": "run-8",
        "generation": 1,
        "eventType": "RUN.STARTED",
        "status": "running",
        "outcome": "ok",
        "terminal": false,
        "sourceCodeLeak": "fn secret() {}"
    }"#;
    assert!(
        serde_json::from_str::<RunLifecycleEvent>(bad_json).is_err(),
        "CT-4 envelope must deny unknown fields"
    );
}
