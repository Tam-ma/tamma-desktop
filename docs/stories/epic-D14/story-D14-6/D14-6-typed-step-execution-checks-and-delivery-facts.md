# Story D14-6: Typed Step Execution, Fact Receipts & Brain Completion/Delivery Verdicts

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 10, 11, 12, 13, 14, 32, 33, 34, 35, 36, 39, 42, 44, 46 · **Est. Effort:** 7–10 days

## User Story

As a **Tamma platform engineer**,  
I want Desktop to dispatch strictly on typed directives and report structured local facts (including a closed factual `ReviewVerdict`, per-check results, pre-merge facts, and done-gate facts) while Brain owns all verification, review, delivery, completion, and child-workflow verdicts,  
So that renaming a stage or evolving a Brain workflow never breaks Desktop and Desktop never silently overrules Brain's flow decisions.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Typed directives & prompts (`DesktopCyclePolicy.cs`, `DesktopDebugPolicy.cs`, `DesktopCodingPolicy.cs`, `DesktopTriagePolicy.cs`):**
  - Emit `StepDirective.step_kind` on every step so Desktop never branches on `stage_id` strings (Row 36).
  - Include complete structured-output formatting instructions inside reviewer `compiled_brief` + `output_schema: "review_verdict_v1"` (Row 46).
  - Emit `ExactCall::VerifyGate { checks: CheckSpec[] }` specifying required vs. optional checks (Rows 14, 32).
  - Emit one atomic `ExactCall::GitAction` per step (`create_worktree` with `base_ref` & `allow_detached`, `sync`, `commit`, `push`, `open_pull_request`, `merge`)—never relying on Desktop to expand one key into multiple effects (Rows 33, 42).
  - Track verification & review validity across repair loops in Elsa state (Row 34).
- **Brain-owned fact-based verdicts (`BrainCellEvaluators.cs`, `DesktopCyclePolicy.cs`, `DesktopFindingRisk.cs`):**
  - **Verification verdict (Row 14):** Evaluate `StepReceipt.check_results` (`CheckResultFact[]`) against `CheckSpec.required`.
  - **Review verdict (Row 13):** Evaluate closed factual `StepReceipt.review_verdict` (`approved | changes_requested | needs_discussion | rejected | unclear`) together with `StepReceipt.review_issues` via `DesktopFindingRisk`—keeping `needs_discussion` distinct so Brain can route design stop-rules to a human instead of looping to implementer.
  - **Pre-merge & delivery verdict (Rows 11, 12):** Evaluate `StepReceipt.premerge_facts` (`checked_tree_matches`, `secret_scan_clean`, `base_current`, `remote_exists`, `head_detached`) and any local safety refusal receipt (`blocked-secret`), routing to sync/repair, `AwaitHuman(ActionApproval)`, or delivery.
  - **Completion verdict & issue close (Rows 10, 39):** Before `Decision::Complete`, dispatch `ExactCall::DoneFacts` to collect `DoneCheckFact[]`; Brain owns the sole `Complete` vs. repair vs. `AwaitHuman(not_done)` verdict and emits `ExactCall::TrackerAction { action: "close_issue" }` on completion.
  - **Tool capability matching (Row 35):** Intersect `allowed_tools` with `ClientStartFacts.supported_tools` and handle `StepReceipt.unsupported_tools` cleanly.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tammad/src/brain_exec.rs`, `crates/tammad/src/ipc/brain.rs`, `crates/tamma-workflows/src/engine.rs`:**
  - Dispatch strictly on `StepDirective.step_kind` and `ExactCall` variants; delete `stage_id == "sync" | "clarify"` and `is_desktop_triage_stage` behavioral branches (Row 36).
  - Delete Desktop's fixed check-name → command fallback table (`brain_exec.rs:784`, Row 32); resolve checks from `CheckSpec` + confirmed/base-pinned inventory and report per-check `CheckResultFact[]` (Row 14).
  - Execute each `GitAction` as one atomic git operation using `base_ref` and `allow_detached` from Brain (Rows 33, 42); remove private `delivery.verified` / `delivery.approved` flow gates (Rows 12, 34); report `PreMergeFacts` while retaining local execution-safety refusals (hard `blocked-secret` push refusal per `REPO-HYGIENE-CONTRACT.md`, Row 11).
  - Map `brain_exec.rs:1757`'s parsed reviewer output purely factually into `StepReceipt.review_verdict: Option<ReviewVerdict>` (`Approved | ChangesRequested | NeedsDiscussion | Rejected | Unclear`) alongside `review_issues` without computing approval locally (Row 13); pass `compiled_brief` verbatim without appending JSON instructions (Row 46).
  - Implement `ExactCall::DoneFacts` (measuring local `DoneGate` checks and returning `Vec<DoneCheckFact>`) and remove Desktop's `ipc/brain.rs:214` downgrade overruling Brain's `Decision::Complete` to `not_done` in Full mode v3 (Row 10); implement `ExactCall::TrackerAction` (Row 39).
  - Advertise concrete `supported_tools` in `ClientStartFacts` and report `unsupported_tools` if Brain requests an unknown tool, deleting hardcoded role→tool mapping tables (Row 35).
  - Remove the `workflow_id == "desktop-coding"` restriction in `takes_child` / `SpawnSubWorkflows` so `RemoteRunDriver` executes any Brain child workflow generically (Row 44).

## Architectural Context

Follow [Architecture §3 Groups 3 & 4](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-4-step-content--step-ordering-rows-32-33-34-35-36-42-44-46-47-49).

## Acceptance Criteria

1. **D14-6.AC1 · Stage renaming is safe (Row 36).** Renaming every `stage_id` in a mock Brain workflow (`sync` → `stage_alpha`, `review` → `stage_beta`) changes zero Desktop execution behavior because Desktop dispatches exclusively on `StepKind` and `ExactCall`.
2. **D14-6.AC2 · Closed factual `ReviewVerdict` + Brain verdicts (Rows 10–14, 32–34, 39).** Desktop maps reviewer replies into `ReviewVerdict::{Approved, ChangesRequested, NeedsDiscussion, Rejected, Unclear}` + `review_issues`, reports `CheckResultFact[]`, `PreMergeFacts`, and `DoneCheckFact[]`, and never overrules Brain's `Decision::Complete`. Brain owns all pass/fail/repair/human-escalation/complete/close-issue verdicts. Desktop executes one atomic git effect per `GitAction`.
3. **D14-6.AC3 · Verbatim briefs & generic children (Rows 42, 44, 46).** Reviewer `compiled_brief` reaches the provider byte-for-byte unchanged; `GitAction.base_ref` controls checkout base; `SpawnSubWorkflows` runs an arbitrary child `workflow_id` (e.g., `"desktop-docs-subtask"`) cleanly with v3 claims preserved.
4. **D14-6.AC4 · Tool capability reporting (Row 35).** Desktop advertises `supported_tools` at start and returns `unsupported_tools` if asked for an unknown tool, with no hardcoded role→tool table.
5. **D14-6.AC5 · Execution-safety limits enforced and reported.** Even when Brain directs `GitAction("push")`, a staged secret in the push range is refused locally and reported as `blocked-secret` per `REPO-HYGIENE-CONTRACT.md`.

## Tests

- **Elsa tests (`BrainCellFactEvaluationTests`):** Cover `CheckResultFact[]` required vs. optional pass/fail; `ReviewVerdict` (`approved`/`changes_requested`/`needs_discussion`/`rejected`/`unclear`) × `review_issues` via `DesktopFindingRisk`; `PreMergeFacts` failure → sync/repair; `DoneCheckFact[]` failure → repair vs. `AwaitHuman(not_done)`; `TrackerAction("close_issue")` emission.
- **Desktop integration tests:**
  - Renamed-`stage_id` test proving zero string-matching on stage names.
  - `brain_exec.rs:1757` unit tests covering all 4 legacy/current reviewer reply JSON shapes mapping to `ReviewVerdict::{Approved, ChangesRequested, NeedsDiscussion, Rejected, Unclear}`.
  - Verbatim `compiled_brief` capture test on reviewer turns.
  - Atomic `GitAction` test proving `open_pull_request` does not implicitly merge locally.
  - Arbitrary child workflow test (`SpawnSubWorkflows` with `"custom-child-v1"`).
  - `DoneFacts` test verifying `ipc/brain.rs` honours Brain's `Decision::Complete` without overruling it in Full mode v3.
  - Secret-in-push-range negative test confirming `blocked-secret` execution-safety refusal is reported as a receipt fact.

## Dependencies

- [D14-2](../story-D14-2/D14-2-brain-flow-routing-and-unified-lifecycle.md)
- [D14-4](../story-D14-4/D14-4-test-command-action-levels-and-preflight-gates.md)
