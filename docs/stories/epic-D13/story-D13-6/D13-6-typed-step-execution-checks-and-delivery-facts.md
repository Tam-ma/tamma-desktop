# Story D13-6: Typed Step Execution, Fact Receipts & Completion/Delivery Gates

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 10, 11, 12, 13, 14, 32, 33, 34, 35, 36, 39, 42, 44, 46 · **Est. Effort:** 7–10 days

## User Story

As a **Tamma platform engineer**,  
I want Desktop to execute strictly typed directives and report structured local facts while Brain owns verification verdicts, review verdicts, delivery sequencing, completion checks, and child workflow dispatch,  
So that renaming a stage or evolving a Brain workflow never breaks Desktop or gets silently overruled by hidden local rules.

## Scope

> **Owner Decision Dependency (#2, Rows 10–14):** Built to the recommended default—Brain makes the completion, review, verification, and delivery verdicts from Desktop's reported facts (while Desktop retains only the non-negotiable local secret-push refusal from `REPO-HYGIENE-CONTRACT.md`). If the owner chooses to retain a local Desktop safety veto in Lawh, Desktop keeps a clearly documented post-check veto hook instead of removing `completion.rs` / pre-merge overrides.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Typed directives & prompts (`DesktopCyclePolicy.cs`, `DesktopDebugPolicy.cs`, `DesktopCodingPolicy.cs`, `DesktopTriagePolicy.cs`):**
  - Emit `StepDirective.step_kind` on every step so Desktop never branches on `stage_id` strings (Row 36).
  - Include complete structured-output formatting instructions inside reviewer `compiled_brief` + `output_schema: "review_verdict_v1"` (Row 46).
  - Emit `ExactCall::VerifyGate { checks: CheckSpec[] }` specifying required vs optional checks (Rows 14, 32).
  - Emit one atomic `ExactCall::GitAction` per step (`create_worktree` with `base_ref` & `allow_detached`, `sync`, `commit`, `push`, `open_pull_request`, `merge`)—never relying on Desktop to expand `open_pull_request` into multiple effects (Rows 33, 42).
  - Track verification & review validity in Elsa state across repair loops (Row 34).
- **Fact-based gate evaluators (`BrainCellEvaluators.cs`, `DesktopCyclePolicy.cs`, `DesktopFindingRisk.cs`):**
  - **Verification verdict (Row 14):** Evaluate `StepReceipt.check_results` (`CheckResultFact[]`) against `CheckSpec.required`.
  - **Review verdict (Row 13):** Evaluate `StepReceipt.review_issues` + `review_verdict_present` using `DesktopFindingRisk` rather than trusting a Desktop-computed boolean.
  - **Pre-merge & delivery gate (Rows 11, 12):** Evaluate `StepReceipt.premerge_facts` (`checked_tree_matches`, `secret_scan_clean`, `base_current`, `remote_exists`) and emit `AwaitHuman(ActionApproval)` or repair/sync loops directly from Elsa.
  - **Completion gate & issue close (Rows 10, 39):** Before `Decision::Complete`, dispatch `ExactCall::DoneFacts` to collect `DoneCheckFact[]`; decide `Complete` vs repair loop vs `AwaitHuman(not_done)` in Elsa; emit `ExactCall::TrackerAction { action: "close_issue" }` when closing an issue.
  - **Tool capability matching (Row 35):** Intersect step `allowed_tools` with `ClientStartFacts.supported_tools` and handle `StepReceipt.unsupported_tools` cleanly.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tammad/src/brain_exec.rs` & `crates/tamma-workflows/src/engine.rs`:**
  - Dispatch strictly on `StepDirective.step_kind` and `ExactCall` variants; delete `stage_id == "sync" | "clarify"` and `is_desktop_triage_stage` behavioral branches (Row 36).
  - Delete Desktop's fixed check-name → command fallback table (`brain_exec.rs:784`, Row 32); resolve checks from `CheckSpec` + local confirmed/manifest inventory and report per-check `CheckResultFact[]` (Row 14).
  - Execute each `GitAction` as one atomic git operation using `base_ref` and `allow_detached` from Brain (Rows 33, 42); stop clearing/gating on private `delivery.verified` / `delivery.approved` booleans (Rows 12, 34); report `PreMergeFacts` (retaining local hard block on staged secrets per `REPO-HYGIENE-CONTRACT.md`, Row 11).
  - Report parsed `review_issues` + `review_verdict_present` without computing a local approval verdict (Row 13); pass `compiled_brief` verbatim without appending JSON instructions (Row 46).
  - Implement `ExactCall::DoneFacts` (measuring the local `DoneGate` checks and returning `Vec<DoneCheckFact>` without overruling `Decision::Complete` in `ipc/brain.rs:214`, Row 10) and `ExactCall::TrackerAction` (Row 39).
  - Advertise concrete `supported_tools` in `ClientStartFacts` and report `unsupported_tools` if Brain requests an unknown tool, deleting hardcoded role→tool mapping tables (Row 35).
  - Remove the `workflow_id == "desktop-coding"` restriction in `takes_child` / `SpawnSubWorkflows` so `RemoteRunDriver` executes any Brain child workflow generically (Row 44).

## Architectural Context

Follow [Architecture §3 Groups 3 & 4](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-4-step-content--step-ordering-rows-32-33-34-35-36-42-44-46-47-49).

## Acceptance Criteria

1. **D13-6.AC1 · Stage renaming is safe (Row 36).** Renaming every `stage_id` in a mock Brain workflow (e.g., `sync` → `stage_alpha`, `review` → `stage_beta`) changes zero Desktop execution behavior because Desktop dispatches exclusively on `StepKind` and `ExactCall`.
2. **D13-6.AC2 · Fact-based checks, review, pre-merge, and completion (Rows 10–14, 32–34, 39).** Desktop reports `CheckResultFact[]`, `review_issues` + `review_verdict_present`, `PreMergeFacts`, and `DoneCheckFact[]`; Brain decides pass/fail/repair/complete/close-issue. Desktop executes one atomic git action per `GitAction`.
3. **D13-6.AC3 · Verbatim briefs & generic children (Rows 42, 44, 46).** Reviewer `compiled_brief` is sent to the provider byte-for-byte unchanged; `GitAction.base_ref` controls checkout base; `SpawnSubWorkflows` runs an arbitrary child `workflow_id` (e.g., `"desktop-docs-subtask"`) cleanly.
4. **D13-6.AC4 · Tool capability reporting (Row 35).** Desktop advertises `supported_tools` at start and returns `unsupported_tools` fact if asked for an unknown tool, with no hardcoded role→tool table.
5. **D13-6.AC5 · Secret-push invariant intact.** Even when Brain directs `GitAction("push")`, a staged secret in the push range is refused locally with `blocked-secret` receipt fact per `REPO-HYGIENE-CONTRACT.md`.

## Tests

- **Elsa tests:** `BrainCellFactEvaluationTests` covering `CheckResultFact[]` required vs optional pass/fail, `review_issues` blocking vs non-blocking via `DesktopFindingRisk`, `PreMergeFacts` failure → sync/repair loop, `DoneCheckFact[]` failure → repair vs `AwaitHuman(not_done)`, and `TrackerAction("close_issue")` emission.
- **Desktop integration tests:**
  - Renamed-`stage_id` test proving zero string-matching on stage names.
  - Verbatim `compiled_brief` capture test on reviewer turns.
  - Atomic `GitAction` test proving `open_pull_request` does NOT implicitly merge locally.
  - Arbitrary child workflow test (`SpawnSubWorkflows` with `"custom-child-v1"`).
  - `DoneFacts` test verifying `ipc/brain.rs` does not overrule Brain's `Decision::Complete` (or applies veto only if Owner Decision #2 mandates it).
  - Secret-in-push-range negative test confirming `blocked-secret` still halts push.

## Dependencies

- [D13-2](../story-D13-2/D13-2-brain-flow-routing-and-unified-lifecycle.md)
- [D13-4](../story-D13-4/D13-4-test-command-action-levels-and-preflight-gates.md)
- **Owner Decision:** #2 (Rows 10–14 completion & delivery verdicts vs local safety veto).
