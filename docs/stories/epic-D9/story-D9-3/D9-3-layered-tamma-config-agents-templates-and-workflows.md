# Story D9-3: Layered Tamma Config, Agents, Templates, and Workflows

Status: drafted

## User Story

As a **Tamma operator migrating local and repository settings**,  
I want to resolve and version the full agent, template and workflow catalog,  
So that existing behavior and authored assets carry forward into local execution.

## Priority

P0 — Required for the local orchestration runtime

## Scope

Four-layer resolution, Role and template parity, Workflow compilation and re-entry, Conventions, skills and MCP, Lossless migration.

## Architectural Context

D1 verifies and imports the signed single-user export. D3 owns provider identity and quotas. D4 owns document contracts, workflow re-entry and Action Catalog. D9 maps legacy assets into versioned definitions and supplies one daemon resolver for runtime, Desktop and CLI. [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)

## Acceptance Criteria

1. **Four-layer resolution.** Built-in → global `~/.tamma/` → repository `<repo>/.tamma/` → local/runtime resolves deterministically with per-key provenance. Invalid saves leave the last valid revision active. Runtime overrides outrank `local.toml` within layer four. Governance floors and credential scope apply at every layer.

2. **Role and template parity.** All default Tamma role definitions and custom roles resolve from `agents/<role>.toml`. Preserve role/persona IDs and prompt action keys. Ship role/task prompts, review and ContextHandoff assets, forge templates and a renderable template for each of D4's 17 canonical document types.

3. **Workflow compilation and re-entry.** Local YAML definitions include `adl-full`, `feature-epic`, `bugfix-fast`, `pr-review-and-ci-fix`, `security-audit` and custom workflows. A run pins resolved definitions, creates one `orc` root, and routes producer/reviewer stages to local threads with durable approvals and deterministic validation.

4. **Conventions, skills and MCP.** Resolve checked-in conventions, `AGENTS.md`/`CLAUDE.md` adapters, progressive `SKILL.md` bundles and global/per-role MCP mounts including `tamma-mcp`. Discovery is lightweight and execution respects project trust, action policy and provider capability.

5. **Lossless migration.** D1-3's signed `tamma-local-export-v1.tar.gz` seeds the new catalogs while retaining overrides, chains, dial, governance, conventions, workflow state and typed document history. Repeated import is idempotent and collisions are reported before activation.

## Technical Notes

Keep configuration origins, runtime state and accepted document lineage independently versioned. The implementation plan includes the upstream migration inventory. [Implementation plan](./implementation-plan.md)

## Dependencies

- [D1-3 signed importer](../../epic-D1/story-D1-3/D1-3-legacy-tamma-single-user-state-importer.md)
- [D4 document and workflow contracts](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [D9-1 local execution](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D9-2 role-chain delegation](../story-D9-2/D9-2-orchestrator-multi-provider-delegation-and-panels.md)

## Estimated Effort

12–16 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
