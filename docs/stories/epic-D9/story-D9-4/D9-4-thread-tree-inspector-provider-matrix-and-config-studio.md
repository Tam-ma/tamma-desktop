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

3. **Config Studio.** Visual and raw TOML/YAML views expose agents, prompts and document/forge templates, versioned workflow DAG, conventions, skills, MCP health, dial and governance. Layer diff and live validation reveal inherited, local and runtime values. Invalid or stale writes surface actionable differences.

4. **CLI parity.** `tamma threads [--tree]`, `agents list|edit`, `templates list|eject`, `workflows list|run` and `config show --resolved` use the same daemon data, validation and authorization. Workflow launch supports issue binding and config supports project selection.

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
