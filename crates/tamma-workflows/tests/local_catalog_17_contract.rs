//! Contract tests for the complete 17/17 Local-tier engineering flow catalog
//! (Epic D15, Waves 2 & 5: D15-8, D15-9, D15-10, D15-11, D15-12, D15-19).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use common::Harness;
use serde_json::json;
use tamma_core::roles::{is_legacy, CanonicalRole};
use tamma_workflows::engine::{self, StageDef};
use tamma_workflows::governance::shipped_catalog;
use tamma_workflows::inputs::{needs, InputKind, InputSet};
use tamma_workflows::local_catalog::{LOCAL_CANONICAL_ROLES, LOCAL_FLOW_IDS};

/// All 17 baseline Local-tier jobs from `docs/spec/FLOW-CATALOG.md` §4 Table 4.1:
/// `(catalog_id, definition_lookup_ids)`.
const BASELINE_LOCAL_17: &[(&str, &[&str])] = &[
    ("adl.triage", &["adl.triage"]),
    ("adl.requirements", &["adl.requirements"]),
    ("adl.research", &["adl.research"]),
    ("adl.plan", &["adl.plan"]),
    ("adl.spec", &["adl.spec"]),
    ("adl.ux-design", &["adl.ux-design"]),
    ("adl.issue-to-pr", &["adl.issue-to-pr"]),
    ("adl.coding", &["adl.coding"]),
    ("adl.test-authoring", &["adl.test-authoring"]),
    ("adl.refactor", &["adl.refactor"]),
    ("adl.debug", &["adl.debug"]),
    ("adl.bisect", &["adl.bisect"]),
    ("adl.flake-hunt", &["adl.flake-hunt"]),
    (
        "git-commit-push",
        &["git-commit-push", "adl.git-commit-push"],
    ),
    ("repo-hygiene", &["repo-hygiene", "adl.repo-hygiene"]),
    ("adl.new-project", &["adl.new-project"]),
    ("status-answer", &["status-answer", "adl.status-answer"]),
];

const LEGACY_ROLES: &[&str] = &[
    "triager",
    "planner",
    "implementer",
    "repairer",
    "analyst",
    "debugger",
    "coder",
    "senior_developer",
    "lead",
    "chat",
    "writer",
    "security",
    "qa",
    "qa-lead",
];

const LITE_AND_FULL_ONLY_ROLES: &[&str] = &[
    "tech_writer",
    "devops",
    "sre",
    "pentester",
    "dba",
    "scrum_master",
    "support",
];

fn stage_briefs(id: &str) -> Vec<(String, String, String)> {
    let def = engine::definition(id).unwrap_or_else(|| panic!("missing definition {id}"));
    def.stages
        .into_iter()
        .map(|s| match s {
            StageDef::Lifecycle { spec, .. } => (spec.stage_id, spec.role, spec.brief),
            other => panic!("expected lifecycle stage in {id}, got {other:?}"),
        })
        .collect()
}

fn combined_brief_text(id: &str) -> String {
    stage_briefs(id)
        .into_iter()
        .map(|(stage_id, _, brief)| format!("{stage_id}: {brief}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn all_17_baseline_local_jobs_appear_in_catalog_and_resolve_via_definition() {
    let catalog = engine::catalog();
    let catalog_ids: BTreeSet<&str> = catalog.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        catalog.len(),
        17,
        "expected exactly 17 Local-tier catalog flows, got {}: {:?}",
        catalog.len(),
        catalog_ids
    );
    assert_eq!(catalog_ids.len(), 17, "duplicate IDs in engine::catalog()");

    for (canonical_id, lookup_ids) in BASELINE_LOCAL_17 {
        assert!(
            catalog_ids.contains(canonical_id),
            "baseline Local flow `{canonical_id}` missing from engine::catalog()"
        );
        for lookup in *lookup_ids {
            let def = engine::definition(lookup).unwrap_or_else(|| {
                panic!("engine::definition({lookup:?}) must resolve baseline Local flow")
            });
            assert_eq!(
                def.id, *canonical_id,
                "engine::definition({lookup:?}) resolved to unexpected id `{}`",
                def.id
            );
            assert!(!def.stages.is_empty(), "{canonical_id} has no stages");
        }
    }
}

#[test]
fn all_10_new_local_flows_match_exact_wave_2_and_5_stage_graphs_and_roles() {
    let expected: &[(&str, &[(&str, &str)])] = &[
        (
            "adl.coding",
            &[
                ("design", "architect"),
                ("red", "developer"),
                ("green", "developer"),
                ("refactor", "developer"),
                ("verify", "tester"),
                ("self_review", "reviewer"),
            ],
        ),
        (
            "adl.debug",
            &[
                ("gather", "developer"),
                ("reproduce", "developer"),
                ("hypothesise", "developer"),
                ("fix", "developer"),
                ("verify", "tester"),
            ],
        ),
        (
            "adl.bisect",
            &[
                ("verify-bounds", "developer"),
                ("bisect-run", "developer"),
                ("culprit-report", "developer"),
            ],
        ),
        (
            "adl.flake-hunt",
            &[
                ("reproduce-trials", "tester"),
                ("classify-fix", "developer"),
                ("prove-zero-flakes", "tester"),
            ],
        ),
        (
            "adl.test-authoring",
            &[
                ("pick-targets", "tester"),
                ("characterization", "tester"),
                ("write-tests", "tester"),
                ("coverage-verify", "tester"),
                ("review", "reviewer"),
            ],
        ),
        (
            "adl.refactor",
            &[
                ("plan-refactor", "architect"),
                ("characterization", "tester"),
                ("apply-steps", "developer"),
                ("prove-tests-unchanged", "tester"),
                ("review", "reviewer"),
            ],
        ),
        (
            "adl.ux-design",
            &[
                ("user-flows", "ux_designer"),
                ("ui-spec-states", "ux_designer"),
                ("a11y-review", "ux_designer"),
                ("review", "reviewer"),
            ],
        ),
        (
            "adl.research",
            &[
                ("code-scan", "researcher"),
                ("history-owners", "researcher"),
                ("external-docs", "researcher"),
                ("summarize", "researcher"),
            ],
        ),
        (
            "adl.requirements",
            &[
                ("clarify", "product_owner"),
                ("scope-and-nfrs", "product_owner"),
                ("acceptance-criteria", "product_owner"),
            ],
        ),
        (
            "adl.new-project",
            &[
                ("requirements", "product_owner"),
                ("architecture", "architect"),
                ("scaffold", "developer"),
                ("verify", "tester"),
                ("review", "reviewer"),
            ],
        ),
    ];

    assert_eq!(expected.len(), LOCAL_FLOW_IDS.len());
    for (id, expected_stages) in expected {
        assert!(
            LOCAL_FLOW_IDS.contains(id),
            "{id} missing from LOCAL_FLOW_IDS"
        );
        let actual: Vec<(String, String)> = stage_briefs(id)
            .into_iter()
            .map(|(s, r, _)| (s, r))
            .collect();
        let want: Vec<(String, String)> = expected_stages
            .iter()
            .map(|(s, r)| ((*s).to_owned(), (*r).to_owned()))
            .collect();
        assert_eq!(actual, want, "stage graph mismatch for {id}");
    }
}

#[test]
fn every_stage_role_in_new_local_flows_is_strictly_one_of_the_8_local_canonical_roles() {
    let allowed: BTreeSet<&str> = LOCAL_CANONICAL_ROLES.iter().copied().collect();
    assert_eq!(allowed.len(), 8);

    for id in LOCAL_FLOW_IDS {
        let def = engine::definition(id).expect("definition exists");
        for (stage_id, role, _) in stage_briefs(id) {
            assert!(
                CanonicalRole::parse(&role).is_some(),
                "{id}.{stage_id} uses non-canonical role `{role}`"
            );
            assert!(
                !is_legacy(&role) && !LEGACY_ROLES.contains(&role.as_str()),
                "{id}.{stage_id} uses legacy role `{role}`"
            );
            assert!(
                !LITE_AND_FULL_ONLY_ROLES.contains(&role.as_str()),
                "{id}.{stage_id} uses Lite/Full-only role `{role}`"
            );
            assert!(
                allowed.contains(role.as_str()),
                "{id}.{stage_id} role `{role}` is not in the 8 Local canonical roles"
            );
        }
        for routing_role in def.routing_roles() {
            assert!(
                allowed.contains(routing_role),
                "{id} routing_roles() returned `{routing_role}` outside the 8 Local canonical roles"
            );
            assert!(
                !LEGACY_ROLES.contains(&routing_role),
                "{id} routing_roles() leaked legacy role `{routing_role}`"
            );
            assert!(
                !LITE_AND_FULL_ONLY_ROLES.contains(&routing_role),
                "{id} routing_roles() leaked Lite/Full-only role `{routing_role}`"
            );
        }
    }
}

#[test]
fn domain_contracts_are_enforced_in_stage_prompts() {
    // D15-12: adl.requirements enforces Scope (in/out/later) & NFRs
    let req_text = combined_brief_text("adl.requirements");
    assert!(
        req_text.contains("Scope") && req_text.contains("in/out/later") && req_text.contains("NFR"),
        "adl.requirements must enforce Scope (in/out/later) & NFRs: {req_text}"
    );

    // D15-8: adl.bisect requires good/bad repro flip
    let bisect_text = combined_brief_text("adl.bisect").to_ascii_lowercase();
    assert!(
        bisect_text.contains("good")
            && bisect_text.contains("bad")
            && bisect_text.contains("flip")
            && bisect_text.contains("git bisect"),
        "adl.bisect must require good/bad repro flip and git bisect: {bisect_text}"
    );

    // D15-8: adl.flake-hunt requires 0/N proof
    let flake_text = combined_brief_text("adl.flake-hunt");
    assert!(
        flake_text.contains("0/N")
            && flake_text.contains("failures_before > 0")
            && flake_text.contains("failures_after == 0"),
        "adl.flake-hunt must require 0/N stability proof: {flake_text}"
    );

    // D15-10: adl.refactor requires unchanged tests proof
    let refactor_text = combined_brief_text("adl.refactor");
    assert!(
        refactor_text.contains("red_hash_match == true")
            && refactor_text.contains("tests unchanged"),
        "adl.refactor must require unchanged tests proof: {refactor_text}"
    );

    // D15-11: adl.research requires file:line & pinned-version citations
    let research_text = combined_brief_text("adl.research");
    assert!(
        research_text.contains("file:line") && research_text.contains("pinned-version"),
        "adl.research must require file:line and pinned-version citations: {research_text}"
    );

    // D15-10: adl.ux-design requires token-grounded UI spec & all states
    let ux_text = combined_brief_text("adl.ux-design");
    for needle in ["token", "empty", "loading", "error", "longContent", "RTL"] {
        assert!(
            ux_text.contains(needle),
            "adl.ux-design must require `{needle}`: {ux_text}"
        );
    }

    // D15-19: adl.new-project forbids creating any weekly cron
    let new_project_text = combined_brief_text("adl.new-project").to_ascii_lowercase();
    assert!(
        new_project_text.contains("zero weekly cron")
            || new_project_text.contains("without creating any weekly cron"),
        "adl.new-project must forbid weekly cron creation: {new_project_text}"
    );
}

#[test]
fn all_10_new_local_flows_pass_governance_inputs_and_workflow_start() {
    let catalog = shipped_catalog();
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 80}), "local:test")
        .unwrap();

    for id in LOCAL_FLOW_IDS {
        let def = engine::definition(id).expect("definition resolves");
        let deliverable = def
            .deliverable_stage
            .as_deref()
            .unwrap_or_else(|| panic!("{id} missing deliverable_stage"));
        assert!(
            def.stages.iter().any(|s| s.id() == deliverable),
            "{id} deliverable_stage `{deliverable}` not found in stages"
        );

        for (i, stage) in def.stages.iter().enumerate() {
            assert!(
                catalog.get(&stage.action_key()).is_some(),
                "{id}.{} has ungoverned action key `{}`",
                stage.id(),
                stage.action_key()
            );
            assert!(
                stage.settle_declared(),
                "{id}.{} missing settle declaration",
                stage.id()
            );
            if let StageDef::Lifecycle { spec, .. } = stage {
                for upstream in &spec.input_stages {
                    assert!(
                        def.stages[..i].iter().any(|p| p.id() == upstream),
                        "{id}.{} references non-earlier input stage `{upstream}`",
                        spec.stage_id
                    );
                }
                let needed = needs(id, &spec.stage_id);
                assert!(
                    needed.contains(&InputKind::Request),
                    "inputs::needs({id:?}, {:?}) must require Request",
                    spec.stage_id
                );
                let available: BTreeSet<InputKind> = needed.iter().copied().collect();
                let mut set = InputSet::new(id, &spec.stage_id, &spec.role);
                for kind in needed {
                    set.add(*kind, &format!("doc-{}", kind.as_str()));
                }
                set.enforce(&available).unwrap_or_else(|err| {
                    panic!("InputSet::enforce failed for {id}.{}: {err}", spec.stage_id)
                });
            }
        }

        // Verify workflow.start accepts every new Local adl.* flow cleanly.
        let started = wf
            .workflow_start(
                json!({
                    "definition_id": id,
                    "issue_id": format!("ISSUE-{}", id.replace('.', "-")),
                    "project_id": "proj",
                    "repo_path": repo.to_string_lossy(),
                    "brief": format!("Execute local flow {id}."),
                    "title": format!("Run {id}"),
                    "dry_run": true,
                }),
                "local:test",
            )
            .unwrap_or_else(|err| panic!("workflow_start rejected `{id}`: {err}"));
        assert_eq!(
            started["status"], "dry_run_completed",
            "{id} did not complete dry run cleanly: {started}"
        );
        let planned_ids: Vec<&str> = started["outputs"]["planned"]
            .as_array()
            .expect("planned stages array")
            .iter()
            .map(|p| p["stage_id"].as_str().unwrap())
            .collect();
        let expected_ids: Vec<&str> = def.stages.iter().map(StageDef::id).collect();
        assert_eq!(
            planned_ids, expected_ids,
            "{id} dry_run planned stages mismatch"
        );
    }
}
