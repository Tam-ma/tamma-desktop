# Engineer Flow Catalog — Architecture & Design

**Status:** Draft (aligned with D13 Model Routing, D14 Full-Mode Brain-Driven, and owner tier/triage/review rules)  
**Date:** 2026-12-17  
**Epic:** D15  
**Repos:**
- Brain / Elsa: `Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell`, `Workflows`, `WorkflowSeeder.cs`, `Tamma.Core/Agents`, `Tamma.Core/Documents`)
- Gateway & Lite packs: `Tam-ma/tamma-brain` (`crates/tamma-brain-protocol`, `crates/tamma-brain-core/packs/reference`, `crates/tamma-brain-server`)
- Desktop & Local engine: `Tam-ma/tamma-desktop` (`crates/tamma-brain-client`, `crates/tamma-providers`, `crates/tamma-workflows`, `crates/tamma-decide`, `crates/tammad`, `apps/desktop`)

**Companion docs:** [Product Spec](../spec/FLOW-CATALOG.md) · [Epic D15 Plan](../stories/epic-D15/README.md) · [Full Mode Architecture](FULL-MODE-BRAIN-DRIVEN.md) · [Model Routing Architecture](MODEL-ROUTING.md)

---

## 1. System Topology & Purpose-Based Tier Nesting

Tamma runs engineering flows across three strictly nested tiers (**Local < Lite < Full**):

```mermaid
flowchart LR
    CAT["Contract Catalog (flow-catalog.v1.json)<br/>119 Jobs · Tier Map · 12 Roles · Skills · End/Event Vocab"]

    subgraph Local["Local Tier (16 flows · 8 roles)"]
        LCAT["tamma-workflows catalog<br/>(adl.* offline definitions)"]
    end

    subgraph Lite["Lite Tier (39 flows · 9 roles)"]
        LPACK["tamma-brain-core reference pack<br/>(pack-1.2.0.json static JSON)"]
    end

    subgraph Full["Full Tier (119 flows · 12 roles)"]
        ELSA["Elsa Brain Cell + SaaS Cell<br/>(WorkflowSeeder → Postgres → Studio-editable)"]
        ROUTER["BrainCellWorkflowRouter (D14-2)<br/>+ Jev Flow Choice (never Model)"]
    end

    subgraph Runtime["Desktop Runtime & Model Routing (D13 + D14)"]
        EXEC["DaemonExecutor<br/>(Facts, Computed Proofs, Safety Invariants)"]
        MR["D13 ModelRoutingConfig<br/>(Role's Own Model Order, Tier-Filtered Settings)"]
    end

    CAT -. "contract tests: Local < Lite < Full<br/>purpose map + roles × tier" .-> Local
    CAT -.-> Lite
    CAT -.-> Full
    Local --> EXEC
    Lite --> EXEC
    Full --> EXEC
    ROUTER --> ELSA
    EXEC --> MR
```

### Core Architectural Invariants

1. **Purpose nesting (`Local < Lite < Full`), not ID/step cloning:** Each of the 16 Local jobs maps in `flow-catalog.v1.json` to a Lite counterpart (39 total) and a Full counterpart (119 total). Counterparts may have different IDs (`adl.triage` → `lite-triage` → `desktop-triage`) and progressively deeper stages, roles, and checks.
2. **Zero hardcoded Full-mode flow control in Desktop (D14 Rule 1):** In Full mode, Desktop never chooses steps, retries, gates, or completion verdicts; it executes typed `StepDirective` calls, enforces local safety invariants (sandbox confinement, pin integrity, secret-push block), and reports closed facts + computed proofs.
3. **Zero source code on the wire:** Every new flow's receipt structs carry only closed enums, booleans, counts, numeric metrics, or SHA-256 digests—never source code, paths, diffs, or secrets.
4. **Flow choice vs. model choice (Owner Rule 3):** Jev and the orchestrator pick the **flow** (and flow fork), never the **model**. Every AI turn resolves its model strictly through the step's canonical `role` in D13 `ModelRoutingConfig`.

---

## 2. How Flows Are Defined in Brain (Elsa, Editable in Studio)

All **119 Full-tier flows** live in `Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer`) and follow one definition & registration pipeline:

### 2.1 Studio-Editable Definitions via `WorkflowSeeder`

`WorkflowSeeder.cs` already seeds every workflow into Elsa's persistent `IWorkflowDefinitionStore` (Postgres) with `IsReadonly = false` and `MaterializerName = "Json"`:

- **First boot:** Seeds definition as `version = 1` (published + latest), tagging `Tamma:SeedHash`.
- **Unchanged restart:** Hash matches → no-op.
- **Studio edit:** When an operator edits a flow in Elsa Studio (reordering stages, adjusting review panels, changing retry caps or gates), the stored `StringData` hash diverges from `Tamma:SeedHash`; future restarts preserve the Studio version untouched unless `ELSA_SEED_FORCE=true`.
- **Code update (no Studio edit):** Publishes `v+1` while keeping prior versions in Postgres so in-flight runs finish on their pinned version.

### 2.2 Desktop Cell Bridge & SaaS Sharing

To eliminate the current gap where ~30+ SaaS flows are unreachable from Desktop:

| Mechanism | How it works |
|---|---|
| **Policy + Flowchart split** | Every Desktop-runnable flow uses Elsa's `BookmarkSuspend` (`WaitForDesktopStepActivity` + `WaitForHumanResponseActivity`) backed by a pure, testable `*Policy` state machine (same pattern as `DesktopWorkWorkflow`, `DesktopCodingPolicy`, `DesktopDebugPolicy`), so steps execute locally on the user's machine with zero source code leaving the device. |
| **Document-lifecycle flows** | Design, architecture, review, test-plan, postmortem, Scrum, and PM flows bind onto `DocumentLifecycleWorkflow` (`produce → validate → review → revise → accept`), parameterized by `(role, skill, documentType)`. In the Desktop cell, producer and reviewer turns dispatch as local `ProviderTurn` directives; in SaaS, they dispatch via `llm-call`. |
| **Registry (no hardcoded allowlist)** | Replace the 7-entry static `RootWorkflows` dictionary (`BrainCellBridgeService.cs:130-139`) with a declarative `BrainCellFlowRegistry` generated/validated against `flow-catalog.v1.json`. Each entry declares `job_id`, `definition_id`, `pool` (`Desktop`, `Saas`, or `Both`), `request_on_device` (answer privacy), `allowed_triggers`, and `schedulable`. |
| **Pool isolation kept** | SaaS-only org/fleet flows (e.g., `preview-env`, `host-maintenance`, `oncall-setup`, `release-train`) stay gated to `CellPool.Saas` (or dispatch via Brain Gateway to the tenant's SaaS cell while still narrated in Desktop chat). |

---

## 3. Shared Building Blocks

Every new flow reuses four shared layers built in Wave 1 before area flows land.

### 3.1 Contract Catalog & Unified Stage / End / Event Vocabulary

Resolves `COMPLETENESS.md` gaps (A1–A11, C1–C12) with one checked-in, versioned schema file **`schemas/flow-catalog.v1.json`** mirrored across all three repos:

| Contract area | Unified rule | Fixes |
|---|---|---|
| **Job & tier map** | Each job declares `job_id`, `area`, `local_id?`, `lite_id?`, `full_id`, `added_in_tier`, `roles_by_tier`, and `stages`. | Enforces `Local < Lite < Full` and tiered Settings roles. |
| **Explicit flow variants** | Fast path (`brief`) and full path are explicit named variants/branches in the catalog—never silent runtime rewrites. | `COMPLETENESS.md` A1, A2, A3, A4. |
| **Terminal end states** | Fixed end-state vocabulary: `completed`, `failed`, `cancelled`, `halted`. Every event type carries `terminal` (`true` or `false`). `paused` (awaiting human or escalation) is non-terminal. | `COMPLETENESS.md` A7, C1–C3, **D-8**. |
| **Attempt generation & reopen** | At most **one** terminal event per `(run_id, generation)`. Resuming a finished run emits an explicit `RUN.REOPENED` event starting `generation + 1`. | `COMPLETENESS.md` C1, C10. |
| **Consistent IDs & codes** | `definitionId` (flow) vs. `runId` (instance) always separate; `turnId` single name; `status` = run state, `outcome` = step result; `reasonCode` from closed enum + optional free-text `detail`; `STAGE.STARTED.role` required on every stage. | `COMPLETENESS.md` B2, C4–C12. |
| **Version bump** | Any breaking catalog or event-payload change bumps `schema_version` / `catalog_version`, signaling orchestrator training-data refresh. | `COMPLETENESS.md` C12. |

### 3.2 Unified `escalation` Backbone

Replaces today's 13 one-way `*.ESCALATED` events and dangling `needs-human` / `tamma-error` labels with one closed lifecycle:

```mermaid
stateDiagram-v2
    [*] --> Opened : escalation.raise / *.ESCALATED / needs-human
    Opened --> Reminded : WaitReminders backoff
    Reminded --> TierRaised : SLA missed (L1 → L2 → L3 / on-call)
    TierRaised --> Reminded : next tier SLA
    Opened --> Resolved : human / target resolves
    Reminded --> Resolved : human / target resolves
    TierRaised --> Resolved : human / target resolves
    Resolved --> [*] : clear needs-human · record actor & duration · resume or close source
```

- **Record fields:** `escalation_id`, `source_run_id`, `source_stage_id`, `reason_code`, `tier` (`L1_senior | L2_approver | L3_oncall | L4_vendor | user`), `target`, `sla_ms`, `handoff_digest` (cause, tried steps, options).
- **Events:** `ESCALATION.OPENED` → `ESCALATION.REMINDED` / `ESCALATION.TIER_RAISED` → `ESCALATION.RESOLVED` (`resolved_by`, `resolution`, `duration_ms`).
- **Source cleanup:** Resolving automatically removes `tamma:needs-human` (if owned by Tamma) and either resumes or cleanly closes the source run.

### 3.3 Computed Proof of Done (Never Just the Model's Word)

Every flow declares a **Proof Spec** computed by Desktop (`DaemonExecutor`) or the runner/CI—never trusted from LLM prose:

| Proof kind | Computed by Tamma / tool | Wire receipt field (no code/paths) | Flows using it |
|---|---|---|---|
| **Test counts & red-test hash** | Test runner parser + SHA-256 of red test files (`devruns/trusted.rs`) | `test_counts { passed, failed, skipped }`, `red_hash_match` | `coding`, `debug`, `refactor`, `test-authoring` |
| **Coverage (line, branch, diff)** | Local/CI parser (`lcov`, `cobertura`, `llvm-cov`, `c8`, `coverlet`, `go -cover`) | `coverage { line_pct, branch_pct, diff_pct, threshold_met }` | `coding`, `test-authoring`, `coverage-audit`, `coverage-policy`, `ci-health` |
| **Mutation score** | Seeded-mutant runner (`exact_proof` generalized + Stryker / `cargo-mutants` / PIT / `mutmut`) | `mutation { killed, survived, score_pct }` | `test-authoring`, `coverage-audit` |
| **Benchmark / perf delta** | N-run harness computing mean, stdev, p50/p95/p99 before vs. after | `perf_delta { metric, before, after, stdev, beyond_noise }` | `perf-investigation`, `load-test`, `perf-regression-gate`, `ci-maintenance`, `db-profile` |
| **Flake / stress stability** | N-run loop with varied order/seed/parallelism or race detector (`-race`, TSan) | `stability { runs, failures_before, failures_after, race_clean }` | `flake-hunt`, `concurrency`, `regression-management` |
| **DB count & RTO proof** | Dry-run vs. commit `rowsAffected` equality; restore timer + integrity counts | `db_proof { dry_run_rows, applied_rows, backup_age_h, rto_s }` | `db`, `restore-drill`, `db-health` |
| **Infra / security / diagram proof** | Tool exit codes: empty IaC plan, CVE count delta, DNS/TLS/cert probe, Mermaid render check | `tool_proof { check_kind, passed, before_count?, after_count? }` | `hosting`, `iac-drift`, `iac-state`, `container-image`, `security-scan`, `cert-watch`, `dns-change`, `diagram-update` |

### 3.4 Narration, Stop, Intervene, Insist-Never-Force & Interruption Follow-Up

All 119 flows inherit [Full Mode Architecture §4](FULL-MODE-BRAIN-DRIVEN.md#4-narration-stop-intervene-insist-never-force-and-interruption-events) automatically:
- Every `StepDirective` carries `narration: NarrationCue` rendered via `ORC.MESSAGE.APPENDED`.
- `Stop` cancels local execution + `POST /v1/workflows/cancel` + writes `FLOW.INTERRUPTION.RECORDED`.
- `Intervene` routes to `POST /v1/workflows/intervene` (`Steer | SkipStep | Replan | SwitchFlow`).
- Important steps use Brain-driven `InsistenceContext` (explain risk, insist, never force).
- Interrupted or skipped flows/steps never auto-resume; the orchestrator follows up later asking *continue* or *leave it*.

---

## 4. Roles, Skills Attachment, and Executed-Role Reporting

### 4.1 Wire `Role` Enum & Tier-Filtered Settings (Zero Grouping)

Expand `Role` uniformly across all 3 repos from 6 roles to the **12 canonical roles**:

```rust
// crates/tamma-brain-protocol/src/v1.rs & crates/tamma-brain-client/src/protocol.rs
// Mirrored in Tamma.ElsaServer/BrainCell/BrainCellDtos.cs (BrainRole)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Orchestrator,
    ProductOwner,
    Developer,
    Devops,
    Sre,
    Tester,
    Architect,
    Reviewer,
    Pentester,
    TechWriter,
    UxDesigner,
    Researcher,
}
```

- **Desktop Settings (`crates/tamma-providers/src/roles.rs` + `apps/desktop/src/lib/settings/roles.ts`):**
  - Replace the 8 grouped `WORK_ROLES` buckets with 12 standalone role entries (1 role = 1 `ProviderChain` / D13 `RoleModelOrder`, zero grouping).
  - Filter visible Settings roles by active tier (`Engine::Local` → 8 roles; `Engine::Lite` → 9 roles; `Engine::Full` → 12 roles), driven directly from `flow-catalog.v1.json`'s `roles_by_tier`.
  - When upgrading tiers (Local → Lite → Full), newly revealed roles pre-fill automatically from verified account catalogs via D13's pre-fill engine (never silently leaving a role blank).

### 4.2 Legacy Role Mapping (Backward Compatibility)

`canonical_role()` in `tamma-providers/src/roles.rs`, `RolePhaseMap.NormalizeRole()` in `Tamma.Core`, and gateway v1/v2 deserializers accept legacy names without breaking saved configs or older clients:

| Legacy wire / stored key | Normalized canonical role | Migration behavior on Settings load |
|---|---|---|
| `orc`, `chat` | `orchestrator` | Rename chain key once |
| `implementer`, `debugger`, `repairer`, `coder` | `developer` | Merge/migrate into `developer` |
| `senior_developer` | `developer` (review turns use `reviewer`) | Stored chain migrates to `developer` |
| `planner` | `architect` | Rename chain key once |
| `analyst` | `product_owner` | Rename chain key once |
| `triager` | *(removed)* → `product_owner` | Migrate stored order if `product_owner` empty, then drop `triager` |
| `security` | `pentester` | Migrate stored order to `pentester` |
| `writer`, `tech-writer` | `tech_writer` | Rename chain key once |
| `ux-designer` | `ux_designer` | Rename chain key once |
| `lead` (old Settings group) | `product_owner` + `researcher` | Copy saved order to both on first upgrade |

### 4.3 Skills Attachment on Steps

Instead of multiplying Settings roles for every specialty (network, cloud, TOGAF, DBA, Scrum, PM, support), steps attach an optional **`skill`** slug alongside **`role`**:

```rust
// Added to ExactCall::ProviderTurn (v3) and Local StageDef
pub struct ProviderTurn {
    pub role: Role,                              // picks the model list in Settings
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,                   // e.g. "network-architecture", "design-principles", "database", "scrum"
    pub allowed_tools: Vec<String>,
    pub max_turns: u16,
    pub timeout_ms: Option<u64>,
}
```

- **`role`** determines **which Settings model list** runs the turn (and reviewer independence checks).
- **`skill`** determines **which prompt template, checklist, and output validator** Desktop/Elsa loads for that turn (e.g., `role: architect, skill: "cloud-architecture"` loads `prompts/skills/cloud-architecture.md` + `CloudDesign` schema; `role: developer, skill: "database"` loads DB safety rules; `role: architect, skill: "design-principles"` loads the SOLID/KISS/YAGNI/DRY rubric).
- Note: `tier: ModelTier` is **deprecated/ignored for model selection** in v3 (kept optional for v1/v2 wire compat only) so Brain never overrides the role's Settings model order (Owner Rule 3).

### 4.4 Executed-Role Reporting Contract

To guarantee every step truly runs on its assigned role's model list (and to catch regressions like `Reviewer` ×4 in triage):
- Every `StepReceipt` adds `executed_role: Option<Role>` (required on v3 `ProviderTurn` receipts).
- Every local `STAGE.STARTED` / `STAGE.COMPLETED` DCB event populates `role` (canonical wire ID) and optional `skill`.
- `DaemonExecutor` populates `executed_role` from the **actual** role key passed into `ProviderHub::select`, never blindly echoing `directive.role`.
- Contract tests assert `receipt.executed_role == expected_step_role` for every step of every flow.

---

## 5. Orchestrator & Jev Flow Choice (Feeding D14-2)

```mermaid
flowchart TD
    REQ["User message / Issue / Trigger"] --> FACTS["Desktop gathers closed ClientStartFacts<br/>(trigger, closed labels, repo size, language, project type, risk class)"]
    FACTS --> ROUTE{"BrainCellWorkflowRouter (Full)<br/>or Local/Lite Router"}
    ROUTE --> JEV["Optional Jev Flow Fork<br/>(picks FLOW / variant only, never MODEL)"]
    JEV --> FLOW["Resolved Flow ID<br/>(e.g. work-fast vs work vs debug vs solution-design)"]
    FLOW --> STEP["StepDirective { role, skill, exact_call }"]
    STEP --> D13["D13 ModelRoutingConfig<br/>(Role's Own Model Order → Native then 3rd-Party Accounts)"]
```

- **Feeding D14-2 (`BrainCellWorkflowRouter`):**
  - Desktop sends `workflow_id: "auto"` + `ClientStartFacts` + closed `TaskSignals` (`intent_class`, `issue_kind`, `cause_unknown`, `repo_size_bucket`, `touches_ui`, `touches_infra`, `touches_auth_or_data`, `cross_service`).
  - Brain resolves `"auto"` to one concrete registered flow ID (e.g., `desktop-work`, `desktop-debug`, `solution-design`, `test-authoring`, `perf-investigation`, `pr-review`, `desktop-triage`, `new-project`) and seals it into v5 `RunClaims`.
- **Retiring Jev `P3` model sizing (**D-7**):**
  - Delete model-pair selection from `crates/tamma-providers/src/hub/model_size.rs`.
  - Keep Jev (`tamma-decide/src/decision/forks.rs`) strictly for **flow and fork choices**: `FlowSelection` (simple vs. deep flow), `TriageSize` (`small | medium | large | split`), `FailureRecovery` (`retry | repair | replan | ask_person`), `ReviewResult`, `VerifyRepair`, and `Notification`.
  - All Jev inputs remain strictly abstract (`AbstractContext`); tighten-only safety rules still apply (a human gate can never be weakened to auto).

---

## 6. Local Catalog, Lite Pack, Wave 0 Triage, and Wave 7 Lawh Review

### 6.1 Matching Local Catalog & Lite Reference Pack

| Tier | Where definitions live | How they stay in sync |
|---|---|---|
| **Local (16 flows)** | `crates/tamma-workflows/src/catalog/` (split cleanly from `engine.rs`) | Each flow declares `job_id`, `local_id`, `stages` (with canonical `role` + optional `skill`), computed `proof`, and terminal end states. Uses only the 8 Local roles. |
| **Lite (39 flows)** | `tamma-brain-core/packs/reference/pack-1.2.0.json` (plus schema in `tamma-brain-protocol`) | Static JSON pack containing all 16 Local counterparts + 23 Lite-added flows. Uses only the 9 Lite roles. Stateless step machine served by `tamma-brain-lite` without Elsa. |
| **Full (119 flows)** | `Tamma.ElsaServer/Workflows/` + `BrainCell/` seeded via `WorkflowSeeder` | Full Elsa workflows editable in Studio; covers all 39 Lite counterparts + 80 Full-only flows. Uses all 12 roles. |

### 6.2 Wave 0 Triage Architecture (Exact Delta Across All 3 Repos)

1. **`Tam-ma/tamma-brain`:**
   - Expand `v1.rs::Role` to all 12 canonical roles (keep v1/v2 alias deserialization for `planner`, `implementer`, `repairer`).
   - Add `executed_role: Option<Role>` to `StepReceipt`.
   - Update `triage.rs` stage list (`decision.review.pentester` alongside legacy `decision.review.security` alias; team split stages per **D-1**).
   - Add `lite-triage` playbook to `pack-1.2.0.json` (`mark` [`orchestrator`] → `ambiguity.score/ask/fold` [`product_owner`] → `decision.ac` [`product_owner`] → `decision.draft` [`product_owner`] → `labels.write`/`unmark` [`orchestrator`]).
2. **`Tam-ma/tamma` (`apps/tamma-elsa`):**
   - Expand `BrainCellDtos.cs::BrainRole` to all 12 canonical roles.
   - Fix `DesktopTriagePolicy.cs` to match `TriageItemCycleWorkflow.cs` + `RolePhaseMap.cs`:
     - `triage.mark`, `split.create`, `labels.write`, `triage.unmark` → `BrainRole.Orchestrator`
     - `triage.context` → `BrainRole.Developer` (`triage-context-scan`)
     - `ambiguity.score`, `ambiguity.ask`, `ambiguity.fold`, `decision.ac`, `decision.draft` → `BrainRole.ProductOwner`
     - `decision.review.developer` → `BrainRole.Developer` (`triage-defect`)
     - `decision.review.tester` → `BrainRole.Tester` (`triage-defect`)
     - `decision.review.pentester` → `BrainRole.Pentester` (`assess-vulnerability`)
     - `decision.review.devops` → `BrainRole.Devops` (`diagnose-incident`)
     - `split.decompose` → team split workflow/stages per **D-1** (replacing `BrainRole.Planner` and SaaS `senior_developer`).
3. **`Tam-ma/tamma-desktop`:**
   - Expand `tamma-brain-client::protocol::Role` to all 12 roles + `StepReceipt.executed_role`.
   - Replace grouped `WORK_ROLES` in `tamma-providers/src/roles.rs` and `apps/desktop/src/lib/settings/roles.ts` with 12 individual roles filtered by active tier (`Local 8 / Lite 9 / Full 12`), migrating legacy stored chains (`triager → product_owner`, `planner → architect`, `security → pentester`, `implementer/debugger/repairer → developer`, `analyst → product_owner`).
   - Fix Local `adl.triage` (`crates/tamma-workflows/src/engine.rs:679-684`): run as `"orchestrator"`, remove `"triager"` completely from code and UI.

### 6.3 Wave 7 Owner Review Harness (Lawh Sign-Off)

To enforce Owner Rule 8 ("a flow counts as done only when the owner approves it in Lawh"):

- A deterministic generator (`scripts/flow-review-publish`) reads `flow-catalog.v1.json` + captured real run artifacts (`.json` event traces from real Local, Lite, and Full runs) and publishes **one Lawh page section per job** (119 items total).
- Each section renders:
  1. **Side-by-side tier comparison table** (Local · Lite · Full columns): steps, role per step, triggers, gates, ending outcomes, and "what this tier adds".
  2. **Real run evidence block per tier version:** run ID, commit/environment, executed step table with reported `executed_role`, triggered gates, final outcome, and computed proof metrics.
  3. **Lawh decision control:** `Approve (all tier versions)` / `Request changes` with feedback notes.
- Approval state is stored in `docs/stories/epic-D15/review-status.yaml` synced from Lawh decisions. A job's story is marked `approved` only after Lawh records `Approve`.

---

## 7. Cross-Repo Contract Tests (CI Gate)

Every wave adds automated contract tests that fail CI on drift:

| Contract test | Repos | What it asserts |
|---|---|---|
| **CT-1 · Tier Nesting & Counts** | All 3 | (a) Every Local job in `flow-catalog.v1.json` has a real Lite counterpart in `tamma-brain-core` and a real Full counterpart in `Tamma.ElsaServer` (purpose mapping—IDs and steps may differ). (b) Every Lite job has a real Full counterpart. (c) Strict count check: `local_count < lite_count < full_count`. |
| **CT-2 · Roles × Tier Completeness** | All 3 | Every `role` referenced by any step in a tier's flows exists in that tier's Settings role list (`Local ⊆ Lite ⊆ Full`), and zero legacy/removed roles (`triager`, `planner`, `implementer`, `repairer`, `senior_developer`) appear in new definitions. |
| **CT-3 · Executed-Role Integrity (Wave 0+)** | All 3 | Running a flow (starting with `triage` on Local, Lite, and Full) verifies every step's `StepReceipt.executed_role` and `STAGE.STARTED.role` matches the exact role that executed the turn in `ProviderHub`, and each triage review lens selects from its own role's model list. |
| **CT-4 · Zero-Code Privacy & Vocabulary** | `tamma-brain`, `tamma-desktop`, `tamma` | Every new receipt struct has `deny_unknown_fields`, rejects paths/secrets/free-text, uses closed end/reason/outcome codes, and emits at most one terminal event per `(run_id, generation)`. |
| **CT-5 · Flow Choice Never Picks Model** | `tamma-desktop` | Asserts `hub/model_size.rs` no longer overrides role model order and every provider turn selects strictly from its canonical role's D13 `ModelRoutingConfig`. |
| **CT-6 · Studio Seed Round-Trip** | `tamma` | Every Full flow seeds via `WorkflowSeeder` with `IsReadonly = false`, preserves simulated Studio edits across restarts, and bumps version on clean code changes. |
