# Story D13-3: Orchestrator Chat Narration, Stop, Intervene & Insist-Never-Force

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 25, 47 (+ Owner Rule 3) · **Est. Effort:** 6–9 days

## User Story

As a **Tamma user running any Full-mode flow**,  
I want the Orchestrator to narrate when every flow starts and what each step is doing in chat, let me stop or intervene at any moment, and explain/insist once without ever forcing me on risky steps,  
So that I always know what is happening and stay in full control of my workspace.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`) & Gateway (`Tam-ma/tamma-brain`)
- **Narration generation (`BrainCellNarration` in `Tamma.ElsaServer`):**
  - Populate `NarrationCue { label, message, why, importance }` on every `StartRunResponse`, `StepDirective`, `AwaitHumanDirective`, `InterveneResponse`, and `RunSummary` across all Desktop root workflows (`desktop-work`, `desktop-issue-cycle`, `desktop-debug`, `desktop-coding`, `desktop-triage`, `new-project`, `repo-hygiene`).
  - Emit `RunEvent` records with `kind: "narration"`, `"intervention.applied"`, and `"insist.acknowledged"`.
- **Mid-run intervention (`BrainCellBridgeService.InterveneAsync`):**
  - Accept `/internal/brain/v1/workflows/intervene` for any running or paused root run.
  - Acquire `BrainCellInstanceLocks`, deliver an `InterventionSignal` (`Steer | SkipStep | Replan | SwitchFlow`) into the Elsa workflow state, update subsequent directives / skip current stage / replan as instructed, and return `InterveneResponse { decision, narration }`.
- **Insist-never-force policy:**
  - Set `AwaitHumanDirective.insistence` (`max_pushbacks: 1`, `why`, `risk_summary`, `pushback_prompt`) on high-importance waits (e.g., tracked/staged secrets, skipping verification, high-risk delivery).
  - When `RespondRequest { choice: "decline", insist_acknowledged: true }` arrives, record `insist.acknowledged` and advance cleanly—never re-prompting the same wait.

### Desktop (`Tam-ma/tamma-desktop`)
- **Live Chat Narration (`crates/tammad/src/brain_exec.rs`, `crates/tamma-workflows/src/orc.rs`, `engine.rs` — Row 47):**
  - Replace hardcoded `note_cloud_waiting` chat text with a dedicated `BrainNarrator` that emits `ORC.MESSAGE.APPENDED` (`kind: "brain.narration"`) on flow start, each step start/completion/retry, human wait, intervention, and flow end.
  - Enforce copy-guard / plain-English rules and never log or display raw `compiled_brief` or internal IDs.
- **Instant Stop (`BrainRunRegistry` in `tammad` — Row 25):**
  - Track active Full-mode runs per project with a `CancellationToken` and `AgentPidRegistry` link.
  - Clicking **Stop**, typing *"stop"* / *"cancel"*, or calling `workflow.cancel` / `brain.run.cancel` immediately cancels the token, aborts active local turns/commands within 2 s, calls `POST /v1/workflows/cancel`, and narrates what finished vs remained untouched.
- **Mid-Run Intervene (`orc.rs` + `driver.rs`):**
  - When a user sends a chat message in a project with an active Full run, Orchestrator routes:
    - Stop intent → Stop path;
    - Direct answer to pending `AwaitHuman` → `POST /v1/workflows/respond`;
    - Steering/skip/replan instruction → `POST /v1/workflows/intervene` + interrupt/pause local step cleanly;
    - Unrelated read-only question → answer without disrupting the run.
- **Insist-Never-Force Handler (`crates/tamma-brain-client/src/driver.rs` `HumanWaits` + UI/Chat):**
  - Track `pushbacks_shown: u8` per `wait_id` in memory.
  - On first decline of an `insistence` wait (`pushbacks_shown < max_pushbacks`), show `insistence.pushback_prompt` with safe recommendation vs explicit *"Yes, skip anyway"*.
  - On second decline, send `RespondRequest { choice: "decline", insist_acknowledged: Some(true) }` and narrate that the user's choice was respected.

## Architectural Context

Follow [Product Spec §§2–4](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#2-what-the-user-sees-live-flow-narration) and [Architecture §4](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#4-narration-stop-intervene-and-insist-never-force-mechanics).

## Acceptance Criteria

1. **D13-3.AC1 · Every flow narrates start and steps (Row 47).** Starting any Full-mode flow emits `ORC.MESSAGE.APPENDED` (`kind: "brain.narration"`) at flow start, every step transition, wait, retry, and completion. Polling produces zero duplicate chat messages.
2. **D13-3.AC2 · Instant Stop at any step (Row 25).** Invoking Stop during an active shell check or provider turn terminates the local process/turn within 2 seconds, cancels the Elsa instance via `POST /v1/workflows/cancel`, posts a clean stop summary, and triggers zero restarts.
3. **D13-3.AC3 · Live Intervene redirects running flow.** Sending *"Skip step X"* or *"Change target branch to release/2.0"* mid-run calls `POST /v1/workflows/intervene`, updates the Elsa workflow's next directive, narrates the adjustment, and preserves completed work.
4. **D13-3.AC4 · Insist once, never force.** Declining an `insist` prompt triggers exactly one pushback explaining the risk; confirming the decline sends `insist_acknowledged: true`, records `insist.acknowledged`, and advances without looping or forcing.
5. **D13-3.AC5 · Plain-English copy compliance.** All narration messages pass Desktop's copy guard and contain zero raw `compiled_brief`, Elsa IDs, or secrets.

## Tests

- **Elsa tests:** `BrainCellInterveneTests` covering `Steer`, `SkipStep`, `Replan`, and `SwitchFlow` on both `WaitForDesktopStepActivity` and `WaitForHumanResponseActivity`; `BrainCellInsistTests` verifying `insist_acknowledged` transitions cleanly and records `insist.acknowledged`; narration presence check across all Desktop workflow states.
- **Desktop integration tests:**
  - End-to-end mock-Brain run asserting exact `ORC.MESSAGE.APPENDED` narration sequence across start → step 1 → retry → wait → complete with zero duplicate messages during wait polling.
  - Stop-during-long-running-command test asserting process kill < 2 s + `/v1/workflows/cancel` called + stop summary emitted.
  - Mid-run Intervene test asserting `/v1/workflows/intervene` called with scrubbed instruction and updated directive executed.
  - Insist-never-force test asserting 1st decline stays local with pushback prompt, 2nd decline sends `insist_acknowledged: true` and advances, and `max_pushbacks > 1` is rejected.

## Dependencies

- [D13-1](../story-D13-1/D13-1-protocol-v3-and-gateway-passthrough.md)
