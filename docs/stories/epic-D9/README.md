# Epic D9: Thread/Sub-Thread Orchestrator Tree & Full Local Tamma Config Studio

Status: in-planning

## Overview

The resident orchestrator (`orc`) runs a durable thread tree in `tammad`. It delegates across every configured provider account subject to admission policy, and the local catalog resolves Tamma roles, prompts, document templates, workflows and governance for each project. Desktop and CLI share that catalog and the live thread projection. [Product specification](../../spec/PRODUCT-SPEC.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Thread and config architecture](../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md) · [Sprint status](../../sprint-status.yaml)

## Design Principles

- Apply ADR-D7 with zero CI-runner dispatch. Launch agent turns locally in daemon-managed workspaces through CLI/ACP/BYOK adapters, with isolated Git worktrees for parallel writers. Remote CI remains post-push PR validation.
- Commit tree changes before side effects. Wake parents from durable child notices. Preserve provider-native continuity through D3 coverage and authorized portable handoffs.
- Resolve built-in, global, repository and local/runtime layers in order with provenance. Preserve pinned workflow versions and enforce live governance floors at effect admission.

## Scope & Release Demonstration

Import a signed legacy bundle and inspect a role, prompt override, typed template and workflow through CLI and Studio. Launch the resulting YAML workflow locally and let `orc` delegate a worktree child and a panel across distinct model families. Steer and queue child work, force a quota failover and inspect the handoff. Restart while the parent waits, then verify the same pending approval and the next child wakeup. Merge a child's typed outputs back and cancel a remaining branch, preserving dirty edits. Record the local launch evidence, replay equivalence, resolved provenance and zero agent CI dispatch.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D9-1 | [Thread/Sub-Thread Tree Runtime and Context Transfer](./story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md) | [Implementation plan](./story-D9-1/implementation-plan.md) | P0 | drafted | 8–11 days |
| D9-2 | [Orchestrator Multi-Provider Delegation and Panels](./story-D9-2/D9-2-orchestrator-multi-provider-delegation-and-panels.md) | [Implementation plan](./story-D9-2/implementation-plan.md) | P0 | drafted | 8–11 days |
| D9-3 | [Layered Tamma Config, Agents, Templates, and Workflows](./story-D9-3/D9-3-layered-tamma-config-agents-templates-and-workflows.md) | [Implementation plan](./story-D9-3/implementation-plan.md) | P0 | drafted | 12–16 days |
| D9-4 | [Thread Tree Inspector, Provider Matrix, and Config Studio](./story-D9-4/D9-4-thread-tree-inspector-provider-matrix-and-config-studio.md) | [Implementation plan](./story-D9-4/implementation-plan.md) | P1 | drafted | 10–14 days |

## Dependencies & Sequencing

- D1 supplies signed state import. D2 supplies SQLite durability, IPC, local Git and process supervision. D3 supplies registry identity, capability and quota observations, admission, failover and native coverage.
- D4 supplies the 17 document contracts, DocumentLifecycle, scheduler, Action Catalog and the resident orchestrator. D8 supplies worktree handoff and PR/CI integration.
- Land D9-1 before D9-2 admission and review panels. Settle D9-2's role-chain interface with D9-3 as the catalog is migrated. D9-4 integrates those APIs into the existing D5/D6 surfaces and CLI, with D7 receiving existing authorized workflow and decision projections.
