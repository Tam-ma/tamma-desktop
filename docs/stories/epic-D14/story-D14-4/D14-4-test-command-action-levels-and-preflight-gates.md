# Story D14-4: Test-Command Selection, Level-30 Confinement & Preflight Gates

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 5, 6, 7, 8, 9, 17, 19, 37, 40, 41 (+ Owner Rule 4) · **Est. Effort:** 5–7 days

## User Story

As a **developer at the default autonomy dial (75)**,  
I want Tamma to separate test-command **selection** (ask only when missing, ambiguous, or unpinned) from action **authorization** (`test.run` level 30 inside verified confinement) and move all pre-flight start gates to Brain,  
So that safely discovered project tests run automatically with narration at dial 75 without bypassing sandbox confinement or trapping runs behind an `always_escalate` card.

## Scope

### Desktop (`Tam-ma/tamma-desktop`)
- **Separate command selection from level-30 authorization & explicit safety refusals (`crates/tamma-workflows/src/test_command.rs`, `crates/tammad/src/brain_exec.rs:813, 2421`, `crates/tamma-workflows/src/engine.rs:7299`, `crates/tammad/src/ipc/brain.rs`, `orc.rs` — Rows 5, 6, 7, 8, 17):**
  - Remove hardcoded `always_escalate: true` at `test_command.rs:551`.
  - Remove Desktop's pre-start `test_command_gate` block (`engine.rs:7113-7123`), standalone `brain.run.start` card hold (`ipc/brain.rs:164-170, 275-345`), and Full-mode `start.proposal` redirect (`orc.rs:2453-2457, 2560-2672`).
  - **Safe manifest discovery & pinning (`check_pin::at_commit`):** Discover candidate test/lint commands strictly from `ProjectChecks::tracks` at `resolved_base_oid` (never from agent-edited working-tree files, symlinks, submodules, or repo-level `.tamma` overrides) and verify each candidate matches the Action Catalog's known test-runner map. Report pure selection/pin facts in `ProjectCheckFacts` (`has_confirmed_test`, `test_candidate_count`, `test_unambiguous`, `test_pin_eligible`, `pin_intact`, plus lint equivalents).
  - **Confinement-preserving execution safety & zero local dial check (`brain_exec.rs:813, 2421`):**
    - Per Owner Choice #1 (decided 2026-12-17, Lawh), Desktop performs **no local dial check and enforces no local dial floor** on Full-mode `verify_gate`; Desktop reports `autonomy_dial` in `ClientStartFacts` (and `StepReceipt.autonomy_dial` if changed mid-run) and executes Brain's `StepApprovalMode::Auto` directive directly once execution safety passes.
    - Replace the `!confirmed.contains(&argv)` block at `brain_exec.rs:813` with `eligible_pinned_checks.contains(&argv)`, where a command is admitted if it is (a) user-confirmed with intact pin, OR (b) Brain-selected with `CheckSource::ManifestDiscovered`, discovered at `resolved_base_oid` with `test_pin_eligible && pin_intact`.
    - Enforce confinement (`CheckConfinement::Sandboxed`, or unsandboxed host with unmodified base-commit worktree and zero gitignored entries per `brain_exec.rs:2452-2465` / TAM-110).
  - **Explicit broken-pin / failed-confinement refusal (independent of dial):** Because Desktop performs no local dial check in Full mode—and normal `shell.run.local` scoring would auto-run at 40 inside a verified sandbox (`brain_exec.rs:2421`) or 85 at dial ≥ 90 (`env_facts.rs:389`)—when `!pin_intact` or confinement fails (`CheckConfinement::SandboxFailed`, or dirty/ignored unsandboxed worktree), `verify_gate` MUST **refuse immediately** (`CallOutcome::blocked("verify_gate.pin_broken")` or `"verify_gate.confinement_failed"`) and report the refusal fact to Brain so Brain emits `AwaitHuman`.
- **Pre-flight fact reporting (`ipc/brain.rs`, `engine.rs`, `intake.rs`, `brain_exec.rs`, `requirements/driver.rs` — Rows 9, 19, 37, 40, 41):**
  - Remove Desktop's hard `TUTORIAL.REQUIRED` refusal on Full-mode starts (Row 9); report `tutorial_completed` in `ClientStartFacts`.
  - Remove Desktop's local up-front readiness verdict (`"Needs you first"`) in Full-mode issue intake (`intake.rs:983`, Row 19).
  - Honour `AwaitHumanDirective.allow_auto_answer` instead of hardcoding "never auto-approve" on Brain requirements waits (`requirements/driver.rs:1456`, Row 37).
  - Remove Desktop's pre-start refusal requiring every role to have a ranked local AI account (`engine.rs:2472`, `ipc/brain.rs:159`, Row 40); report `provider_offers`.
  - Remove Desktop's 1..4,256-char refusal (`brain_exec.rs:2066`, Row 41); hold long requests locally (`request_held_locally: true`) and send scrubbed/clipped preview + `request_char_len`.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Pre-flight policy evaluator (`DesktopPreflightPolicy.cs` in `Tamma.ElsaServer/BrainCell/`):**
  - **Command selection & Brain-decided level-30 authorization (Rule 4 + Choice #1):**
    - If `has_confirmed_test && pin_intact` OR (`test_candidate_count == 1 && test_unambiguous && test_pin_eligible && pin_intact`): select automatically (`CheckSpec { source: Confirmed | ManifestDiscovered, ... }`)—no selection prompt. Then compare `test.run` (level 30) against the user's reported `autonomy_dial`: at dial ≥ 30 (including default 75), emit `StepApprovalMode::Auto` with narration; at dial < 30 (e.g., dial 25), emit `AwaitHuman(ActionApproval)` before executing `VerifyGate`.
    - If `test_candidate_count == 0`, `!test_unambiguous`, `!test_pin_eligible`, or `!pin_intact`: emit preflight `Decision::AwaitHuman(Question)` at start (enabled by D14-1) asking the user to pick/enter/skip a test command (or follow Brain's `caller_kind` policy for `Agent`/`Unattended`).
  - **Onboarding, provider readiness, intake readiness & wait auto-answer (Rows 9, 19, 37, 40):** Evaluate `tutorial_completed`, check `provider_offers` only against roles the chosen flow needs (allowing zero-LLM flows to run with zero ranked accounts), compute intake readiness, and set `AwaitHumanDirective.allow_auto_answer`.

## Architectural Context

Follow [Product Spec §6](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#6-test-command-rules-command-selection-vs-action-authorization) and [Architecture §2.9](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#29-separating-test-command-selection-from-testrun-level-30-authorization--confinement).

## Acceptance Criteria

1. **D14-4.AC1 · Selection separated from authorization; no `always_escalate` (Row 7).** `test_command.rs` has no `always_escalate: true`. Brain asks for command selection only when missing (`0`), ambiguous (`≥ 2`), ineligible, or pin broken.
2. **D14-4.AC2 · Safely discovered pinned command authorized by Brain at dial 75, asked by Brain at dial 25 (Rows 5, 8, 17).** In a repo with an unconfirmed single manifest command (e.g., `Cargo.toml` → `cargo test`), Brain authorizes `StepApprovalMode::Auto` at reported dial 75 (≥ 30) and emits `AwaitHuman` at reported dial 25 (< 30); Desktop performs zero local dial check and executes the pinned command inside confinement with narration and zero confirmation card at dial 75.
3. **D14-4.AC3 · Explicit broken-pin and confinement refusal (immune to every dial).** Mutating the manifest/script in the working tree (`!pin_intact`), using a symlinked manifest, or hitting `CheckConfinement::SandboxFailed` triggers an explicit refusal (`verify_gate.pin_broken` / `verify_gate.confinement_failed`) reported to Brain—never running unconfined at any dial (75, 90, or 100).
4. **D14-4.AC4 · Standalone, tutorial, provider, intake, and length gates moved (Rows 6, 9, 19, 37, 40, 41).** `brain.run.start` forwards `caller_kind`, `tutorial_completed`, `provider_offers`, and `request_held_locally`/`request_char_len` without Desktop blocking starts; a 10,000-character request succeeds with full text local; a zero-LLM Brain flow starts with zero configured AI accounts.

## Tests

- **Elsa unit tests (`DesktopPreflightPolicyTests`):** Full matrix of `ProjectCheckFacts` × `autonomy_dial` (≥ 30 → `Auto`, < 30 → `AwaitHuman`) × `caller_kind` (confirmed, single pin-eligible manifest, missing, ambiguous, ineligible, broken pin, docs-only, unattended), `tutorial_completed`, and `provider_offers` matching required vs. unrequired roles.
- **Desktop real execution-path integration test (mandatory):** Run a real `DaemonExecutor::verify_gate` + `check_pin::at_commit` + `CheckConfinement` execution on a temporary git repo containing an unconfirmed `Cargo.toml` (single test command):
  1. With Brain directive `StepApprovalMode::Auto` (from reported dial 75): assert zero confirmation card is created, zero local dial check runs, confinement passes, and the command executes returning `CheckResultFact { status: Passed }`;
  2. With reported dial 25: assert Brain emits `AwaitHuman` before `VerifyGate` (and Desktop reports `autonomy_dial: 25` without blocking locally);
  3. Modify the manifest in the working tree and re-run at **dial 75 (sandboxed)** AND **dial 95 (unsandboxed)** → assert explicit `verify_gate.pin_broken` refusal reported to Brain (does NOT auto-run);
  4. Simulate `CheckConfinement::SandboxFailed` at **dial 95** → assert explicit `verify_gate.confinement_failed` refusal reported to Brain.
- **Desktop unit tests:** `test_command.rs` asserting `always_escalate` is absent; `ipc/brain.rs` verifying preflight facts forwarded without local `TUTORIAL.REQUIRED` or card hold; `brain_exec.rs` verifying 10,000-char local prompt scrubbing/clipping; `requirements/driver.rs` honouring `allow_auto_answer`.

## Dependencies

- [D14-2](../story-D14-2/D14-2-brain-flow-routing-and-unified-lifecycle.md)
- [D14-3](../story-D14-3/D14-3-orchestrator-narration-stop-intervene-and-insist.md)
