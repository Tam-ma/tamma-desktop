# Engineer Flow Catalog — Architecture & Design

**Status:** Confirmed (aligned with D13 Model Routing, D14 Full-Mode Brain-Driven, confirmed owner Lawh decisions, and `status-answer` + right-pane Overview)  
**Date:** 2026-12-17  
**Epic:** D15  
**Repos:**
- Brain / Elsa: `Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell`, `Workflows`, `WorkflowSeeder.cs`, `Program.cs`, `Tamma.Core/Agents`, `Tamma.Core/Documents`)
- Gateway & Lite packs: `Tam-ma/tamma-brain` (`crates/tamma-brain-protocol`, `crates/tamma-brain-core/packs/reference`, `crates/tamma-brain-server`)
- Desktop & Local engine: `Tam-ma/tamma-desktop` (`crates/tamma-brain-client`, `crates/tamma-providers`, `crates/tamma-workflows`, `crates/tamma-decide`, `crates/tammad`, `apps/desktop`)

**Companion docs:** [Product Spec](../spec/FLOW-CATALOG.md) · [Epic D15 Plan](../stories/epic-D15/README.md) · [Full Mode Architecture (PR #856)](https://github.com/Tam-ma/tamma-desktop/pull/856) · [Model Routing Architecture (PR #855)](https://github.com/Tam-ma/tamma-desktop/pull/855)

---

## 1. System Topology & Purpose-Based Tier Nesting

Tamma runs engineering flows across three strictly nested tiers (initial baseline **Local 17 < Lite 40 < Full 120**, including `status-answer`; per Lawh `tier-split`, the owner decides per flow and roles follow dynamically):

```mermaid
flowchart LR
    CAT["Contract Catalog (flow-catalog.v1.json)<br/>120 Jobs · Purpose Map · 15 Roles · Skills · End/Event Vocab"]

    subgraph Local["Local Tier (baseline 17 jobs · derived roles)"]
        LCAT["tamma-workflows catalog<br/>(adl.* offline definitions)"]
    end

    subgraph Lite["Lite Tier (baseline 40 jobs · derived roles)"]
        LPACK["tamma-brain-core reference pack<br/>(pack-1.2.0.json static JSON)"]
    end

    subgraph Full["Full Tier (baseline 120 jobs · 15 roles)"]
        ELSA["Elsa Brain Cell + SaaS Cell<br/>(WorkflowSeeder → Postgres → Studio-editable)"]
        ROUTER["BrainCellWorkflowRouter (D14-2)<br/>Brain-only Flow, Fork, Gate & Verdict Control"]
    end

    subgraph Runtime["Desktop Runtime & Model Routing (D13 + D14)"]
        EXEC["DaemonExecutor<br/>(Facts, Computed Proofs, Safety Invariants, Zero Overrides)"]
        MR["D13 ModelRoutingConfig<br/>(Role's Own Model Order, Exact Tier Settings)"]
    end

    CAT -. "CT-1a/1b (Local < Lite < Full)<br/>CT-2 (Settings == AI roles)" .-> Local
    CAT -.-> Lite
    CAT -.-> Full
    Local --> EXEC
    Lite --> EXEC
    Full --> EXEC
    ROUTER --> ELSA
    EXEC --> MR
```

### Core Architectural Invariants

1. **Purpose nesting (`Local < Lite < Full`), not ID/step cloning:** Per Lawh `tier-split` (D-8), the owner decides each job's tier placement, with the initial baseline of 17 Local → 40 Lite → 120 Full jobs (including `status-answer`) mapped in `flow-catalog.v1.json`. Counterparts may have different IDs (`adl.triage` → `lite-triage` → `desktop-triage`) and progressively deeper stages, roles, and checks.
2. **Full mode: Brain alone owns flow, forks, retries, gates, and verdicts:** Desktop never overrides Brain's decisions (removes local Desktop Jev forks, `brain_exec/triage.rs:524-527` rewriting `draft.split`, and `triage.rs:380-385` dropping the local draft on any single negative review vote). Brain supplies final labels on `labels.write`; Desktop executes directives, enforces local safety invariants (sandbox confinement, pin integrity, secret-push block), and reports facts + computed proofs.
3. **Zero source code on the wire:** Every receipt struct uses `deny_unknown_fields` and carries only closed enums, booleans, counts, numeric metrics, or SHA-256 digests—never source code, paths, diffs, or secrets.
4. **Flow choice never picks a model (Owner Rule 3):** Jev `P3` model sizing (`hub/model_size.rs`) is removed unconditionally. Every AI turn resolves its model strictly through its canonical `role` in D13 `ModelRoutingConfig`.
5. **Orchestrator role (Owner Rule 10, verbatim):** *"to understand the orch role, its to stand in for the user, so its not to do the agents work"*.
6. **Concurrent orchestrator flows via sub-threads (Owner Rule 11, verbatim):** *"now one thing, the orch should be able to handle multiple flows at the same time, so each flow triggered by orch is a sub thread, now this is not for nested flows"*.

---

## 2. How Flows Are Defined in Brain (Elsa, Editable in Studio)

### 2.1 Closing the Studio Seeding Gap (`WorkflowSeeder.cs:81-110,181-185` vs. `Program.cs:195-211`)

Today on `main`, `WorkflowSeeder` seeds definitions in three distinct groups:
1. **4 shared code-seeded workflows (`CodeSeededWorkflows()`, `WorkflowSeeder.cs:81-88`):** `DesktopIssueCycleWorkflow`, `DesktopSubtaskWorkflow`, `DesktopTriageWorkflow`, and `DesktopCodingWorkflow` (seeded on both Desktop and SaaS/standalone hosts).
2. **2 Desktop-only code-seeded workflows (`DesktopOnlySeededWorkflows()`, `WorkflowSeeder.cs:91-95`):** `DesktopRequirementsWorkflow` and `DesktopDebugWorkflow` (seeded only when `Pool == CellPool.Desktop`).
3. **Separate non-Desktop disk JSON importer (`SeedJsonDirectoryAsync`, `WorkflowSeeder.cs:181-185`):** runs only when `!isDesktopCell` to import static `.json` workflow files from disk on SaaS/standalone hosts.

Every other code-first `WorkflowBase` subclass—including `GitCommitPushWorkflow`, `RepoHygieneWorkflow`, and all other SaaS workflows—registers via read-only CLR `AddWorkflow<T>()` in `Program.cs:195-211` and **cannot be edited in Elsa Studio**.

**Migration design (Wave 1, `D15-4`):**
- Replace the hardcoded 6-type list in `WorkflowSeeder.cs:81-110` with a pool-aware registry driven by `flow-catalog.v1.json`:
  - `Pool = Desktop`: seeded only on Desktop cells (`DesktopRequirementsWorkflow`, `DesktopDebugWorkflow`, etc.).
  - `Pool = Saas`: seeded only on SaaS cells (`PreviewEnvWorkflow`, `HostMaintenanceWorkflow`, `ReleaseTrainWorkflow`, etc.).
  - `Pool = Both`: seeded on both pools.
- Keep `Program.cs:195-211` CLR registration **only** for internal runtime helpers/non-catalog plumbing (e.g., `LlmCallWorkflow`, `CreateTenantWorkflow`), excluding every catalog workflow once migrated to DB-seeded JSON.
- Preserve existing `WorkflowSeeder` invariants: `Tamma:SeedHash` preserves operator Studio edits across restarts; clean code changes publish `v+1` leaving in-flight runs pinned to their prior version.

### 2.2 Desktop Cell Bridge & Release / Rollback Boundaries

- **Dynamic registry:** Replace the 7-entry static `RootWorkflows` dictionary (`BrainCellBridgeService.cs:130-139`) with `BrainCellFlowRegistry` validated against `flow-catalog.v1.json`.
- **Two-phase `release` (`prepare` vs. `publish`):** Split `ReleaseWorkflow.cs:48-50` into `prepare` (blockers → semver → notes/changelog → release PR merged with **auto-deploy suppressed**; zero tags, platform releases, or deploys) and `publish` (gate → tag + platform release → `artifact-publish` → single `deployment-pipeline` → announce). `release-train` runs `release(prepare)` for all repos → **joint human go/no-go gate** → runs `release(publish)` in dependency order **only if approved** (rejection produces zero tags, releases, or deploys; approval runs exactly one deploy per repo). `hotfix` similarly calls `release(prepare)` → gate → `release(publish)` with no duplicate downstream deploy.
- **Env-scoped smoke failure recovery:** In `deployment-pipeline`, smoke failure in a non-prod environment (`dev`, `qa`, `uat`, `staging`) runs an **env-scoped revert** (`deploy.rollback.nonprod` (80), Helm/compose rollback in that env only—never invoking prod `emergency-rollback`). Smoke failure in **prod** opens `emergency-rollback`, which **always** requires mandatory human approval (`deploy.rollback.production` (101), `EmergencyRollbackWorkflow.cs:43-48`).

### 2.3 Concurrent Orchestrator Flows & Sub-Threads (`D15-6b`)

Per Owner Rule 11 (*"now one thing, the orch should be able to handle multiple flows at the same time, so each flow triggered by orch is a sub thread, now this is not for nested flows"*):

- **Top-level flows started by the orchestrator:** Each flow the orchestrator starts gets its **own sub-thread** and can run concurrently beside other active flows in the same project. The main project thread (`orc:<project>`) remains the user's conversation with the orchestrator.
- **Nested flows:** Any flow started **inside** another running flow (e.g., `work` calling `requirements`, `plan`, `coding`, `debug`, `ui-test`; or `release` calling `artifact-publish` and `deployment-pipeline`) runs inside its **parent flow's sub-thread** and does **not** spawn a new sub-thread.
- **Current conflicts on `origin/main` (gaps fixed in Wave 1 `D15-6b`):**
  1. `crates/tamma-workflows/src/orc.rs:2394-2408` refuses a second flow (`WORKFLOW.START.REQUIREMENTS_OPEN`) while the project's requirements run is open; only the person's explicit `new_request` starts separate work.
  2. `crates/tamma-workflows/src/requirements/driver.rs:99-101` (used at `orc.rs:2399`) places the requirements run in the main project thread `orc:<project>` instead of a sub-thread.
  3. `crates/tamma-workflows/src/orc/subthreads.rs:575` caps background side threads (`MAX_LIVE_SIDE_QUESTS`) at **4** per project.
- **Parallel-flow concurrency (Lawh D-9 decided):** No hardcoded cap (`MAX_LIVE_SIDE_QUESTS = 4` removed); hardware capacity or user setting decides how many top-level flow sub-threads run at once.

---

## 3. Shared Building Blocks

### 3.1 Contract Catalog & Unified Stage / End / Event Vocabulary

One checked-in schema file **`schemas/flow-catalog.v1.json`** mirrored across all 3 repos resolves `COMPLETENESS.md` A1–A11 and C1–C12:

| Contract area | Unified rule |
|---|---|
| **Job & tier map** | Declares `job_id`, `area`, `local_id?`, `lite_id?`, `full_id`, `added_in_tier`, `reach` (`O/M/S/D`), `pool` (`Desktop`, `Saas`, or `Both`), `ai_roles_by_tier`, and `stages`. |
| **Explicit variants** | Fast path (`brief`) and `premerge`/`completion` are named catalog stages/variants—no silent runtime rewrites. |
| **Terminal end states** | Fixed vocabulary: `completed`, `failed`, `cancelled`, `halted` (`terminal: true`). `paused` (human wait / escalation) is `terminal: false`. Max **one** terminal event per `(run_id, generation)`; reopening emits `RUN.REOPENED` starting `generation + 1`. |
| **Uniform fields** | Separate `definitionId` vs. `runId`; single `turnId`; `status` (run state) vs. `outcome` (event result); closed `reasonCode`; required `STAGE.STARTED.role`; `schema_version` bumped on shape changes. |

### 3.2 Unified `escalation` Backbone (Never Auto-Resumes Stopped Runs)

Replaces 13 one-way `*.ESCALATED` events and dangling `needs-human` / `tamma-error` labels:

```mermaid
stateDiagram-v2
    [*] --> Opened : escalation.raise / *.ESCALATED / needs-human
    Opened --> Reminded : WaitReminders backoff
    Reminded --> TierRaised : SLA missed (L1 → L2 → L3 / on-call)
    TierRaised --> Reminded : next tier SLA
    Opened --> Resolved : human / target resolves
    Reminded --> Resolved : human / target resolves
    TierRaised --> Resolved : human / target resolves
    Resolved --> [*] : clear needs-human · record actor & duration · check Stop guard
```

- **Hard Stop-guard invariant:** If the user **Stopped** or cancelled the source run before or during an escalation, `ESCALATION.RESOLVED` clears the escalation record and `tamma:needs-human` label, **never auto-resumes** the source run, and leaves the open `FLOW.INTERRUPTION.RECORDED` row intact. The source run may continue **only** after an explicit user **Continue** decision (or be closed via **Leave it**), even across daemon restarts and delayed follow-ups.

### 3.3 Computed Proof of Done (Never Just the Model's Word)

| Proof kind | Computed by Tamma / tool | Wire receipt field (no code/paths) |
|---|---|---|
| **Tests & red lock** | Runner parser + SHA-256 of red test files (`devruns/trusted.rs`) | `test_counts { passed, failed, skipped }`, `red_hash_match` |
| **Coverage** | Parser (`lcov`, `cobertura`, `llvm-cov`, `c8`, `coverlet`, `go -cover`) | `coverage { line_pct, branch_pct, diff_pct, threshold_met }` |
| **Mutation score** | Seeded-mutant runner (generalized `exact_proof` + Stryker / `cargo-mutants` / PIT / `mutmut`) | `mutation { killed, survived, score_pct }` |
| **Perf / CI delta** | N-run mean, stdev, p50/p95/p99 before vs. after | `perf_delta { metric, before, after, stdev, beyond_noise }` |
| **Stability / race** | N-run varied order/seed/parallelism or `-race`/TSan | `stability { runs, failures_before, failures_after, race_clean }` |
| **DB & restore** | Dry-run vs. commit `rowsAffected` equality; restore timer + integrity counts | `db_proof { dry_run_rows, applied_rows, backup_age_h, rto_s }` |
| **Tool / gate proof** | Empty IaC plan, CVE delta, DNS/TLS/cert probe, Mermaid render exit 0, 100% AC trace, `status-answer` claim-to-read-source backing | `tool_proof { check_kind, passed, before_count?, after_count? }` |

### 3.4 Control Plane Parity Across All 3 Tiers (Local, Lite, Full)

Narration, Stop, Intervene, Refusal (Insist-never-force), and Interruption Follow-Up behave consistently on **every tier**, not just Full:

| Capability | Local (offline) | Lite (static pack) | Full (Brain / Elsa — [PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)) |
|---|---|---|---|
| **Narration** | Local engine emits `ORC.MESSAGE.APPENDED` (`projectId`, `author`, `runId`, `stageLabel`) at start and every stage transition. | `RemoteRunDriver` renders pack step narration cue into the same `ORC.MESSAGE.APPENDED` envelope. | Brain sends `NarrationCue` rendered into `ORC.MESSAGE.APPENDED`. |
| **Stop** | Cancels `CancellationToken`, tears down active provider/tool process, records `FLOW.INTERRUPTION.RECORDED`, narrates clean stop. | Same local teardown + `POST /v1/workflows/cancel` + `FLOW.INTERRUPTION.RECORDED`. | Same + Brain cancels Elsa instance & child runs. |
| **Intervene** | Mid-run chat steers current local stage or skips it (`FLOW.INTERRUPTION.RECORDED { scope: "step" }`). | Mid-run chat applies at next step boundary (steer instruction injected into next turn, skip optional step, or stop/switch flow). | `POST /v1/workflows/intervene` (`Steer`, `SkipStep`, `Replan`, `SwitchFlow`). |
| **Refusal / Insist-never-force** | Hard safety invariants (sandbox confinement, broken pin, secret push) refuse unconditionally. Risky user choices explain risk, ask once to confirm skip, then respect choice and record skip event. | Same local safety invariants + pack-declared risk confirmation before recording skip. | Brain-driven `InsistenceContext` + local safety invariants. |
| **Follow-up (never auto-resume)** | Next chat turn or run start queries local SQLite `flow_interruptions` (`status = 'open'`) and asks *Continue* or *Leave it*—never auto-resumes across restarts. | Same local `flow_interruptions` projection; never auto-resumes. | Same + closed `OpenInterruptionRef[]` sent in `ClientStartFacts`. |

---

## 4. Roles, Skills, Review Operation Separation & Role Reporting

### 4.1 Wire `Role` Enum & Exact Tiered Settings (Zero Grouping)

Expand `Role` across `tamma-brain-protocol/src/v1.rs`, `tamma-brain-client/src/protocol.rs`, and `Tamma.ElsaServer/BrainCell/BrainCellDtos.cs` to the **15 canonical roles**:
`orchestrator`, `product_owner`, `developer`, `devops`, `sre`, `tester`, `architect`, `reviewer`, `pentester`, `tech_writer`, `ux_designer`, `researcher`, `dba`, `scrum_master`, `support`.

- **Desktop Settings (`tamma-providers/src/roles.rs`, `apps/desktop/src/lib/settings/roles.ts`):** Replace the 8 grouped `WORK_ROLES` buckets with 15 ungrouped roles. Visible roles for tier `T` are derived strictly and dynamically from `flow-catalog.v1.json`'s implemented flows for tier `T` (`SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))`) — per Lawh `tier-split` (D-8), roles follow from the flows each tier has rather than hardcoded counts.
- **Security role split:** Security & threat-model design runs as `architect` (`skill: "security-design"`); security review, audits, and triage security seat run as `pentester`; security code fixes run as `developer`.
- **Legacy mapping:** `orc`/`chat` → `orchestrator`; `implementer`/`debugger`/`repairer`/`coder`/`senior_developer` → `developer`; `planner` → `architect`; `analyst`/`triager` → `product_owner`; `security` → `pentester`; `writer`/`tech-writer` → `tech_writer`; `ux-designer` → `ux_designer`; `lead` → splits to `product_owner` + `researcher`; `scrum_master` stays canonical `scrum_master`.

### 4.2 Skills Attachment (`skill` on `ProviderTurn` & `StageDef`)

Steps attach an optional `skill: Option<String>` alongside `role`: the 7 `architect` skills (`solution-architecture`, `domain-architecture`, `network-architecture`, `cloud-architecture`, `enterprise-architecture`, `design-principles`, `security-design`, decided D-6) plus `project-management` (pending D-3 PM role clarification before Wave 6). `database`, `scrum`, and `support` are **own canonical roles** (`dba`, `scrum_master`, `support`, decided D-2/D-4/D-5), not skills. `role` selects the Settings model order; `skill` loads `prompts/skills/<skill>.md` and output validators. `ModelTier` is deprecated/ignored for model selection on v3.

### 4.3 Separating Logical Step Owner, Review Operation, and Executed Role

Fixing `brain_exec.rs:613` and `tamma-brain-client/src/triage.rs:34,42`:

1. **Logical step owner (`owner_role`) vs. actual AI execution (`executed_role`):**
   - **Deterministic / bookkeeping steps** (e.g., `triage.mark`, `labels.write`, `triage.unmark`, `split.create`, `git.push`) carry a logical `owner_role: orchestrator` in the catalog, execute **no** `ProviderTurn`, and omit `executed_role` (`None`) on `StepReceipt`—requiring zero provider-selection evidence.
   - **AI turns (`ExactCall::ProviderTurn`)** capture `StepReceipt.executed_role = Some(actual_role)` from the **real turn-dispatch admission path**: `crates/tammad/src/brain_exec.rs:584` `hub.run_turn_streaming(...)` → `crates/tamma-providers/src/hub.rs:8465` `run_turn_inner` admission (including across failover attempts), never blindly echoing `directive.role`, and emit `STAGE.STARTED.role`.
2. **Review operation separated from `Role::Reviewer`:**
   - Today `brain_exec.rs:613` extracts review votes only when `role == Role::Reviewer`, which breaks specialist review seats (`developer`, `tester`, `pentester`, `devops`) on `decision.review.*`.
   - Add an explicit operation flag on `StepDirective` / `ExactCall::ProviderTurn` (`review_vote: bool` or `output_schema: "review_vote" | "review_findings"`). `DaemonExecutor` parses `review_approved` / `ReviewVerdict` whenever the directive declares a review operation—regardless of which role ran the turn.
3. **End-to-end `executed_role` serialization & triage protocol updates (`tamma-brain-client`, `tamma-brain-protocol`, `BrainCellDtos.cs`, `DesktopTriagePolicy.cs:134-151`):**
   - Update `DESKTOP_TRIAGE_STAGES` to include `"decision.review.pentester"` (keeping `"decision.review.security"` as a legacy v1/v2 alias) and 5-role triage-team draft/vote split stages (D-1 decided).
   - Preserve `executed_role` across the **real production serialization path**—not just the test-checked `ALLOWED_RECEIPT_FIELDS` allowlist: wire it through Desktop's receipt builders (`brain_exec.rs` / `brain_exec/triage.rs`), `tamma-brain-client`/`tamma-brain-protocol` typed `StepReceipt`, Brain's typed `StepReceipt` (`BrainCellDtos.cs`), and Elsa's `DesktopTriagePolicy.ReceiptJsonFor` (`DesktopTriagePolicy.cs:134-151`, which today rebuilds a fresh `StepReceipt` and would drop any uncopied field), plus `ALLOWED_RECEIPT_FIELDS` (`&["status", "review_approved", "triage", "executed_role"]`). Verified end-to-end across Desktop → gateway → Brain → `ReceiptJsonFor` on AI turns (and omitted on bookkeeping steps).

---

## 5. Flow Selection & Removal of Desktop Full-Mode Overrides

- **Retire Jev `P3` model sizing unconditionally:** Delete model-pair selection from `crates/tamma-providers/src/hub/model_size.rs`.
- **Full mode — zero Desktop forks or overrides:**
  - Brain's `BrainCellWorkflowRouter` (feeding D14-2) and Elsa policies resolve **100%** of flow selection, forks (`TriageSize`, `FailureRecovery`, `ReviewResult`, `VerifyRepair`, `Notification`), retries, gates, and verdicts from closed `ClientStartFacts` + `TaskSignals`.
  - **Remove all Desktop Jev forks from the Full-mode path**, delete `triage_size_fork` overriding `draft.split` (`crates/tammad/src/brain_exec/triage.rs:524-527`), and delete `triage_state().drop_draft()` wiping the draft on a single negative review vote (`triage.rs:380-385`). Brain supplies the exact final `tamma:` labels on `labels.write`; Desktop only writes them and never recalculates triage verdicts locally.
- **Mandatory `status-answer` flow-selection rule (`D15-26`):** On every tier (Local, Lite, Full, and SaaS WebSocket chat), any status-shaped user question (*"is X done?"*, *"what's waiting on me?"*, *"did we decide Y?"*, *"why did the run stop?"*) routes unconditionally to `status-answer`, never to a direct orchestrator answer. Live sources always win over docs/PR bodies, and a computed done check rejects any state claim lacking a source read in `gather`, looping back to `gather`.
- **Local / Lite mode:** Offline Local (and Lite pack start) may use deterministic rules + optional abstract Jev `FlowSelection` strictly to pick a **flow**, never a model and never in Full mode.

---

## 6. Wave 0 Triage & Wave 7 Lawh Review Harness

### 6.1 Wave 0 Triage Delta Across All 3 Repos

- **Local (`tamma-desktop`):** `adl.triage` runs as `orchestrator` ("Local, triage should be to orch"); remove `"triager"` everywhere; delete `brain_exec/triage.rs:524-527` split override and `triage.rs:380-385` `drop_draft()` override (write Brain's supplied labels verbatim on `labels.write`); separate review vote extraction from `Role::Reviewer`; allow `executed_role` + `decision.review.pentester` in `tamma-brain-client/src/triage.rs`.
- **Lite (`tamma-brain`):** Expand `Role` to 15 roles; allow `executed_role` + `decision.review.pentester` in `tamma-brain-protocol/src/triage.rs`; add `lite-triage` (`product_owner` + `orchestrator` bookkeeping) to `pack-1.2.0.json`; Lite `split-work` uses a **Lite-only team** (`developer`, `product_owner`, `tester` — never `pentester`/`devops`).
- **Full (`tamma`):** Expand `BrainRole` to 15 roles; fix `DesktopTriagePolicy.cs` to match `TriageItemCycleWorkflow.cs` + `RolePhaseMap.cs` (`orchestrator`, `developer`, `product_owner`, 4 specialist seats `developer`/`tester`/`pentester`/`devops` each on its own model list, and 5-role triage-team draft & vote `split.decompose` with `orchestrator` tie-break, D-1 decided).

### 6.2 Wave 7 Lawh Review Harness

`tools/flow_review.py` in the internal `Tam-ma/flows` repo reads `flow-catalog.v1.json` + captured real run traces and publishes **120 Lawh sections** (strictly **one item per job**, showing Local/Lite/Full side by side with steps, roles, triggers, gates, per-flow tier choice, end outcomes, tier additions, and real run evidence per version). `review/status.yaml`, also in `Tam-ma/flows`, tracks each job individually: **each job is done once its own Lawh item is approved** (covering all its tier versions); all 120 approved closes Epic D15. Wave 7 runs once each job has real run evidence; do not block building earlier waves on it.

---

## 7. Cross-Repo Contract Tests (CI Gates)

| Test ID | Active from | What it asserts |
|---|---|---|
| **CT-1a · Planned Tier Nesting** | Wave 1 (`D15-4`) | `flow-catalog.v1.json` maps every Local job to a Lite and Full counterpart, every Lite job to a Full counterpart, and satisfies `local_count < lite_count < full_count` (initial baseline `17 < 40 < 120`, derived dynamically from per-flow tier assignments). |
| **CT-1b · Executable Tier Nesting** | Incremental per wave; full parity at Wave 5–6 | Every flow marked `implemented` in `flow-catalog.v1.json` resolves to an executable Local definition / Lite pack entry / Full Elsa definition; 100% of Local-assigned flows achieve Local→Lite→Full executable parity by Wave 5 (`D15-19`), and 100% of all catalog flows by Wave 6 (`D15-24`). |
| **CT-2 · Exact Roles × Tier Equality** | Incremental from Wave 0 (`D15-1`); full catalog at Wave 6 | At every wave, for every tier `T`, `SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))` (**exact equality** derived dynamically from each tier's implemented flows over the 15 canonical roles, zero legacy names). |
| **CT-3 · Executed-Role & Review-Op Integrity** | Wave 0 (`D15-2`, `D15-2b`, `D15-3`) | Every `ProviderTurn` reports `executed_role == expected_role` from real `brain_exec.rs:584` `run_turn_streaming` → `run_turn_inner` admission (including failover); bookkeeping steps report `executed_role == None`; specialist review turns extract votes regardless of role; Desktop never overrides Brain's `triage.split` or final labels. |
| **CT-4 · Zero-Code Privacy & Terminal Ends** | Wave 1 (`D15-4`, `D15-6`) | `deny_unknown_fields` on all receipt/proof structs; rejects paths/secrets/free text; max 1 terminal event per `(run_id, generation)`. |
| **CT-5 · Flow Choice Never Picks Model** | Wave 1 (`D15-5`) | `hub/model_size.rs` model switching is gone; every AI turn uses the #1 available model in its role's D13 `ModelRoutingConfig`. |
| **CT-6 · Studio Seed Pool Audit** | Incremental from Wave 1 (`D15-4`); all 120 at Wave 6 | Every **implemented** Full catalog workflow is DB-seeded (`IsReadonly = false`) in its intended pool (`Desktop`, `Saas`, or `Both`), absent from wrong pools, and preserves Studio edits across restarts; final gate (`D15-24`) asserts all 120 definitions. |
| **CT-7 · Cross-Tier Control Plane & Stop Guard** | Wave 1 (`D15-6`) | Shared test on **Local, Lite, and Full**: Narration → Stop (including during escalation) → Escalation resolve → Daemon restart → Delayed follow-up (*Continue* or *Leave it*, zero auto-resume) + Refusal insist-never-force. |
