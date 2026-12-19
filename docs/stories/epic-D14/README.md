# Epic D14: Full Mode Brain-Driven Flows

**Status:** ready for implementation (Owner choices #1 and #2 decided in Lawh on 2026-12-17; D13 is owned by PR #855)  
**Owner:** orchestration (`tamma-brain-client`, `tammad`, `tamma-workflows`, `tamma-decide`, `apps/desktop`, `tamma-brain-protocol`, `tamma-brain-core`, `tamma-brain-server`, `Tamma.ElsaServer`)  
**Companion docs:** [Product Specification](../../spec/FULL-MODE-BRAIN-DRIVEN.md) · [Architecture](../../architecture/FULL-MODE-BRAIN-DRIVEN.md) · [Repo Hygiene Contract](../../spec/REPO-HYGIENE-CONTRACT.md)

---

## 1. Overview

In Full mode (`Engine::Full`), all workflow control moves to Brain (Elsa Desktop cells via the TammaBrain gateway). Desktop becomes a fact-measuring, directive-executing, chat-narrating runtime that enforces execution-safety limits (sandbox confinement, secret-push refusal) and reports refusals as structured receipt facts—with zero hardcoded flow decisions, triggers, schedules, recovery loops, or `always_escalate` test-command traps.

This epic addresses all **49 findings** from `.claude/scratch/full-mode/hardcoded-audit-2026-12-17.md` (**46 `moved`**, **3 `kept-as-fact`**, **0 `needs-owner-decision`**) and implements the four owner rules decided on 2026-12-17:
1. Nothing about the flow is hardcoded in Desktop in Full mode (including recovery, workflow retries, completion/delivery verdicts, and ask-or-run per step—Desktop reports `autonomy_dial` with zero local dial check/floor).
2. Adding a project triggers the Orchestrator, which runs Brain's branching `new-project` workflow (`repo-hygiene` is a step inside it; no weekly cron schedule—ongoing hygiene is triggered by Brain on `repo_pulled` when new commits arrive from a pull or while the app was closed).
3. The Orchestrator narrates every flow in chat (start + each step using the canonical chat envelope), with **Stop**, mid-run **Intervene**, Brain-driven **Insist, never force**, and durable recording + follow-up (never auto-resume) for stopped, cancelled, or skipped work.
4. Test-command selection (ask only when missing, ambiguous, or pin broken) is separated from `test.run` (level 30) authorization inside verified confinement, with `always_escalate: true` removed.

Activation is gated behind the `capabilities::FULL_V3` flag (`BrainCellOptions.EnableFullV3` server-side) until both the Desktop executor and Elsa policies pass the end-to-end 3-repo integration test.

---

## 2. Build Order & Story Index

```mermaid
flowchart LR
    D14_1["D14-1: Protocol v3 Plumbing & Gateway"] --> D14_2["D14-2: Brain Flow Routing & Unified Work"]
    D14_1 --> D14_3["D14-3: Narration, Stop, Intervene & Events"]
    D14_2 --> D14_4["D14-4: Test-Command Selection, Level 30 & Preflight"]
    D14_3 --> D14_4
    D14_3 --> D14_5["D14-5: Brain new-project, Pull Hygiene & Triggers"]
    D14_4 --> D14_5
    D14_2 --> D14_6["D14-6: Typed Steps, Facts & Brain Verdicts"]
    D14_4 --> D14_6
    D14_5 --> D14_7["D14-7: Retries, Timeouts, Concurrency, Ask-or-Run & 3-Repo E2E"]
    D14_6 --> D14_7
```

| Story | Title | Audit Rows Covered | Repos Touched | Priority | Status | Est. Effort |
|---|---|---|---|---|---|---|
| **D14-1** | [Protocol v3 Plumbing, Token Claims & Gateway Mapping](story-D14-1/D14-1-protocol-v3-and-gateway-passthrough.md) | Foundation (all) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–7 days |
| **D14-2** | [Brain Flow Routing & Unified Work Lifecycle](story-D14-2/D14-2-brain-flow-routing-and-unified-lifecycle.md) | 1, 2, 3, 4, 18, 20, 48, 49 | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–8 days |
| **D14-3** | [Orchestrator Narration, Stop, Intervene, Insist & Interruption Events](story-D14-3/D14-3-orchestrator-narration-stop-intervene-and-insist.md) | 25, 47 (+ Rule 3) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 6–9 days |
| **D14-4** | [Test-Command Selection, Level-30 Confinement & Preflight Gates](story-D14-4/D14-4-test-command-action-levels-and-preflight-gates.md) | 5, 6, 7, 8, 9, 17, 19, 37, 40, 41 (+ Rule 4) | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–7 days |
| **D14-5** | [Brain `new-project` Workflow, Pull-Triggered Hygiene & Trigger API](story-D14-5/D14-5-brain-driven-new-project-flow-and-triggers.md) | 21, 22, 23, 43 (+ Rule 2) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 6–9 days |
| **D14-6** | [Typed Step Execution, Fact Receipts & Brain Completion/Delivery Verdicts](story-D14-6/D14-6-typed-step-execution-checks-and-delivery-facts.md) | 10, 11, 12, 13, 14, 32, 33, 34, 35, 36, 39, 42, 44, 46 | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 7–10 days |
| **D14-7** | [Brain-Driven Retries, Timeouts, Concurrency, Ask-or-Run & 3-Repo E2E](story-D14-7/D14-7-brain-driven-retries-timeouts-and-concurrency.md) | 15, 16, 24, 26, 27, 28, 29, 30, 31, 38, 45 | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 6–8 days |

---

## 3. Cross-Repo Verification Strategy

- **Wire, token & schema contract tests (`tamma-brain` + `tamma-desktop` + `Tamma.ElsaServer`):** Byte-for-byte JSON round-trips, `PLAINTEXT_VERSION_V5` (`FLAG_EXT_PROTOCOL_V3` + `FLAG_EXT_WAIT_ANSWER_STAYS_LOCAL`) persistence across waits and children + v1..v4 decode compat, `directive_hash` reconstruction, resolved `workflow_id` sealing, and negative privacy tests.
- **Pure policy unit tests (`Tamma.ElsaServer`):** Deterministic state-transition tests for `BrainCellProtocolVersion` across all policies, `DesktopWorkPolicy`, `DesktopNewProjectPolicy`, `BrainCellWorkflowRouter`, `BrainCellTriggerService` (pull-triggered `repo_pulled` relevance/coalescing/no-overlap + `desktop_queued_work` promotion), `RepoGitPolicy` `"proposal-changed"`, and fact-based gate/review/completion evaluators.
- **Desktop runtime & UI projection tests (`tammad` + `tamma-workflows` + `apps/desktop`):** Real execution-path `verify_gate` + `shell_gate` (`brain_exec.rs:2421`) + `check_pin::at_commit` test at dial 75 (plus dial 95 broken-pin/confinement refusal); `projection.ts` tests for narration envelope, `brainRunId` + `brainWaitId` linking, and multi-run targeting; interruption-event recording and never-auto-resume tests; `"proposal-changed"` fingerprint mismatch tests.
- **Real 3-repo integration test (D14-7):** Live Desktop `RemoteRunDriver` + `tamma-brain-server` + `Tamma.ElsaServer` Desktop cell executing: routed start (`auto`) → receipt → identical replay (cached 200) → conflicting receipt (409 `Conflict`) → `AwaitHuman` wait → stale cursor (uncached sequence below high-water mark → `StaleStep`) → `/v1/workflows/intervene` → completion.
- **Backward-compatibility tests:** Verify `Engine::Lite` and Local-only mode pass unchanged while `FULL_V3` is gated and after activation.

---

## 4. Owner Decisions (Lawh, 2026-12-17)

Both owner choices in [Architecture §7](../../architecture/FULL-MODE-BRAIN-DRIVEN.md#7-owner-decisions-lawh) are now decided (zero open choices remaining):
- **Choice #1 (Rows 15–16 — D14-4, D14-7):** **Brain decides ask-or-run per step.** Desktop reports `autonomy_dial` only; no local floor and no local dial check in Full mode.
- **Choice #2 (Row 22 — D14-5):** **"Smarter than weekly, on pull."** Remove weekly hygiene cron completely; ongoing `repo-hygiene` is triggered by Brain on fact-only `repo_pulled` triggers (live pulls by user/IDE/Tamma and offline pulls detected on project open).
