# Story D13-5: Brain `new-project` Workflow, Trigger API & Server-Owned Schedules

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 21, 22, 23, 43 (+ Owner Rule 2) · **Est. Effort:** 6–9 days

## User Story

As a **developer adding a project to Tamma Desktop**,  
I want the Orchestrator to trigger Brain's `new-project` workflow so Brain inspects my project type, checks git/remote/agent instructions/test commands, runs `repo-hygiene` as one step, and manages any recurring hygiene schedule on the server,  
So that project setup is tailored to each repository, narrated live in chat, and never hardcoded in Desktop.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Trigger Service (`BrainCellTriggerService.cs`):**
  - Handle `POST /internal/brain/v1/triggers/fire`:
    - `project_added`: deduplicate against active runs (`AttachExisting`), else start `new-project` and return `StartRun(StartRunResponse)`.
    - `project_opened`: apply server-side cooldown (replaces Row 43 Desktop 10-min rule) and decide `NoOp` vs `StartRun(repo-hygiene)`.
    - `project_removed`: pause/delete any `ScheduledTrigger` rows for `(seat, project_id)` in `TenantScheduledTriggerService` and return `NoOp`.
    - `manual_project_check`: start `new-project` or `repo-hygiene`.
  - Handle `POST /internal/brain/v1/triggers/pending`: return due scheduled triggers for the seat's attached `project_ids` plus `next_poll_ms`.
- **`DesktopNewProjectWorkflow.cs` & `DesktopNewProjectPolicy.cs` (registered as `"new-project"`):**
  - Implements the full branching state machine from [Architecture §5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition):
    1. `probe` (`ExactCall::ProjectProbe`) → collects closed `ProjectFacts` + `ProjectCheckFacts`.
    2. Empty-folder branch (`project_type == empty`) → offer git init / skip → `report`.
    3. Non-git branch (`!is_git_repo`) → `AwaitHuman` offering `git init` (`ExactCall::GitAction { action_key: "init_repo" }`) or continue without git.
    4. No-remote branch (`is_git_repo && !has_remote`) → narrate local-only status.
    5. Agent instructions check (`!has_agent_instructions`) → `AwaitHuman` offering to draft starter `AGENTS.md` (`ProviderTurn` / `ComposeInstructions`) or skip.
    6. Test/lint command branch (`code_single | code_monorepo`) → applies Rule 4 (auto-select at dial ≥ 30 if unambiguous & pin intact, else `AwaitHuman`; skipped for `docs_only`/`config_only`).
    7. **`repo-hygiene` step** (git repos only, reusing `RepoGitPolicy`): `HygieneAction(Scan)` → if `secret-staged` or `secret-tracked`, emit `AwaitHuman` with `insistence: Insist (max_pushbacks: 1)`; if `gaps-found`, `HygieneAction(Propose)` → `approve` → `HygieneAction(Apply)`.
    8. Schedule registration in `TenantScheduledTriggerService` (per Owner Decision #4: auto-enable for git repos or ask during onboarding).
    9. `report` → `Decision::Complete` with onboarding summary narration.

### Desktop (`Tam-ma/tamma-desktop`)
- **`crates/tammad/src/ipc/threads.rs` (Rows 21, 22):**
  - In Full mode, remove the direct `wf.repo_hygiene_run(trigger: "project-added")` call and local `repo_hygiene_ensure_schedule` / `repo_hygiene_forget` schedule creation/teardown.
  - Instead, notify the Orchestrator on `project.add`, `project.open`, and `project.remove`; the Orchestrator calls `POST /v1/triggers/fire` and drives any returned `StartRun` with full chat narration.
- **`crates/tamma-workflows/src/repo_hygiene.rs` (Rows 22, 23, 43):**
  - Remove Full-mode local cron creation (`0 9 * * 1`), local 10-minute cooldown, and local active-run dedup (keep intact for Local-only mode when Brain is off).
  - Expose `ExactCall::HygieneAction { Scan | Propose | Apply }` to `DaemonExecutor`, returning strictly sanitized `HygieneReceipt` (zero paths).
- **`crates/tammad/src/brain_exec.rs` (`ExactCall::ProjectProbe` & `GitAction { action_key: "init_repo" }`):**
  - Implement local read-only `ProjectProbe` returning closed `ProjectFacts` (`project_type`, `is_git_repo`, `has_remote`, `default_branch_present`, `head_detached`, `has_agent_instructions`, `instruction_kinds`, `languages`) + `ProjectCheckFacts` (never paths or file contents).
  - Add background `PendingTriggers` poller respecting Brain's `next_poll_ms`, handing due scheduled triggers to the Orchestrator for narrated execution.

## Architectural Context

Follow [Product Spec §5](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-flow-new-project) and [Architecture §5](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#5-the-new-project-brain--elsa-workflow-definition).

## Acceptance Criteria

1. **D13-5.AC1 · Adding a project triggers Brain `new-project` via Orchestrator (Row 21).** In Full mode, `project.add` notifies the Orchestrator, fires `POST /v1/triggers/fire(project_added)`, narrates the flow start in chat, and executes Brain's `new-project` directives. Zero local `repo-hygiene` workflow is started directly by Desktop.
2. **D13-5.AC2 · All project-type branches execute cleanly.** Verified end-to-end for: (a) empty folder, (b) non-git code folder, (c) git repo without remote, (d) git repo with remote and missing `AGENTS.md`, (e) docs-only git repo, and (f) git repo with a tracked secret (triggers `insist` pushback once, respects confirmed skip).
3. **D13-5.AC3 · `repo-hygiene` runs as a step inside `new-project` (Row 23).** Hygiene scan, proposal, approval, and apply are driven by Brain directives and report only `HygieneReceipt` counts/outcomes (zero paths on the wire).
4. **D13-5.AC4 · Server-owned schedules & deduplication (Rows 22, 43).** Desktop creates zero local cron schedules in Full mode. Brain registers/pauses schedules via `TenantScheduledTriggerService` on `project_added` / `project_removed`, deduplicates concurrent `project_added` triggers (`AttachExisting`), and enforces `project_opened` cooldown server-side (`NoOp`).
5. **D13-5.AC5 · Local-only mode preserved.** With Brain disabled, `project.add` still runs local `repo-hygiene` as before.

## Tests

- **Elsa policy & workflow tests:** `DesktopNewProjectPolicyTests` covering all 6 project-type/git/remote/instructions/checks/hygiene branches, `insist` on `secret-tracked` & `secret-staged`, and `BrainCellTriggerServiceTests` covering `project_added` dedup, `project_opened` cooldown, `project_removed` schedule pause, and `pending` due-trigger delivery.
- **Desktop integration tests:**
  - Temp-dir fixtures for empty, non-git, git-no-remote, git-with-remote-no-agents-md, docs-only, and tracked-secret repos verifying `ProjectProbe` produces exact closed `ProjectFacts` with zero path leakage.
  - `ipc/threads.rs` integration test against mock Brain verifying `project.add` calls `/v1/triggers/fire`, creates 0 local schedules, and posts `ORC.MESSAGE.APPENDED` narration for every `new-project` step.

## Dependencies

- [D13-3](../story-D13-3/D13-3-orchestrator-narration-stop-intervene-and-insist.md)
- [D13-4](../story-D13-4/D13-4-test-command-action-levels-and-preflight-gates.md)
- **Owner Decision:** #4 (auto-enable weekly schedule vs ask during `new-project`).
