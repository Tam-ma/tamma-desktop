# Story D13-4: Action-Level Test Command & Brain-Driven Pre-Flight Gates

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 5, 6, 7, 8, 9, 17, 19, 37, 40, 41 (+ Owner Rule 4) · **Est. Effort:** 5–7 days

## User Story

As a **developer with the default autonomy dial (75)**,  
I want Tamma to run my project's unambiguous test command automatically with narration instead of blocking every run with an `always_escalate` card, and I want Brain—not Desktop—to own all pre-flight start gates,  
So that work starts smoothly when checks are clear and asks only when a real decision is missing or ambiguous.

## Scope

### Desktop (`Tam-ma/tamma-desktop`)
- **Action-level test command (`crates/tamma-workflows/src/test_command.rs`, `crates/tammad/src/ipc/brain.rs`, `crates/tamma-workflows/src/engine.rs`, `orc.rs` — Rows 5, 6, 7, 8, 17):**
  - Remove hardcoded `always_escalate: true` at `test_command.rs:551`.
  - Bind test-command execution to Action Catalog `test.run` (level 30): at dial ≥ 30 (including default 75), a single unambiguous manifest-discovered test/lint command with intact pin is marked `test_within_dial: true`, `test_unambiguous: true`, `pin_intact: true` in `ProjectCheckFacts`.
  - Remove Desktop's pre-start `test_command_gate` block before Full-mode runs (`engine.rs:7113-7123`), remove the standalone `brain.run.start` test-command card hold (`ipc/brain.rs:164-170, 275-345`), and remove the `start.proposal` card redirect for unconfirmed checks in Full mode (`orc.rs:2453-2457, 2560-2672`).
  - Keep local fact measurement and security pin verification (if a manifest or script changed since base commit, `pin_intact: false`).
- **Pre-flight fact reporting (`ipc/brain.rs`, `engine.rs`, `intake.rs`, `brain_exec.rs`, `requirements/driver.rs` — Rows 9, 19, 37, 40, 41):**
  - Remove Desktop's hard `TUTORIAL.REQUIRED` refusal on Full-mode starts (Row 9); report `tutorial_completed: bool` in `ClientStartFacts`.
  - Remove Desktop's local up-front readiness verdict (`"Needs you first"` blocking start) in Full-mode issue intake (`intake.rs:983`, Row 19).
  - Honour `AwaitHumanDirective.allow_auto_answer` instead of hardcoding "never auto-approve" on Brain requirements waits (`requirements/driver.rs:1456`, Row 37).
  - Remove Desktop's pre-start refusal requiring every role to have a ranked local AI account (`engine.rs:2472`, `ipc/brain.rs:159`, Row 40); report available accounts as `ClientStartFacts.provider_offers`.
  - Remove Desktop's 1..4,256-char hard rejection (`brain_exec.rs:2066`, Row 41); hold long requests locally (`request_held_locally: true`) and send scrubbed/clipped preview + `request_char_len`.

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`)
- **Pre-flight policy evaluator (`DesktopPreflightPolicy.cs` in `Tamma.ElsaServer/BrainCell/`):**
  - **Test-command decision (Owner Rule 4):**
    - If `has_confirmed_test` OR (`test_unambiguous && test_within_dial && pin_intact`): proceed automatically and emit a `NarrationCue` naming the check phase (Desktop interpolates the local command string in chat).
    - If `test_candidate_count == 0`, `!test_unambiguous`, `!test_within_dial`, or `!pin_intact`: emit `AwaitHuman(Question)` asking the user to pick/enter/skip the test command (or handle per `caller_kind` when `Agent`/`Unattended`).
  - **Onboarding / tutorial gate (Row 9):** Decide from `tutorial_completed` whether to prepend an onboarding step or proceed.
  - **Provider readiness (Row 40):** Check `provider_offers` against only the roles the chosen flow actually needs (allowing zero-LLM flows like `new-project` probes to run with zero ranked accounts, and emitting a clear `AwaitHuman` / `Escalate` when a needed role is missing).
  - **Issue readiness & wait auto-answer (Rows 19, 37):** Compute readiness in Elsa and explicitly set `AwaitHumanDirective.allow_auto_answer`.

## Architectural Context

Follow [Product Spec §6](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#6-test-command-confirmation-rules-action-levels) and [Architecture §3 Group 3](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#group-3-gates-asks--autonomy-rows-517-19-23-37-3941).

## Acceptance Criteria

1. **D13-4.AC1 · No `always_escalate` on test-command card (Row 7).** `test_command.rs` no longer sets `always_escalate: true`. At dial 75, an unambiguous `Cargo.toml` / `package.json` test command runs automatically without showing a confirmation card, and the Orchestrator narrates which command is being run.
2. **D13-4.AC2 · Asks only when genuinely needed (Rows 5, 6, 8, 17).** When no test command is found, when 2+ ambiguous candidates exist, when dial < 30 (e.g., dial 25), or when the check pin changed on disk, Brain emits `AwaitHuman` and waits for the user's choice.
3. **D13-4.AC3 · Standalone & unattended runs governed by Brain (Row 6).** `brain.run.start` with `person: false` or an agent caller forwards `caller_kind` and `ProjectCheckFacts` to Brain instead of short-circuiting locally to `not_done`.
4. **D13-4.AC4 · Tutorial, provider, intake, and length gates moved (Rows 9, 19, 37, 40, 41).** Desktop sends `tutorial_completed`, `provider_offers`, and `request_held_locally`/`request_char_len` without locally refusing starts; a 10,000-character chat request succeeds with full text kept on-device; a zero-LLM Brain flow starts with zero configured AI accounts.

## Tests

- **Elsa unit tests (`DesktopPreflightPolicyTests`):** Truth-table coverage of `ProjectCheckFacts` × `autonomy_dial` × `caller_kind` (confirmed, unambiguous@75, unambiguous@25, missing, ambiguous, pin-changed, docs-only, unattended), `tutorial_completed`, and `provider_offers` matching required vs unrequired roles.
- **Desktop unit & integration tests:**
  - `test_command.rs` test asserting `always_escalate` is absent and `test.run` (level 30) auto-selects at dial 75, asks at dial 25, asks when candidates = 0 or ≥ 2, and asks when pin breaks.
  - `ipc/brain.rs` test verifying `brain.run.start` sends `ClientStartFacts` even when tutorial is incomplete or unconfirmed checks exist.
  - `brain_exec.rs` test verifying a 10,000-char prompt is accepted, held locally, and scrubbed/clipped on the wire without exceeding `MAX_BODY_BYTES`.
  - `requirements/driver.rs` test verifying `AwaitHumanDirective.allow_auto_answer` is honoured verbatim.

## Dependencies

- [D13-2](../story-D13-2/D13-2-brain-flow-routing-and-unified-lifecycle.md)
- [D13-3](../story-D13-3/D13-3-orchestrator-narration-stop-intervene-and-insist.md)
