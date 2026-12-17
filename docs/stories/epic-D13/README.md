# Epic D13: Full Mode Brain-Driven Flows

**Status:** drafted (pending Lawh approval on open owner decisions)  
**Owner:** orchestration (`tamma-brain-client`, `tammad`, `tamma-workflows`, `tamma-brain-protocol`, `tamma-brain-server`, `Tamma.ElsaServer`)  
**Companion docs:** [Product Specification](../../spec/FULL-MODE-BRAIN-DRIVEN.md) · [Architecture](../../architecture/FULL-MODE-BRAIN-DRIVEN.md) · [Repo Hygiene Contract](../../spec/REPO-HYGIENE-CONTRACT.md)

---

## 1. Overview

In Full mode (`Engine::Full`), all workflow control moves to Brain (Elsa cells via the TammaBrain gateway). Desktop becomes a fact-measuring, directive-executing, chat-narrating runtime with zero hardcoded flow decisions, triggers, schedules, or `always_escalate` test-command traps.

This epic addresses all **49 findings** from `.claude/scratch/full-mode/hardcoded-audit-2026-12-17.md` and implements the four owner rules decided on 2026-12-17:
1. Nothing about the flow is hardcoded in Desktop in Full mode.
2. Adding a project triggers the Orchestrator, which runs Brain's branching `new-project` workflow (`repo-hygiene` is a step inside it; no Desktop-hardcoded triggers or schedules).
3. The Orchestrator narrates every flow in chat (start + each step), with instant **Stop**, mid-run **Intervene**, and **Insist, never force** on important steps.
4. The test-command card removes `always_escalate: true` and follows Action Catalog levels (`test.run` is level 30 → auto-runs at default dial 75; asks only when missing, ambiguous, below dial, or pin changed).

---

## 2. Build Order & Story Index

Stories are ordered strictly by cross-repo dependency so protocol/gateway changes land first, followed by Brain/Elsa workflows and Desktop runtime migration, with zero breakage to Lite (`Engine::Lite`) or Local-only mode.

```mermaid
flowchart LR
    D13_1["D13-1: Protocol v3 & Gateway Passthrough"] --> D13_2["D13-2: Brain Flow Routing & Unified Lifecycle"]
    D13_1 --> D13_3["D13-3: Narration, Stop, Intervene & Insist"]
    D13_2 --> D13_4["D13-4: Action-Level Test Command & Preflight Gates"]
    D13_3 --> D13_4
    D13_3 --> D13_5["D13-5: Brain new-project Flow & Triggers"]
    D13_4 --> D13_5
    D13_2 --> D13_6["D13-6: Typed Steps, Facts & Delivery/Done Gates"]
    D13_4 --> D13_6
    D13_5 --> D13_7["D13-7: Retries, Timeouts, Concurrency & Autonomy"]
    D13_6 --> D13_7
```

| Story | Title | Audit Rows Covered | Repos Touched | Priority | Status | Est. Effort |
|---|---|---|---|---|---|---|
| **D13-1** | [Protocol v3 DTOs, Capability Negotiation & Gateway Passthrough](story-D13-1/D13-1-protocol-v3-and-gateway-passthrough.md) | Foundation (all) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 4–6 days |
| **D13-2** | [Brain Flow Routing & Unified Work Lifecycle](story-D13-2/D13-2-brain-flow-routing-and-unified-lifecycle.md) | 1, 2, 3, 4, 18, 20, 48, 49 | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–8 days |
| **D13-3** | [Orchestrator Chat Narration, Stop, Intervene & Insist-Never-Force](story-D13-3/D13-3-orchestrator-narration-stop-intervene-and-insist.md) | 25, 47 (+ Rule 3) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 6–9 days |
| **D13-4** | [Action-Level Test Command & Brain-Driven Pre-Flight Gates](story-D13-4/D13-4-test-command-action-levels-and-preflight-gates.md) | 5, 6, 7, 8, 9, 17, 19, 37, 40, 41 (+ Rule 4) | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–7 days |
| **D13-5** | [Brain `new-project` Workflow, Trigger API & Server-Owned Schedules](story-D13-5/D13-5-brain-driven-new-project-flow-and-triggers.md) | 21, 22, 23, 43 (+ Rule 2) | `tamma-brain`, `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 6–9 days |
| **D13-6** | [Typed Step Execution, Fact Receipts & Completion/Delivery Gates](story-D13-6/D13-6-typed-step-execution-checks-and-delivery-facts.md) | 10, 11, 12, 13, 14, 32, 33, 34, 35, 36, 39, 42, 44, 46 | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 7–10 days |
| **D13-7** | [Brain-Driven Retries, Timeouts, Concurrency & Autonomy Boundary](story-D13-7/D13-7-brain-driven-retries-timeouts-and-concurrency.md) | 15, 16, 24, 26, 27, 28, 29, 30, 31, 38, 45 | `tamma` (Elsa), `tamma-desktop` | P0 | drafted | 5–8 days |

---

## 3. Cross-Repo Verification Strategy

Every story must include automated tests across both Desktop and Brain/Elsa:
- **Wire & schema contract tests (`tamma-brain` + `tamma-desktop` + `Tamma.ElsaServer`):** Byte-for-byte JSON round-trip fixtures across Rust (`tamma-brain-protocol`, `tamma-brain-client`) and C# (`BrainCellWireFormatTests`), plus negative privacy tests verifying no file path, source snippet, command string, or secret can serialize onto the wire.
- **Pure policy unit tests (`Tamma.ElsaServer`):** Deterministic state-transition tests for `DesktopWorkPolicy`, `DesktopNewProjectPolicy`, `BrainCellWorkflowRouter`, `BrainCellTriggerService`, and fact-based gate/review/completion evaluators.
- **Desktop runtime integration tests (`tammad` + `tamma-workflows`):** Mock-Brain integration tests verifying narration events, immediate Stop teardown, mid-run Intervene, 1-pushback Insist-Never-Force, `test.run` level 30 at dial 75, and zero hardcoded flow branching in Full mode.
- **Backward-compatibility tests:** Verify `Engine::Lite` (free seats and paid-chosen Lite) and Local-only mode pass their existing test suites unchanged.

---

## 4. Open Owner Decisions Blocking Finalization

Stories **D13-5**, **D13-6**, and **D13-7** encode the recommended defaults from [Architecture §7](../../architecture/FULL-MODE-BRAIN-DRIVEN.md#7-open-owner-decisions-for-lawh-approval-before-code) and must be updated if the owner chooses a different option in Lawh:
- **Rows 15–16:** Local autonomy dial as the one agreed machine-safety exception vs Brain-sent ask-or-run per step (affects D13-7).
- **Rows 10–14:** Move completion/delivery verdicts to Brain with Desktop sending facts vs keep a local Desktop safety veto (affects D13-6).
- **Row 24:** Auto-restart cap on lost instances (affects D13-7).
- **Row 22:** Auto-enable weekly `repo-hygiene` schedule on Brain vs ask during `new-project` (affects D13-5).
