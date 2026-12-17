# Story D14-5: Brain `new-project` Workflow, Trigger API & Desktop-Cell Scheduler

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 21, 22, 23, 43 (+ Owner Rule 2) · **Est. Effort:** 6–9 days

## User Story

As a **developer adding a project to Tamma Desktop**,  
I want the Orchestrator to trigger Brain's `new-project` workflow so Brain inspects my project type, checks git/remote/agent instructions/test commands, runs `repo-hygiene` (with fingerprinted proposal approval) as one step, and manages recurring schedules in the Desktop Elsa cell,  
So that project onboarding is tailored, narrated live in chat, safe against stale proposals, and free of hardcoded Desktop triggers or crons.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Desktop-cell scheduler & work queue (`DesktopCellScheduleService.cs` + Postgres migration, registered when `desktopCell == true` in `Program.cs:406-450`):**
  - Because `ControlPlaneDbContext` and `TenantScheduledTriggerService` are intentionally excluded from Desktop cells, add three cell-local Postgres tables:
    - `desktop_schedules`: `(schedule_id, tenant_id, seat_id, project_id, workflow_id, cron_expr, enabled, next_fire_at_utc)`.
    - `desktop_queued_work`: `(queue_id, tenant_id, seat_id, project_id, workflow_id, priority, enqueued_at_utc, status [queued|promoted|claimed|cancelled])` for concurrency-queued triggers (Row 38).
    - `desktop_schedule_fires`: unified pending delivery ledger `(trigger_fire_id, kind [scheduled_fire|queued_work], schedule_id?, queue_id?, tenant_id, seat_id, project_id, fire_window_utc?, status [pending|claimed|expired|cancelled], claimed_by_device_id, run_id, expires_at_utc)` with `UNIQUE (schedule_id, fire_window_utc)` and `UNIQUE (queue_id)`.
  - Hosted service ticks due schedules under a cell advisory lock (`ON CONFLICT DO NOTHING`), promotes queued work from `desktop_queued_work` into `pending` fires (`kind = 'queued_work'`) when active runs complete, and expires stale fires.
- **Trigger Service (`BrainCellTriggerService.cs`):**
  - `POST /internal/brain/v1/triggers/pending`: Authenticate `(tenant_id, seat_id, device_id)`; return ONLY `pending` fires (both `ScheduledFire` and promoted `QueuedWork`) owned by that `(tenant_id, seat_id)` whose `project_id` is in `request.project_ids`, plus `next_poll_ms`.
  - `POST /internal/brain/v1/triggers/fire`:
    - `project_added`: deduplicate against active runs (`AttachExisting`), else start `new-project` (`StartRun`).
    - `project_opened`: apply server-side cooldown (`NoOp` vs. `StartRun(repo-hygiene)`).
    - `project_removed`: disable matching `desktop_schedules` rows and cancel unclaimed `pending` fires and `desktop_queued_work` items for `(tenant_id, seat_id, project_id)`, returning `NoOp`.
    - `scheduled_fire` / `queued_work_ready` (with `trigger_fire_id` and optional `queue_id`): atomically transition `pending` → `claimed (device_id, run_id)` under advisory lock—concurrent devices get `AttachExisting` / `NoOp("already_claimed")`, and retries by the claiming device replay the same `StartRunResponse`.
    - `issue_queued`: start immediately or enqueue in `desktop_queued_work` returning `TriggerDecision::Queued` / `Deferred` when concurrency limits apply.
- **`DesktopNewProjectWorkflow.cs` & `DesktopNewProjectPolicy.cs` (registered as `"new-project"`):**
  - Implements [Architecture §5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition):
    1. `probe` (`ExactCall::ProjectProbe`) → closed `ProjectFacts` + `ProjectCheckFacts`.
    2. Empty folder → `AwaitHuman` (git init / scaffold / skip) → `report`.
    3. Non-git → `AwaitHuman` (`GitAction("init_repo")` or continue without git).
    4. Git without remote → narrate local-only git status.
    5. Agent instructions → if absent, `AwaitHuman` (draft `AGENTS.md` via `ComposeInstructions` or skip).
    6. Code / monorepo test-command selection (Rule 4; skipped for docs/config repos).
    7. **`repo-hygiene` step** (git repos only): `HygieneAction(Scan)` (`hygiene_scan`) → if `secret-staged`, `secret-tracked`, or `gaps-found`, ALWAYS run `HygieneAction(Propose)` (`hygiene_propose`) → `AwaitHuman` approval (Brain insists when secrets are present) → `HygieneAction(Apply)` (`hygiene_apply`). Desktop sends the nested `StepReceipt.hygiene` (leaving top-level hygiene fields unset so `tamma-brain-protocol/src/repo_hygiene.rs:314-319` remains strict for repo workflows, while `check_nested_hygiene` validates `new-project`'s nested `hygiene` against `RepoStepId::{HygieneCheck, Propose, Apply}` and checks the status-only failure exception `status: Failed, hygiene: None` before nested extraction). In Elsa, add a `DesktopNewProjectPolicy.WorkflowId => DesktopNewProjectPolicy.ReceiptJsonFor(directive.StageId!, request.Receipt)` branch at `BrainCellBridgeService.cs:370` that checks the status-only failure exception first (`Status == Failed && Hygiene is null` → projects to failed `RepoGitReceipt`), otherwise extracts `request.Receipt.Hygiene` and delegates to a shared `RepoGitPolicy.ProjectHygieneReceipt(...)` helper (factored out of `RepoGitPolicy.ReceiptJsonFor` at `RepoGitPolicy.cs:113-143`)—matching `(Apply, "proposal-changed") when status == ReceiptStatus.NeedsRevision` before the non-`Succeeded` fallback and serializing `status: "needs_revision"`—so `RepoGitPolicy.ReadReceipt` (`RepoGitPolicy.cs:150-177`) receives both status-only failures (`RepoGitReceipt("failed")`) and `"proposal-changed"` intact for both standalone `repo-hygiene` and `new-project`, looping cleanly back to `HygieneAction(Propose)` on `"proposal-changed"`.
    8. Schedule registration in `DesktopCellScheduleService` (per Owner Choice #2: auto-enable for git repos vs. ask).
    9. `report` → `Decision::Complete` with onboarding summary narration.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tammad/src/ipc/threads.rs` (Rows 21, 22):**
  - In Full mode (under `FULL_V3`), remove direct `wf.repo_hygiene_run(trigger: "project-added")` and local `repo_hygiene_ensure_schedule` / `repo_hygiene_forget` cron creation/teardown.
  - Notify the Orchestrator on `project.add`, `project.open`, and `project.remove` → `POST /v1/triggers/fire` → narrate and drive any returned `StartRun`.
- **`crates/tamma-workflows/src/repo_hygiene.rs` (Rows 22, 23, 43):**
  - Remove Full-mode local cron (`0 9 * * 1`), 10-minute cooldown, and active-run dedup (keep for Local-only mode).
  - Expose `ExactCall::HygieneAction { Scan | Propose | Apply }` preserving the mandatory local `approved_fingerprint` check in `repo_hygiene.rs:446-470`, validating all five `u32` counts (`counts.secret`, `counts.generated`, `counts.local`, `rules_added`, `files_untracked`) against `<= MAX_HYGIENE_COUNT` (`100_000`, matching TammaBrain `HygieneCount` at `repo_hygiene.rs:157`) before serialization—if any exceeds the bound (even when `tamma-git/src/hygiene.rs:158` counts past `MAX_STORED_PATHS`), record `"hygiene.count_out_of_range"` **locally only** (Desktop log / local DCB event, never in `notes` or anywhere on the wire), never silently clamp, and send a plain status-only `StepReceipt { status: ReceiptStatus::Failed, notes: None }` with no hygiene fields—and returning closed outcome `"proposal-changed"` (added to `HYGIENE_STEPS` in `protocol.rs:506` and as `RepoOutcome::ProposalChanged` in `RepoStepId::Apply.outcomes()` in `tamma-brain-protocol/src/repo_hygiene.rs`) with `ReceiptStatus::NeedsRevision` on mismatch, sent in nested `StepReceipt.hygiene` (with `HygieneReceipt.run_id` stripped of `"wf-"` to bare 36-char UUIDv7) on `new-project` stages leaving top-level hygiene fields `None`, and in the newly added optional top-level `StepReceipt.{outcome, counts, rules_added, files_untracked}` (`protocol.rs:636-678`) on standalone `repo-hygiene` runs.
- **`crates/tammad/src/brain_exec.rs`:**
  - Implement read-only `ExactCall::ProjectProbe` returning closed `ProjectFacts` + `ProjectCheckFacts` and `GitAction { action_key: "init_repo" }`.
  - Add `PendingTriggers` poller respecting Brain's `next_poll_ms`, claiming both `ScheduledFire` and promoted `QueuedWork` items idempotently via `POST /v1/triggers/fire { trigger: ScheduledFire | QueuedWorkReady, trigger_fire_id, queue_id? }`.

## Architectural Context

Follow [Product Spec §5](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-flow-new-project) and [Architecture §3 Group 2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-2-triggers--schedules-rows-21-22-43) & [§5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition).

## Acceptance Criteria

1. **D14-5.AC1 · Adding a project triggers Brain `new-project` via Orchestrator (Row 21).** In Full mode, `project.add` notifies the Orchestrator, calls `/v1/triggers/fire(project_added)`, narrates start and every step in chat, and starts zero local `repo-hygiene` workflows directly.
2. **D14-5.AC2 · All `new-project` branches execute cleanly.** Verified for empty, non-git, git without remote, git with remote + missing `AGENTS.md`, docs-only git repo, and git repo with a tracked/staged secret.
3. **D14-5.AC3 · Fingerprinted proposal, nested `new-project` hygiene mapping & `"proposal-changed"` (Row 23).** Every hygiene fix path—including `secret-staged` and `secret-tracked`—executes `Scan` → `Propose` → `AwaitHuman` approval (recording `approved_fingerprint`) → `Apply`. On `new-project` stages, Desktop populates nested `StepReceipt.hygiene` (with top-level hygiene fields unset), TammaBrain validates it via `check_nested_hygiene` (allowing `RepoOutcome::ProposalChanged` in `RepoStepId::Apply.outcomes()` while still rejecting top-level hygiene fields on non-repo workflows at `repo_hygiene.rs:314-319`), and Elsa (`BrainCellBridgeService.cs:370` → `DesktopNewProjectPolicy.ReceiptJsonFor` → `RepoGitPolicy.ProjectHygieneReceipt` → `RepoGitPolicy.ReadReceipt`) preserves `outcome: "proposal-changed"` + `status: "needs_revision"` and loops back to `Propose`.
4. **D14-5.AC4 · Desktop-cell scheduling, ownership & idempotent claim (Rows 22, 43).** `DesktopCellScheduleService` runs inside Desktop cells (no `ControlPlaneDbContext` dependency). `/v1/triggers/pending` enforces `(tenant_id, seat_id)` + `project_ids` ownership; duplicate/concurrent trigger deliveries never create two runs (`AttachExisting` / `already_claimed`); `project_removed` disables schedules and cancels unclaimed fires.
5. **D14-5.AC5 · `Queued` & `Deferred` trigger outcomes handled cleanly.** Desktop narrates `TriggerDecision::Queued` and respects `Deferred.retry_after_ms`. Local-only mode continues working unchanged.

## Tests

- **Elsa tests:**
  - `DesktopNewProjectPolicyTests` covering all 6 branches, Brain-driven insist on secrets, and `Propose` → `Approve` → `Apply` + `changed` → re-propose loop.
  - `DesktopCellScheduleServiceTests` verifying Desktop-cell DI registration (`desktopCell == true`), at-most-once fire creation, cross-seat isolation on `/v1/triggers/pending`, concurrent multi-device duplicate trigger claim (`AttachExisting` / `already_claimed`), replay idempotency for the claiming device, and `project_removed` cleanup.
  - `BrainCellTriggerServiceTests` covering `project_added` duplicate delivery, `project_opened` cooldown, and `Queued`/`Deferred` responses.
- **Desktop integration tests:**
  - Temp-dir fixtures verifying `ProjectProbe` emits exact closed `ProjectFacts` with zero path leakage.
  - **Changed-proposal test (all 3 repos, both standalone `repo-hygiene` and nested `new-project`):** Run `HygieneAction(Propose)` → approve → mutate a tracked file on disk before `HygieneAction(Apply)` → assert Desktop emits closed outcome `"proposal-changed"` (`ReceiptStatus::NeedsRevision`, nested in `StepReceipt.hygiene` with bare 36-char UUIDv7 `run_id` stripped of `"wf-"` for `new-project`, and in optional top-level `StepReceipt.{outcome, counts, rules_added, files_untracked}` for standalone `repo-hygiene`), TammaBrain deserializes `RepoRunId` cleanly and `check_nested_hygiene` accepts `RepoOutcome::ProposalChanged` on `new-project`/`hygiene_apply` (while rejecting top-level hygiene fields on `new-project` or nested `hygiene` on non-hygiene stages), Elsa `BrainCellBridgeService.cs:370` → `DesktopNewProjectPolicy.ReceiptJsonFor` → `RepoGitPolicy.ProjectHygieneReceipt` emits `status: "needs_revision"` + `outcome: "proposal-changed"` into `RepoGitPolicy.ReadReceipt` (not coerced to `"failed"`), and Brain loops cleanly back to `Propose`.
  - **Hygiene count bound & status-only failure E2E test (standalone + all 3 `new-project` hygiene stages):**
    - Feed a count > `MAX_HYGIENE_COUNT` (`100_001`) into each of the five fields (`counts.secret`, `counts.generated`, `counts.local`, `rules_added`, `files_untracked`) for standalone `repo-hygiene` → assert Desktop records `"hygiene.count_out_of_range"` locally only, sends a plain `ReceiptStatus::Failed` receipt with `notes: None` and zero hygiene fields (never clamped), TammaBrain `check_step_receipt` (`repo_hygiene.rs:306-336`) accepts it, and Elsa `RepoGitPolicy.ReceiptJsonFor` → `ReadReceipt` produces `RepoGitReceipt("failed")`.
    - Run the status-only failure path (`status: ReceiptStatus::Failed, hygiene: None, notes: None`) end to end across Desktop → TammaBrain `check_nested_hygiene` → Elsa `BrainCellBridgeService.cs:370` → `DesktopNewProjectPolicy.ReceiptJsonFor` → `RepoGitPolicy.ReadReceipt` for **each** of `hygiene_scan`, `hygiene_propose`, and `hygiene_apply` → assert every one is accepted (not HTTP 400) and maps cleanly to `RepoGitReceipt("failed")` (while a non-`Failed` receipt missing `hygiene` is still rejected with HTTP 400).
  - **Duplicate trigger delivery test:** Deliver the same `project_added` / `trigger_fire_id` twice and assert only one run starts and narration attaches cleanly without duplication.
  - `ipc/threads.rs` test asserting `project.add` calls `/v1/triggers/fire` and creates zero local cron schedules in Full mode.

## Dependencies

- [D14-3](../story-D14-3/D14-3-orchestrator-narration-stop-intervene-and-insist.md)
- [D14-4](../story-D14-4/D14-4-test-command-action-levels-and-preflight-gates.md)
- **Owner Choice:** #2 (auto-enable weekly hygiene schedule in `DesktopCellScheduleService` vs. ask during `new-project`).
