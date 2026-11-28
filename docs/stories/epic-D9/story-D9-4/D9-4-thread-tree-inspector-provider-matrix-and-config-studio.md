# Story D9-4: Thread Tree Inspector, Provider Matrix, and Config Studio

Status: drafted

## User Story

As a **developer supervising a local workflow**,  
I want to inspect thread activity and edit configuration through Desktop or CLI,  
So that I can diagnose routing and safely change what subsequent runs use.

## Priority

P1 — Desktop and CLI supervision

## Scope

Live tree inspector, Provider matrix, Config Studio, CLI parity.

## Architectural Context

D5 supplies desktop workspace and lazy streams, D6 supplies quota and approval UX, and D7 supplies remote projections. D9-4 uses D9-1 through D9-3 daemon contracts from both clients. [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)

## Acceptance Criteria

1. **Live tree inspector.** An expandable tree in Inbox and Timeline preserves parent workflow context. Each row shows state, provider/account, model, branch, elapsed time and quota. Selection opens lazy transcript, turn diff, PTY and typed documents; failover and pending approvals are visible.

2. **Provider matrix.** Composer and `orc` inspector show all configured accounts with availability, remaining session/weekly quota and freshness. Users toggle project delegation eligibility, edit ordered chains and reassign a thread through policy.

3. **Config Studio (extensive power, effortless visual UX).** Visual-first cards, drag-and-drop Compatible Model Tier & per-task priority chain builders, role allow/deny chips, sliders, and quick presets (`Balanced Solo`, `Multi-Sub Optimizer`, `Strict Supervised`, `Full Auto`) expose every setting — agents, prompts and document/forge templates, versioned workflow DAG, conventions, skills, MCP health, dial, switching policies, and governance — with **zero TOML/YAML syntax required** in Simple Mode, plus 1-click two-way sync to raw TOML/YAML + layer diff (`Built-in` vs `~/.tamma/` vs `.tamma/` vs runtime) and instant inline schema validation in Power Mode. Invalid or stale writes surface actionable differences.

4. **CLI parity.** `tamma threads [--tree]`, `agents list|edit`, `templates list|eject`, `workflows list|run` and `config show --resolved` use the same daemon data, validation and authorization. Workflow launch supports issue binding and config supports project selection.

5. **Batteries-included smart defaults, routing simulator, one-click reset, and conversational config via `orc`.** TammaDesktop ships **full of helpful, opinionated out-of-the-box defaults** (pre-tuned prompts & tool policies for all built-in agent roles, all 17 typed document & forge templates, ready-to-run workflow catalog, auto-populated Compatible Model Tiers from locally discovered providers/subscriptions, safe Autonomy Dial & Action Catalog floors, and `auto_within_tier` + `auto_return_on_recovery` switching defaults) so a new user is productive in <60 seconds without editing a single config file. Config Studio also includes a live **"Simulate Routing"** dry-run panel (previewing exact failover chain & switch-back behavior for any task/role if a primary hits 100% quota), one-click **Reset to Default / Undo** per setting or section, and **Conversational Config via `orc`** (users can state preferences in natural language such as *"use astra 6.2 instead of sol and never assign coding to glm"* and `orc` proposes an audited config diff card for 1-click Apply).

## Technical Notes

Keep D2 IPC authorization and cursor semantics common between Tauri and CLI. Reuse D5/D6 workspace and provider controls. [Implementation plan](./implementation-plan.md)

## Dependencies

- [D9-1 thread runtime](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D9-2 capabilities and delegation](../story-D9-2/D9-2-orchestrator-multi-provider-delegation-and-panels.md)
- [D9-3 config resolver](../story-D9-3/D9-3-layered-tamma-config-agents-templates-and-workflows.md)
- [Desktop workspace design](../../../design/DESKTOP-UI-UX-DESIGN.md)
- [CLI design](../../../design/CLI-MODE-AND-HANDOFF-DESIGN.md)

## Estimated Effort

10–14 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
