# Story D14-5: Brain `new-project` Workflow, Trigger API & Desktop-Cell Scheduler

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 21, 22, 23, 43 (+ Owner Rule 2) · **Est. Effort:** 6–9 days

## User Story

As a **developer adding a project to Tamma Desktop**,  
I want the Orchestrator to trigger Brain's `new-project` workflow so Brain inspects my project type, checks git/remote/agent instructions/test commands, runs `repo-hygiene` (with fingerprinted proposal approval) as one step, and manages recurring schedules in the Desktop Elsa cell,  
So that project onboarding is tailored, narrated live in chat, safe against stale proposals, and free of hardcoded Desktop triggers or crons.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Desktop-cell scheduler (`DesktopCellScheduleService.cs` + Postgres migration, registered when `desktopCell == true` in `Program.cs:406-450`):**
  - Because `ControlPlaneDbContext` and `TenantScheduledTriggerService` are intentionally excluded from Desktop cells, add two cell-local Postgres tables:
    - `desktop_schedules`: `(schedule_id, tenant_id, seat_id, project_id, workflow_id, cron_expr, enabled, next_fire_at_utc)`.
    - `desktop_schedule_fires`: `(trigger_fire_id, schedule_id, tenant_id, seat_id, project_id, fire_window_utc, status [pending|claimed|expired|cancelled], claimed_by_device_id, run_id, expires_at_utc)` with `UNIQUE (schedule_id, fire_window_utc)`.
  - Hosted service ticks due schedules under a cell advisory lock, inserting `pending` fire rows idempotently (`ON CONFLICT DO NOTHING`), and expires stale fires.
- **Trigger Service (`BrainCellTriggerService.cs`):**
  - `POST /internal/brain/v1/triggers/pending`: Authenticate `(tenant_id, seat_id, device_id)`; return ONLY `pending` fires owned by that `(tenant_id, seat_id)` whose `project_id` is in `request.project_ids`, plus `next_poll_ms`.
  - `POST /internal/brain/v1/triggers/fire`:
    - `project_added`: deduplicate against active runs (`AttachExisting`), else start `new-project` (`StartRun`).
    - `project_opened`: apply server-side cooldown (`NoOp` vs. `StartRun(repo-hygiene)`).
    - `project_removed`: disable matching `desktop_schedules` rows and cancel unclaimed `pending` `desktop_schedule_fires` for `(tenant_id, seat_id, project_id)`, returning `NoOp`.
    - `scheduled_fire` (with `trigger_fire_id`): atomically transition `pending` → `claimed (device_id, run_id)` under advisory lock—concurrent devices get `AttachExisting` / `NoOp("already_claimed")`, and retries by the claiming device replay the same `StartRunResponse`.
    - `issue_queued`: start immediately or return `TriggerDecision::Queued` / `Deferred` when concurrency limits apply.
- **`DesktopNewProjectWorkflow.cs` & `DesktopNewProjectPolicy.cs` (registered as `"new-project"`):**
  - Implements [Architecture §5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition):
    1. `probe` (`ExactCall::ProjectProbe`) → closed `ProjectFacts` + `ProjectCheckFacts`.
    2. Empty folder → `AwaitHuman` (git init / scaffold / skip) → `report`.
    3. Non-git → `AwaitHuman` (`GitAction("init_repo")` or continue without git).
    4. Git without remote → narrate local-only git status.
    5. Agent instructions → if absent, `AwaitHuman` (draft `AGENTS.md` via `ComposeInstructions` or skip).
    6. Code / monorepo test-command selection (Rule 4; skipped for docs/config repos).
    7. **`repo-hygiene` step** (git repos only): `HygieneAction(Scan)` → if `secret-staged`, `secret-tracked`, or `gaps-found`, ALWAYS run `HygieneAction(Propose)` → `AwaitHuman` approval (Brain insists when secrets are present) → `HygieneAction(Apply)`. If `Apply` reports `failed` / `changed` (proposal fingerprint mismatch), loop back to `HygieneAction(Propose)`.
    8. Schedule registration in `DesktopCellScheduleService` (per Owner Choice #2: auto-enable for git repos vs. ask).
    9. `report` → `Decision::Complete` with onboarding summary narration.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tammad/src/ipc/threads.rs` (Rows 21, 22):**
  - In Full mode (under `FULL_V3`), remove direct `wf.repo_hygiene_run(trigger: "project-added")` and local `repo_hygiene_ensure_schedule` / `repo_hygiene_forget` cron creation/teardown.
  - Notify the Orchestrator on `project.add`, `project.open`, and `project.remove` → `POST /v1/triggers/fire` → narrate and drive any returned `StartRun`.
- **`crates/tamma-workflows/src/repo_hygiene.rs` (Rows 22, 23, 43):**
  - Remove Full-mode local cron (`0 9 * * 1`), 10-minute cooldown, and active-run dedup (keep for Local-only mode).
  - Expose `ExactCall::HygieneAction { Scan | Propose | Apply }` preserving the mandatory local `approved_fingerprint` check in `repo_hygiene.rs:446-470` (never applying without a matching proposal fingerprint; returning `HygieneReceipt` counts/outcomes only, zero paths).
- **`crates/tammad/src/brain_exec.rs`:**
  - Implement read-only `ExactCall::ProjectProbe` returning closed `ProjectFacts` + `ProjectCheckFacts` and `GitAction { action_key: "init_repo" }`.
  - Add `PendingTriggers` poller respecting Brain's `next_poll_ms`, claiming due fires idempotently via `POST /v1/triggers/fire { trigger: ScheduledFire, trigger_fire_id }`.

## Architectural Context

Follow [Product Spec §5](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-flow-new-project) and [Architecture §3 Group 2](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-2-triggers--schedules-rows-21-22-43) & [§5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition).

## Acceptance Criteria

1. **D14-5.AC1 · Adding a project triggers Brain `new-project` via Orchestrator (Row 21).** In Full mode, `project.add` notifies the Orchestrator, calls `/v1/triggers/fire(project_added)`, narrates start and every step in chat, and starts zero local `repo-hygiene` workflows directly.
2. **D14-5.AC2 · All `new-project` branches execute cleanly.** Verified for empty, non-git, git without remote, git with remote + missing `AGENTS.md`, docs-only git repo, and git repo with a tracked/staged secret.
3. **D14-5.AC3 · Fingerprinted proposal required before `Apply` (including secret fixes) (Row 23).** Every hygiene fix path—including `secret-staged` and `secret-tracked`—executes `Scan` → `Propose` → `AwaitHuman` approval (recording `approved_fingerprint`) → `Apply`. If files change between `Propose` and `Apply`, Desktop refuses to apply (`failed`/`changed`) and Brain re-proposes.
4. **D14-5.AC4 · Desktop-cell scheduling, ownership & idempotent claim (Rows 22, 43).** `DesktopCellScheduleService` runs inside Desktop cells (no `ControlPlaneDbContext` dependency). `/v1/triggers/pending` enforces `(tenant_id, seat_id)` + `project_ids` ownership; duplicate/concurrent trigger deliveries never create two runs (`AttachExisting` / `already_claimed`); `project_removed` disables schedules and cancels unclaimed fires.
5. **D14-5.AC5 · `Queued` & `Deferred` trigger outcomes handled cleanly.** Desktop narrates `TriggerDecision::Queued` and respects `Deferred.retry_after_ms`. Local-only mode continues working unchanged.

## Tests

- **Elsa tests:**
  - `DesktopNewProjectPolicyTests` covering all 6 branches, Brain-driven insist on secrets, and `Propose` → `Approve` → `Apply` + `changed` → re-propose loop.
  - `DesktopCellScheduleServiceTests` verifying Desktop-cell DI registration (`desktopCell == true`), at-most-once fire creation, cross-seat isolation on `/v1/triggers/pending`, concurrent multi-device duplicate trigger claim (`AttachExisting` / `already_claimed`), replay idempotency for the claiming device, and `project_removed` cleanup.
  - `BrainCellTriggerServiceTests` covering `project_added` duplicate delivery, `project_opened` cooldown, and `Queued`/`Deferred` responses.
- **Desktop integration tests:**
  - Temp-dir fixtures verifying `ProjectProbe` emits exact closed `ProjectFacts` with zero path leakage.
  - **Changed-proposal test:** Run `HygieneAction(Propose)` → approve → mutate a tracked file on disk before `HygieneAction(Apply)` → assert Desktop refuses mutation (`outcome: "failed"`, reason `"changed"`) and Brain loops back to `Propose`.
  - **Duplicate trigger delivery test:** Deliver the same `project_added` / `trigger_fire_id` twice and assert only one run starts and narration attaches cleanly without duplication.
  - `ipc/threads.rs` test asserting `project.add` calls `/v1/triggers/fire` and creates zero local cron schedules in Full mode.

## Dependencies

- [D14-3](../story-D14-3/D14-3-orchestrator-narration-stop-intervene-and-insist.md)
- [D14-4](../story-D14-4/D14-4-test-command-action-levels-and-preflight-gates.md)
- **Owner Choice:** #2 (auto-enable weekly hygiene schedule in `DesktopCellScheduleService` vs. ask during `new-project`).
