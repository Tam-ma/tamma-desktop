# Story D13-2: Brain Flow Routing & Unified Work Lifecycle

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 1, 2, 3, 4, 18, 20, 48, 49 · **Est. Effort:** 5–8 days

## User Story

As a **Full-mode user starting work from chat or an issue**,  
I want Brain to pick the right workflow and carry it from requirements through delivery in one continuous run,  
So that Desktop never guesses playbooks by keyword, never restricts Brain to three hardcoded names, and never stitches two separate runs together.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Workflow Router (`BrainCellWorkflowRouter` in `BrainCellBridgeService.StartAsync`):**
  - Accept `workflow_id: "auto"` (and any registered root workflow ID).
  - Route based on `RunOrigin` (`Chat`, `Issue`, `Connector`), closed issue labels (`tamma:*`, `bug`), `cause_unknown`, and scrubbed request intent to `desktop-work`, `desktop-debug`, `bugfix-fast`, `parallel-feature`, or `desktop-triage`.
- **Unified Work Workflow (`DesktopWorkWorkflow` / `desktop-work`):**
  - Compose requirements assessment/clarification (reusing `DesktopRequirementsPolicy`) as the opening phase of a single root workflow.
  - Skip clarification automatically when the request is already clear or `chat_settled_count` indicates settled chat Q&As.
  - Transition directly into `desktop-issue-cycle`, `desktop-debug`, or `desktop-coding` (as stages or `SpawnSubWorkflows` children) inside the same root run—eliminating the Desktop two-run wrapper.
  - Populate `RunSummary.assumed` and `RunSummary.assumption_reason` authoritatively when proceeding on stated assumptions (Row 49).
  - Keep `desktop-requirements` and `desktop-issue-cycle` individually addressable for v2 backward compatibility.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tamma-workflows/src/orc.rs` & `orc/intent.rs` (Rows 1, 2, 3, 48):**
  - Remove `cloud_playbook()` keyword matching in Full mode; send `workflow_id: "auto"` (or explicit Brain workflow ID) with `ClientStartFacts`.
  - Remove the 3-name `tamma-ai.*` rejection (`"Select a local workflow definition"`) in `engine.rs:692-703` and `orc.rs:2458-2463`; accept any `workflow_id` Brain names.
  - Update Full-mode Orchestrator system prompt (`orc/intent.rs`) so it does not instruct the model to pass `adl.issue-to-pr`.
  - Disable local `requirements.gate_work` holding wrapper for Full-mode runs (Row 3); pass `chat_settled_count` in `ClientStartFacts`.
- **`crates/tamma-workflows/src/engine.rs` & `crates/tammad/src/brain_exec.rs` (Row 4):**
  - Replace the two-run `tamma-ai.*` wrapper (`drive_cloud` starting run 1 for requirements, waiting, then starting run 2 for `desktop-issue-cycle`) with a single direct `RemoteRunDriver` root run.
- **`crates/tamma-workflows/src/intake.rs` (Row 18):**
  - In Full mode, "Work on issue N" starts a Brain run (`origin: Issue`, `workflow_id: "auto"`, closed `tamma:*` labels) instead of hardcoding local `adl.issue-to-pr`.
- **`crates/tamma-workflows/src/devruns/driver.rs` & `coding.rs` (Row 20):**
  - Remove local label + `cause_unknown` fallback routing in Full mode; report closed labels and `cause_unknown` facts to Brain and run only what Brain dispatches.
- **`crates/tamma-workflows/src/requirements/driver.rs` (Row 49):**
  - Display Brain's `RunSummary.assumed` and `RunSummary.assumption_reason` rather than computing a local round-cap label.

## Architectural Context

Follow [Architecture §3 Group 1](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-1-which-flow-runs--workflow-chaining-rows-1-2-3-4-18-20-48).

## Acceptance Criteria

1. **D13-2.AC1 · Brain selects the flow (Rows 1, 2, 48).** Chat requests containing keywords like `"parallel"` or `"crash"` send `workflow_id: "auto"` to Brain with zero local keyword routing. Brain returning a brand-new workflow ID (e.g., `desktop-refactor-v1`) runs cleanly without Desktop rejecting it.
2. **D13-2.AC2 · Single continuous Brain run (Rows 3, 4).** Starting a Full-mode work request from chat creates exactly **one** root Brain run covering requirements and implementation/delivery—never a local `desktop-requirements` run followed by a Desktop-initiated second `desktop-issue-cycle` run.
3. **D13-2.AC3 · Issue intake uses Brain (Rows 18, 20).** "Work on issue N" in Full mode starts a Brain run with `origin: issue`; debug vs coding routing comes solely from Brain with no local label fallback.
4. **D13-2.AC4 · Authoritative assumption label (Row 49).** Requirements docs display the "on assumptions" badge only when Brain's `RunSummary.assumed == true`, using `RunSummary.assumption_reason`.
5. **D13-2.AC5 · Local & Lite modes unaffected.** Offline/Local mode still runs `adl.issue-to-pr` with local `requirements.gate_work`; `Engine::Lite` still runs its v2 reference pack.

## Tests

- **Elsa unit & workflow tests:** `DesktopWorkWorkflowTests` verifying `workflow_id: "auto"` routing (chat feature, bug with `cause_unknown: true`, issue intake, parallel task), single-run requirements → coding/debug transition without client restart, and `assumption_reason` propagation.
- **Desktop unit & integration tests:**
  - `orc.rs` test asserting `workflow_id == "auto"` is sent regardless of `"bug"`/`"parallel"` keywords in Full mode.
  - `engine.rs` / `brain_exec.rs` test asserting an arbitrary server workflow ID (`"custom-brain-flow"`) executes end-to-end against a mock Brain server in a single `StartRunRequest`.
  - `intake.rs` test verifying Full-mode issue work calls Brain start (`origin: issue`), while Local mode still starts `adl.issue-to-pr`.
  - `requirements/driver.rs` test verifying `RunSummary.assumed` + `assumption_reason` drives the UI/document label.

## Dependencies

- [D13-1](../story-D13-1/D13-1-protocol-v3-and-gateway-passthrough.md)
