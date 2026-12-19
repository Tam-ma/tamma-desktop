# Story D14-2: Brain Flow Routing & Unified Work Lifecycle

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 1, 2, 3, 4, 18, 20, 48, 49 · **Est. Effort:** 5–8 days

## User Story

As a **Full-mode user starting work from chat or an issue**,  
I want Brain to pick the right registered Elsa workflow, return and seal its resolved workflow ID, and carry the run from requirements through delivery in one continuous run while preserving answer privacy,  
So that Desktop never guesses playbooks by keyword, never references unregistered workflows, and never stitches two separate runs together.

## Scope

### TammaBrain (`Tam-ma/tamma-brain`)
- **`crates/tamma-brain-protocol/src/triage.rs:145-179`:**
  - Add `DESKTOP_WORK_WORKFLOW_ID = "desktop-work"` and `NEW_PROJECT_WORKFLOW_ID = "new-project"`.
  - Update `check_requirements`, `check_debug`, `check_coding`, and `check_receipt_fields` so phase-scoped receipt sub-objects (`requirements`, `debug`, `coding`, `triage`) validate cleanly under resolved `workflow_id == "desktop-work"` when matching the active phase/`StepKind` (rejecting out-of-phase fields fail-closed).
  - Update `answers_stay_local` / `PendingWait` handling so waits inside `desktop-work`'s requirements, debug, and triage phases enforce `answer_stays_local == true` (forwarding only closed choices, never raw answer text).

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Workflow Router (`BrainCellWorkflowRouter` in `BrainCellBridgeService.StartAsync`):**
  - Accept `workflow_id: "auto"` (under v3 + `full_v3`) and resolve strictly to registered Elsa roots (`desktop-work`, `desktop-debug`, `desktop-issue-cycle`, `desktop-triage`, `new-project`). Drop Lite-only playbook IDs (`bugfix-fast`, `parallel-feature`) from Full mode—fast bugfixes route inside `desktop-work` to `desktop-debug` / `desktop-issue-cycle`, and parallel execution uses `DesktopCycleState.FanOutWidth` (`SpawnSubWorkflows`) inside `desktop-issue-cycle`.
  - Return the resolved concrete `WorkflowId` on `InternalCellDirectiveResponse` so Gateway seals it into `RunClaims` and Desktop persists it.
- **Unified Work Workflow (`DesktopWorkWorkflow` / `desktop-work`):**
  - Run requirements assessment/clarification (`DesktopRequirementsPolicy`) as the opening phase (skipping when clear or already settled per `chat_settled_count`).
  - Transition directly into `desktop-issue-cycle`, `desktop-debug`, or `desktop-coding` inside the same root run—no two-run client handoff.
  - Mark requirements/debug/triage waits with `AnswerStaysLocal = true`.
  - Populate `RunSummary.assumed` and `RunSummary.assumption_reason` authoritatively (Row 49).
  - Keep `desktop-requirements` and `desktop-issue-cycle` individually addressable for v2 backward compatibility.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tamma-workflows/src/orc.rs` & `orc/intent.rs` (Rows 1, 2, 3, 48):**
  - Delete `cloud_playbook()` keyword matching in Full mode; send `workflow_id: "auto"` with `ClientStartFacts`.
  - Remove the 3-name `tamma-ai.*` allowlist (`engine.rs:692-703`, `orc.rs:2458-2463`); accept any resolved `workflow_id` Brain returns.
  - Update Full-mode Orchestrator prompt (`orc/intent.rs`) so it never hardcodes `adl.issue-to-pr`.
  - Disable local `requirements.gate_work` holding wrapper for Full-mode runs (Row 3); pass `chat_settled_count`.
- **`crates/tamma-workflows/src/engine.rs` & `crates/tammad/src/brain_exec.rs` (Row 4):**
  - Replace the two-run wrapper (`drive_cloud` starting requirements then `desktop-issue-cycle`) with one direct `RemoteRunDriver` root run storing the resolved `StartRunResponse.workflow_id`.
- **`crates/tamma-workflows/src/intake.rs` (Row 18):**
  - In Full mode, "Work on issue N" starts a Brain run (`origin: Issue`, `workflow_id: "auto"`, closed `tamma:*` labels) instead of local `adl.issue-to-pr`.
- **`crates/tamma-workflows/src/devruns/driver.rs` & `coding.rs` (Row 20):**
  - Remove local label + `cause_unknown` fallback routing in Full mode; report closed labels and `cause_unknown` facts to Brain.
- **`crates/tamma-workflows/src/requirements/driver.rs` (Row 49):**
  - Display Brain's `RunSummary.assumed` and `RunSummary.assumption_reason` instead of computing a local round-cap label.

## Architectural Context

Follow [Architecture §2.2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#22-receipt-validation--answer-privacy-for-unified-desktop-work) and [§3 Group 1](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-1-which-flow-runs--workflow-chaining-rows-1-2-3-4-18-20-48).

## Acceptance Criteria

1. **D14-2.AC1 · Resolved workflow ID end to end (Rows 1, 2, 48).** Sending `workflow_id: "auto"` returns a concrete registered Elsa `workflow_id` (e.g., `"desktop-work"`), sealed into `RunClaims.workflow_id` by Gateway and persisted in Desktop's `BrainStore`—never `"auto"`. Neither `bugfix-fast` nor `parallel-feature` is requested in Full mode.
2. **D14-2.AC2 · Unified receipt validation & answer privacy.** Receipts carrying `requirements`, `debug`, or `coding` sub-objects succeed in their corresponding `desktop-work` phases and are rejected out-of-phase. Raw answers to requirements/debug/triage waits inside `desktop-work` never cross the gateway (`answer_stays_local == true`).
3. **D14-2.AC3 · Single continuous Brain run (Rows 3, 4).** Starting a Full-mode work request creates exactly **one** root Brain run covering requirements through delivery—no Desktop two-run wrapper.
4. **D14-2.AC4 · Issue intake & devrun routing via Brain (Rows 18, 20, 49).** "Work on issue N" starts a Brain run (`origin: issue`); debug vs. coding routing comes solely from Brain; assumption labels come from `RunSummary.assumed` + `assumption_reason`.
5. **D14-2.AC5 · Local & Lite modes unaffected.** Offline/Local mode still runs `adl.issue-to-pr`; `Engine::Lite` still runs its v2 reference pack (`issue-to-pr`, `bugfix-fast`).

## Tests

- **TammaBrain tests (`triage.rs` & `backend.rs`):** Verify `"auto"` resolves and seals `"desktop-work"` in `RunClaims`; verify in-phase `requirements`/`debug`/`coding` receipts pass under `"desktop-work"` and out-of-phase receipts fail; verify `answer_stays_local` strips free-text answers on requirements/debug waits.
- **Elsa tests (`DesktopWorkWorkflowTests`):** Verify `workflow_id: "auto"` routing (chat feature, bug with `cause_unknown: true`, issue intake, parallel fan-out via `FanOutWidth`), single-run requirements → coding/debug transition, and `assumption_reason` propagation.
- **Desktop tests:** `orc.rs` asserting `workflow_id == "auto"` regardless of keywords; `driver.rs` asserting resolved `workflow_id` is persisted; `intake.rs` verifying Full-mode issue start vs. Local mode; `requirements/driver.rs` verifying `RunSummary.assumed` + `assumption_reason`.

## Dependencies

- [D14-1](../story-D14-1/D14-1-protocol-v3-and-gateway-passthrough.md)
