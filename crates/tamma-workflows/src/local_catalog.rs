//! Local-tier engineering flow definitions (Epic D15, Waves 2 & 5: D15-8, D15-9, D15-10,
//! D15-11, D15-12, D15-19).
//!
//! Completes the 17 baseline Local-tier flows from `docs/spec/FLOW-CATALOG.md` §4 Table 4.1
//! alongside the 7 flows already defined in [`crate::engine::catalog`]:
//!
//! 1. `adl.coding` (D15-8): `design` -> `red` -> `green` -> `refactor` -> `verify` -> `self_review`
//! 2. `adl.debug` (D15-8): `gather` -> `reproduce` -> `hypothesise` -> `fix` -> `verify`
//! 3. `adl.bisect` (D15-8): `verify-bounds` -> `bisect-run` -> `culprit-report`
//! 4. `adl.flake-hunt` (D15-8): `reproduce-trials` -> `classify-fix` -> `prove-zero-flakes`
//! 5. `adl.test-authoring` (D15-9): `pick-targets` -> `characterization` -> `write-tests` -> `coverage-verify` -> `review`
//! 6. `adl.refactor` (D15-10): `plan-refactor` -> `characterization` -> `apply-steps` -> `prove-tests-unchanged` -> `review`
//! 7. `adl.ux-design` (D15-10): `user-flows` -> `ui-spec-states` -> `a11y-review` -> `review`
//! 8. `adl.research` (D15-11): `code-scan` -> `history-owners` -> `external-docs` -> `summarize`
//! 9. `adl.requirements` (D15-12): `clarify` -> `scope-and-nfrs` -> `acceptance-criteria`
//! 10. `adl.new-project` (D15-19): `requirements` -> `architecture` -> `scaffold` -> `verify` -> `review`
//!
//! Every stage uses strictly the 8 canonical Local AI roles (`orchestrator`, `product_owner`,
//! `developer`, `tester`, `architect`, `reviewer`, `researcher`, `ux_designer`) — zero legacy
//! role aliases and zero Lite/Full-only roles.

use crate::documents::{DocumentTypeKey as K, ReferenceSets};
use crate::engine::{StageDef, WorkflowDefinition};
use crate::lifecycle::StageSpec;

/// The 8 canonical Local-tier AI roles allowed across Local flow definitions.
pub const LOCAL_CANONICAL_ROLES: &[&str] = &[
    "orchestrator",
    "product_owner",
    "developer",
    "tester",
    "architect",
    "reviewer",
    "researcher",
    "ux_designer",
];

/// Workflow definition IDs provided by this module.
pub const LOCAL_FLOW_IDS: &[&str] = &[
    "adl.coding",
    "adl.debug",
    "adl.bisect",
    "adl.flake-hunt",
    "adl.test-authoring",
    "adl.refactor",
    "adl.ux-design",
    "adl.research",
    "adl.requirements",
    "adl.new-project",
];

fn stage(
    stage_id: &str,
    document_type: K,
    role: &str,
    action: &str,
    brief: &str,
    inputs: &[&str],
) -> StageDef {
    StageDef::Lifecycle {
        spec: Box::new(StageSpec {
            stage_id: stage_id.into(),
            document_type,
            role: role.into(),
            action: action.into(),
            brief: brief.into(),
            input_stages: inputs.iter().map(|s| (*s).to_owned()).collect(),
            reviewers: 0,
            subject: None,
            refs: ReferenceSets::default(),
            settle: None,
            skill: None,
        }),
        review_of: None,
    }
}

/// D15-8: Local aligned TDD coding flow.
pub fn coding() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.coding".into(),
        version: 1,
        title: "TDD coding loop".into(),
        description: "Design -> red -> green -> refactor -> verify (format, typecheck, targeted/full tests, coverage) -> self-review.".into(),
        stages: vec![
            stage(
                "design",
                K::Design,
                "architect",
                "design-change",
                "Design the change against repository conventions and requirements: define interfaces, error handling, structured logging without secrets or PII, observability, and data safety before writing tests or code.",
                &[],
            ),
            stage(
                "red",
                K::TestSpec,
                "developer",
                "write-red-tests",
                "Author failing tests first (supporting multi-cycle TDD) covering every acceptance criterion, edge case, and failure path. Verify new tests fail on base code for missing behaviour while existing guard tests pass.",
                &["design"],
            ),
            stage(
                "green",
                K::Prose,
                "developer",
                "implement-green",
                "Implement the minimal code change against the design so all tests pass without editing locked red tests (red_hash_match == true). If a red test is genuinely wrong, record red_change_reason for reviewer decision instead of silently mutating tests.",
                &["design", "red"],
            ),
            stage(
                "refactor",
                K::Prose,
                "developer",
                "refactor-code",
                "Clean up the implementation for clarity and maintainability without altering behaviour, keeping every test green and all locked red tests untouched.",
                &["design", "green"],
            ),
            stage(
                "verify",
                K::Findings,
                "tester",
                "verify-coding",
                "Run format, typecheck, targeted-first then full test suite and report computed test_counts, red_hash_match == true, and measured diff/line/branch coverage (coverage.threshold_met == true).",
                &["design", "red", "green", "refactor"],
            ),
            stage(
                "self_review",
                K::Review,
                "reviewer",
                "self-review",
                "Perform independent review over the diff and verification proof, checking diff-triggered concurrency, async, i18n, a11y, feature flags, and design principles (SOLID, KISS, YAGNI, DRY).",
                &["design", "red", "green", "refactor", "verify"],
            ),
        ],
        deliverable_stage: Some("self_review".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-8: Local root-cause debugging flow.
pub fn debug() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.debug".into(),
        version: 1,
        title: "Root-cause debug".into(),
        description: "Gather real evidence -> reproduce & minimise -> hypothesise -> fix -> verify without masking.".into(),
        stages: vec![
            stage(
                "gather",
                K::Findings,
                "developer",
                "gather-debug-evidence",
                "Gather real logs, stack traces, environment differences, git history/blame, and exact file:line code reads. Never fabricate blame or placeholder snippets.",
                &[],
            ),
            stage(
                "reproduce",
                K::TestSpec,
                "developer",
                "reproduce-bug",
                "Build a minimal deterministic reproduction (or concurrent repro path) that reliably fails on the base revision and isolates the defect.",
                &["gather"],
            ),
            stage(
                "hypothesise",
                K::Diagnosis,
                "developer",
                "hypothesise-root-cause",
                "Rank concrete root-cause hypotheses against gathered evidence and reproduction output, confirming the exact failure mechanism with real file:line citations.",
                &["gather", "reproduce"],
            ),
            stage(
                "fix",
                K::Prose,
                "developer",
                "apply-debug-fix",
                "Implement the minimal root-cause fix without masking symptoms (no catch-all swallows, skipped tests, or weakened assertions).",
                &["gather", "reproduce", "hypothesise"],
            ),
            stage(
                "verify",
                K::Findings,
                "tester",
                "verify-debug-fix",
                "Prove the reproduction fails on base and passes on the fix with zero masking signs, and confirm the full regression test suite passes.",
                &["reproduce", "hypothesise", "fix"],
            ),
        ],
        deliverable_stage: Some("verify".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-8: Local git bisect culprit isolation flow.
pub fn bisect() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.bisect".into(),
        version: 1,
        title: "Git bisect culprit".into(),
        description: "Verify good/bad bounds with a repro script flip -> run git bisect -> report exact culprit SHA.".into(),
        stages: vec![
            stage(
                "verify-bounds",
                K::Findings,
                "developer",
                "verify-bisect-bounds",
                "Verify the reproduction script flips cleanly between good and bad bounds: confirm the repro passes on the good commit SHA and fails on the bad commit SHA. Reject bounds where the repro does not flip between good and bad.",
                &[],
            ),
            stage(
                "bisect-run",
                K::Diagnosis,
                "developer",
                "run-git-bisect",
                "Execute git bisect run across the verified good..bad bounds using the repro script and record each bisect step until the first bad commit is isolated.",
                &["verify-bounds"],
            ),
            stage(
                "culprit-report",
                K::Findings,
                "developer",
                "report-bisect-culprit",
                "Report the exact culprit commit SHA where the repro flips from passing on its parent to failing on the culprit, citing the commit diff and affected file:line locations.",
                &["verify-bounds", "bisect-run"],
            ),
        ],
        deliverable_stage: Some("culprit-report".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-8: Local flaky test reproduction, classification, fix, and 0/N stability proof flow.
pub fn flake_hunt() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.flake-hunt".into(),
        version: 1,
        title: "Hunt and fix flaky tests".into(),
        description: "Reproduce over N varied trials -> classify and fix root cause -> prove 0/N failures.".into(),
        stages: vec![
            stage(
                "reproduce-trials",
                K::Findings,
                "tester",
                "reproduce-flake-trials",
                "Run N varied-order, varied-seed, and parallel trials to reproduce flakiness and record baseline stability with failures_before > 0.",
                &[],
            ),
            stage(
                "classify-fix",
                K::Diagnosis,
                "developer",
                "classify-and-fix-flake",
                "Classify the flake root cause (shared state, race condition, clock/timer dependency, port collision, ordering, or nondeterministic seed) and implement a durable fix rather than quarantining or weakening assertions.",
                &["reproduce-trials"],
            ),
            stage(
                "prove-zero-flakes",
                K::Findings,
                "tester",
                "prove-zero-flakes",
                "Re-run the full N varied trials after the fix and prove 0/N failures (failures_after == 0 over N varied runs). Refuse to mark fixed while failures_after > 0.",
                &["reproduce-trials", "classify-fix"],
            ),
        ],
        deliverable_stage: Some("prove-zero-flakes".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-9: Local test authoring and measured coverage verification flow.
pub fn test_authoring() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.test-authoring".into(),
        version: 1,
        title: "Author tests and verify coverage".into(),
        description: "Pick uncovered targets -> characterization tests -> write tests -> verify measured coverage -> review.".into(),
        stages: vec![
            stage(
                "pick-targets",
                K::TestPlan,
                "tester",
                "pick-test-targets",
                "Inspect the codebase and rank high-risk uncovered functions, branches, and error paths to target for new tests.",
                &[],
            ),
            stage(
                "characterization",
                K::TestSpec,
                "tester",
                "specify-characterization-tests",
                "Specify characterization tests that pin current observable behaviour, edge cases, and error paths before expanding test coverage.",
                &["pick-targets"],
            ),
            stage(
                "write-tests",
                K::Prose,
                "tester",
                "write-tests",
                "Write deterministic, assertion-bearing unit and integration tests matching project conventions that catch real regressions (never write assertion-free tests).",
                &["pick-targets", "characterization"],
            ),
            stage(
                "coverage-verify",
                K::Findings,
                "tester",
                "verify-test-coverage",
                "Run the test suite and verify computed line/branch coverage rises cleanly with all new and existing tests passing.",
                &["pick-targets", "write-tests"],
            ),
            stage(
                "review",
                K::Review,
                "reviewer",
                "review-tests",
                "Independently review authored tests for meaningful assertions, edge-case coverage, determinism, and isolation without weakening existing checks.",
                &["pick-targets", "characterization", "write-tests", "coverage-verify"],
            ),
        ],
        deliverable_stage: Some("review".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-10: Local behaviour-preserving refactoring flow with locked tests.
pub fn refactor() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.refactor".into(),
        version: 1,
        title: "Behaviour-preserving refactor".into(),
        description: "Plan refactor -> characterization tests -> apply steps with locked tests -> prove tests unchanged and green -> review.".into(),
        stages: vec![
            stage(
                "plan-refactor",
                K::Plan,
                "architect",
                "plan-refactor",
                "Plan ordered, incremental, behaviour-preserving refactoring steps improving modularity and design principles (SOLID, KISS, YAGNI, DRY) without altering external contracts.",
                &[],
            ),
            stage(
                "characterization",
                K::TestSpec,
                "tester",
                "characterize-before-refactor",
                "Identify and SHA-lock existing and characterization tests that pin current observable behaviour before production code changes begin.",
                &["plan-refactor"],
            ),
            stage(
                "apply-steps",
                K::Prose,
                "developer",
                "apply-refactor-steps",
                "Apply the planned refactoring steps strictly in production code while leaving every locked test file completely untouched.",
                &["plan-refactor", "characterization"],
            ),
            stage(
                "prove-tests-unchanged",
                K::Findings,
                "tester",
                "prove-tests-unchanged",
                "Prove all locked test files are unchanged (red_hash_match == true, tests unchanged) and the full test suite passes green with zero behavioural regressions.",
                &["characterization", "apply-steps"],
            ),
            stage(
                "review",
                K::Review,
                "reviewer",
                "review-refactor",
                "Review the refactoring diff and unchanged-tests proof for behavioural equivalence, readability, and adherence to the refactor plan.",
                &["plan-refactor", "apply-steps", "prove-tests-unchanged"],
            ),
        ],
        deliverable_stage: Some("review".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-10: Local standalone UX design flow grounded in repository tokens and states.
pub fn ux_design() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.ux-design".into(),
        version: 1,
        title: "UX & token-grounded UI design".into(),
        description: "User flows -> token-grounded UI spec & states -> accessibility review -> independent review.".into(),
        stages: vec![
            stage(
                "user-flows",
                K::UxSpec,
                "ux_designer",
                "design-user-flows",
                "Map end-to-end user flows, primary tasks, navigation paths, and state transitions grounded in the repository's existing design system and user goals.",
                &[],
            ),
            stage(
                "ui-spec-states",
                K::UxSpec,
                "ux_designer",
                "design-ui-spec-states",
                "Produce a token-grounded UI specification citing verified repository design tokens and reusable components (never invent unknown tokens) and covering all required UI states: empty, loading, error, longContent, and RTL.",
                &["user-flows"],
            ),
            stage(
                "a11y-review",
                K::UxSpec,
                "ux_designer",
                "audit-ux-a11y",
                "Audit accessibility across every screen and state: WCAG AA contrast, keyboard navigation, focus order, semantic landmarks, screen-reader labels, and responsive breakpoints.",
                &["user-flows", "ui-spec-states"],
            ),
            stage(
                "review",
                K::Review,
                "reviewer",
                "review-ux-design",
                "Independently review the user flows, token-grounded UI spec, completeness of empty/loading/error/longContent/RTL states, and accessibility audit.",
                &["user-flows", "ui-spec-states", "a11y-review"],
            ),
        ],
        deliverable_stage: Some("review".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-11: Local cited codebase, history/owners, and pinned-version external docs research flow.
pub fn research() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.research".into(),
        version: 1,
        title: "Cited codebase & docs research".into(),
        description: "Code scan -> git history & owners -> pinned-version external docs -> evidence-cited summary.".into(),
        stages: vec![
            stage(
                "code-scan",
                K::Findings,
                "researcher",
                "research-code-scan",
                "Scan the codebase for relevant modules, call paths, types, and behaviours; cite exact file:line references for every finding and verify freshness against current HEAD.",
                &[],
            ),
            stage(
                "history-owners",
                K::Findings,
                "researcher",
                "research-history-owners",
                "Inspect git history, related commits/PRs, and code owners to establish design context and ownership using real commit SHAs and file:line citations.",
                &["code-scan"],
            ),
            stage(
                "external-docs",
                K::Findings,
                "researcher",
                "research-external-docs",
                "Consult external library and API documentation strictly at the pinned version recorded in repository lockfiles/manifests and cite pinned-version documentation URLs.",
                &["code-scan"],
            ),
            stage(
                "summarize",
                K::Findings,
                "researcher",
                "research-summarize",
                "Synthesize concise findings where every claim carries an exact file:line citation or pinned-version documentation URL and HEAD freshness is verified.",
                &["code-scan", "history-owners", "external-docs"],
            ),
        ],
        deliverable_stage: Some("summarize".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-12: Local requirements clarification, Scope (in/out/later) & NFRs, and acceptance criteria flow.
pub fn requirements() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.requirements".into(),
        version: 1,
        title: "Clarify & write requirements".into(),
        description: "Clarify ambiguity -> define Scope (in/out/later) & NFRs -> write testable acceptance criteria.".into(),
        stages: vec![
            stage(
                "clarify",
                K::Clarification,
                "product_owner",
                "clarify-requirements",
                "Assess clarity of the request, surface ambiguities and assumptions, and frame focused clarifying questions (<=5) with sensible defaults.",
                &[],
            ),
            stage(
                "scope-and-nfrs",
                K::Prose,
                "product_owner",
                "define-scope-and-nfrs",
                "Define explicit Scope (in/out/later: in-scope, out-of-scope, and deferred later items) and non-functional requirements (NFRs: performance, security, reliability, accessibility, privacy, observability). Never accept a requirements document missing Scope (in/out/later) or NFRs.",
                &["clarify"],
            ),
            stage(
                "acceptance-criteria",
                K::AcceptanceCriteria,
                "product_owner",
                "write-acceptance-criteria",
                "Produce numbered, testable acceptance criteria (AC-1, AC-2, ...) aligned with the defined Scope (in/out/later) and NFRs, each stating a concrete observable outcome.",
                &["clarify", "scope-and-nfrs"],
            ),
        ],
        deliverable_stage: Some("acceptance-criteria".into()),
        hidden_from_orchestrator: false,
    }
}

/// D15-19: Local new-project onboarding and scaffolding flow.
pub fn new_project() -> WorkflowDefinition {
    WorkflowDefinition {
        id: "adl.new-project".into(),
        version: 1,
        title: "Onboard & scaffold new project".into(),
        description: "Capture requirements -> define architecture -> scaffold repo, starter instructions & checks -> verify -> review.".into(),
        stages: vec![
            stage(
                "requirements",
                K::AcceptanceCriteria,
                "product_owner",
                "new-project-requirements",
                "Capture project goals, target stack, initial Scope (in/out/later), NFRs, and starter acceptance criteria for onboarding the project.",
                &[],
            ),
            stage(
                "architecture",
                K::Design,
                "architect",
                "new-project-architecture",
                "Define initial repository layout, module boundaries, toolchain/build/test conventions, starter instructions, and repository hygiene setup with zero weekly cron.",
                &["requirements"],
            ),
            stage(
                "scaffold",
                K::Prose,
                "developer",
                "new-project-scaffold",
                "Probe git/remote/toolchain state and scaffold starter files, project instructions, and discovered build/test/lint commands cleanly without creating any weekly cron.",
                &["requirements", "architecture"],
            ),
            stage(
                "verify",
                K::Findings,
                "tester",
                "new-project-verify",
                "Verify the scaffolded project builds cleanly, discovered test and lint commands pass, and repository hygiene checks report clean status.",
                &["requirements", "architecture", "scaffold"],
            ),
            stage(
                "review",
                K::Review,
                "reviewer",
                "new-project-review",
                "Review the project onboarding output, starter architecture, verified build/test checks, and hygiene readiness before hand-off.",
                &["requirements", "architecture", "scaffold", "verify"],
            ),
        ],
        deliverable_stage: Some("review".into()),
        hidden_from_orchestrator: false,
    }
}

/// All 10 remaining Local-tier engineering flow definitions (Waves 2 & 5).
pub fn definitions() -> Vec<WorkflowDefinition> {
    vec![
        coding(),
        debug(),
        bisect(),
        flake_hunt(),
        test_authoring(),
        refactor(),
        ux_design(),
        research(),
        requirements(),
        new_project(),
    ]
}
