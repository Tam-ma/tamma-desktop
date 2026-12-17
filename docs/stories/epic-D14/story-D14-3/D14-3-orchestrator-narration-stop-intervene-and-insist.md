# Story D14-3: Orchestrator Narration, Stop, Intervene, Insist & Interruption Events

**Status:** drafted · **Priority:** P0 · **Audit Rows:** 25, 47 (+ Owner Rule 3) · **Est. Effort:** 6–9 days

## User Story

As a **Tamma user running any Full-mode flow**,  
I want the Orchestrator to narrate every flow and step in the project chat (linking wait answers and distinguishing concurrent runs), let me stop or intervene at any moment, let Brain explain and insist without ever forcing, and record stopped/cancelled/skipped work so Tamma asks later whether to continue or leave it without ever auto-resuming,  
So that I always know what is happening and stay in complete control of my workspace.

## Scope

### Brain / Elsa (`Tam-ma/tamma` — `apps/tamma-elsa`) & Gateway (`Tam-ma/tamma-brain`)
- **Narration generation (`BrainCellNarration` in `Tamma.ElsaServer`):**
  - Populate `NarrationCue { label, message, why, importance }` on every `StartRunResponse`, `StepDirective`, `AwaitHumanDirective`, `InterveneResponse`, and `RunSummary` across all Desktop root workflows.
  - Emit `RunEvent` records with `kind: "narration"`, `"intervention.applied"`, `"insist.acknowledged"`, `"run.interrupted"`, and `"step.skipped"`.
- **Mid-run intervention (`BrainCellBridgeService.InterveneAsync`):**
  - Handle `/internal/brain/v1/workflows/intervene` for running or paused root runs under `BrainCellInstanceLocks`.
  - Deliver `InterventionSignal` (`Steer | SkipStep | Replan | SwitchFlow`) into the Elsa workflow state, returning `InterveneResponse { decision, narration, remaining_stages }`.
- **Brain-driven insist-never-force:**
  - When a user declines an important wait (e.g., tracked/staged secret, skipped verification), Desktop forwards `RespondRequest { choice: "decline" }` directly to Brain.
  - Brain's Elsa policy decides whether to insist by sending a follow-up `Decision::AwaitHuman` with `insistence { level, why, risk_summary, is_follow_up: true }`; once the user confirms skip/decline, Brain records `insist.acknowledged` and advances—never forcing or looping.
- **Remaining stages on cancel, skip, and declined waits:**
  - Populate `remaining_stages: Vec<StageRef>` on `HaltReason(Cancelled)` (`/cancel`), `InterveneResponse` (`/intervene` with `SkipStep`), AND **`NextStepResponse`** (with `skipped_stage: Option<StageRef>`, returned by `/respond` when the user declines an optional or `insist` wait), plus closed `run.interrupted` / `step.skipped` `RunEvent`s.

### Desktop (`Tam-ma/tamma-desktop`)
- **Chat Envelope & Multi-Run Narration (`crates/tammad/src/brain_exec.rs`, `crates/tamma-workflows/src/orc.rs`, `engine.rs`, `apps/desktop/src/lib/stores/projection.ts` — Row 47):**
  - Replace hardcoded `note_cloud_waiting` text with `BrainNarrator` emitting `ORC.MESSAGE.APPENDED` with the full envelope required by `projection.ts:1378-1413`: `{ projectId, text, author: "orc", messageId, kind, runId, workflowId, stepSeq, stageLabel, importance }` and tags `projectId`, `orcId`, `runId`, `workflowId`.
  - Preserve `kind: "tamma_ai.waiting"` + `runId` + `waitId` on wait prompts, and extend `projection.ts:1399` (which currently keeps only `brainRunId`) to also preserve `brainWaitId` on the projected thread message row so inline answers bind directly to `(brainRunId, brainWaitId)`; use `kind: "brain.narration"` for non-wait transitions.
  - When ≥ 2 Full-mode runs are active on one project, prefix `[<flowLabel>]` on narration messages, bind inline wait replies directly to `(brainRunId, waitId)`, and disambiguate ambiguous chat Stop/Intervene commands by asking which active run the user meant.
- **Stop & Intervene (`BrainRunRegistry` in `tammad` — Row 25):**
  - Track active Full-mode runs per project with `CancellationToken` (wired to `AgentPidRegistry`), `workflow_id`, `flow_label`, and an intervention channel.
  - Stop immediately cancels `CancellationToken`, runs existing clean local process/turn teardown (no hardcoded wall-clock SLA), calls `POST /v1/workflows/cancel`, and narrates what finished vs. remained untouched.
  - Intervene classifies chat messages on projects with active runs into: Stop → cancel; wait answer → `/v1/workflows/respond`; steering/skip/replan → `/v1/workflows/intervene`; unrelated read-only question → answer without disturbing the run.
  - Desktop holds **no** local pushback counter for `insist` waits—every answer/decline goes to Brain.
- **Interruption & Skip Event Recording and Follow-Up (`crates/tamma-workflows/src/{events.rs, orc.rs, db}`):**
  - Whenever the user stops, cancels, or skips a flow or step, atomically emit `FLOW.INTERRUPTION.RECORDED` to the DCB outbox (`actor`, `action`, `scope`, `runId`, `workflowId`/`flowLabel`, `stageId`/`stepLabel`, `occurredAt`/`occurredAtMs`, optional `reason` omitted when absent—never JSON `null`, and `leftUndone { remainingStages, localState }`) and insert an `open` row in `flow_interruptions` in the same SQLite transaction.
  - At the next chat turn and before the next flow start for that project, the Orchestrator queries open `flow_interruptions` (respecting `last_prompted_at_ms` anti-nagging), asks the user whether to **continue** or **leave it**, and **never resumes automatically**.
  - Resolving emits `FLOW.INTERRUPTION.RESOLVED` (`continued` | `left_undone`) and updates `flow_interruptions.status` atomically.

## Architectural Context

Follow [Product Spec §§2–4](../../../spec/FULL-MODE-BRAIN-DRIVEN.md#2-what-the-user-sees-live-flow-narration) and [Architecture §4](../../../architecture/FULL-MODE-BRAIN-DRIVEN.md#4-narration-stop-intervene-insist-never-force-and-interruption-events).

## Acceptance Criteria

1. **D14-3.AC1 · Canonical chat narration & wait linking (Row 47).** Every Full-mode flow emits `ORC.MESSAGE.APPENDED` with `projectId`, `author: "orc"`, `text`, `messageId`, and `runId` at flow start, step transitions, waits (`kind: "tamma_ai.waiting"` preserving both `brainRunId` and `brainWaitId` in `projection.ts:1399`), retries, and completion; polling produces zero duplicate messages; all text passes copy-guard with zero raw `compiled_brief` or secrets.
2. **D14-3.AC2 · Multi-run targeting.** With 2 active Full-mode runs on one project, narration messages label each run, answering a wait card/inline prompt routes to that exact `(runId, waitId)`, and an ambiguous chat "stop" asks which run to stop instead of cancelling the wrong one.
3. **D14-3.AC3 · Clean Stop & mid-run Intervene (Row 25).** Stop cancels `CancellationToken`, tears down active local execution cleanly, calls `POST /v1/workflows/cancel`, narrates the stop summary, and never auto-restarts. Intervene forwards scrubbed instructions to `POST /v1/workflows/intervene`, updates the flow without discarding prior work, and narrates the change.
4. **D14-3.AC4 · Brain-driven Insist, never force.** Desktop forwards every wait decline directly to Brain with zero local pushback counter; Brain decides whether to send a follow-up `AwaitHuman` insistence prompt and advances cleanly (recording `insist.acknowledged`) once the user confirms skip—never forcing.
5. **D14-3.AC5 · Interruption & skip event recording.** Stopping, cancelling, or skipping any flow or step atomically appends `FLOW.INTERRUPTION.RECORDED` (DCB outbox) and inserts an `open` `flow_interruptions` row with actor, flow/step, timestamp, optional reason (no JSON `null`), and `leftUndone` (`remainingStages` + `localState`), while Brain records closed `run.interrupted` / `step.skipped` events.
6. **D14-3.AC6 · Follow-up without auto-resume.** On a later chat turn or next flow start, the Orchestrator surfaces open interruptions and asks Continue vs. Leave it. It never auto-resumes on restart, chat, or trigger. "Leave it" emits `FLOW.INTERRUPTION.RESOLVED { resolution: "left_undone" }` and stops prompting; "Continue" emits `FLOW.INTERRUPTION.RESOLVED { resolution: "continued" }` and explicitly resumes via Brain.

## Tests

- **Elsa tests:** `BrainCellInterveneTests` (`Steer`, `SkipStep`, `Replan`, `SwitchFlow`); `BrainCellInsistTests` verifying Brain sends follow-up `AwaitHuman` on first decline and advances with `insist.acknowledged` + `NextStepResponse.remaining_stages` / `skipped_stage` on confirmed skip; cancel/skip tests verifying `remaining_stages` and `run.interrupted`/`step.skipped` `RunEvent`s.
- **Desktop UI & projection tests (`apps/desktop/src/lib/stores/projection.ts`):** Verify `brain.narration` renders in the right `projectId` thread with `author: "orc"`, `tamma_ai.waiting` preserves both `brainRunId` and `brainWaitId` (`projection.ts:1399`), and inline replies target the exact `(runId, waitId)` when 2 runs are active.
- **Desktop runtime integration tests:**
  - Mock-Brain narration sequence test (start → step → retry → wait → complete, zero duplicate poll notes).
  - Multi-run targeting test (2 concurrent runs on one project: explicit wait reply routes to run B; ambiguous chat "stop" asks for disambiguation).
  - Stop teardown + `/v1/workflows/cancel` + `FLOW.INTERRUPTION.RECORDED` test (with and without user reason).
  - Mid-run Intervene (`Steer` and `SkipStep`) test verifying scrubbed instruction, updated directive, and `scope: "step"` interruption event.
  - Follow-up & never-auto-resume test across daemon restart, next chat turn, and next flow start (asserting 0 automatic resume calls, Continue vs. Leave-it resolution, and anti-nagging within a session).
  - Brain-driven insist test asserting Desktop sends first decline straight to Brain, renders Brain's follow-up `AwaitHuman`, and advances on confirmed skip.

## Dependencies

- [D14-1](../story-D14-1/D14-1-protocol-v3-and-gateway-passthrough.md)
