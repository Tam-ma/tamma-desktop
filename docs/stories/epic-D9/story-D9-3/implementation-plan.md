# Implementation Plan — Story D9-3: Layered Tamma Config, Agents, Templates, and Workflows

## Scope & Deliverable

D1 verifies and imports the signed single-user export. D3 owns provider identity and quotas. D4 owns document contracts, workflow re-entry and Action Catalog. D9 maps legacy assets into versioned definitions and supplies one daemon resolver for runtime, Desktop and CLI. Planned source locations are `crates/tamma-core/src/config/`, `crates/tamma-workflows/src/catalog.rs`, `crates/tammad/src/config_commands.rs`.

## Pre-Reading

- [Story D9-3](./D9-3-layered-tamma-config-agents-templates-and-workflows.md)
- [Master system design and ADR-D7](../../../architecture/SYSTEM-DESIGN.md#adr-d7-local-direct-execution-agent-runtime-replacing-saas-ci-runner-dispatch)
- [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Local event sourcing and workflow execution](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [Provider contracts and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- Use one daemon resolver across migration, validation, editing and workflow launch.
- Pin authored definitions for re-entry. Re-evaluate current governance and credential eligibility at dispatch.

## Implementation Steps

1. **Four-layer resolution** (AC1). config_four_layer_resolution

2. **Role and template parity** (AC2). catalog_role_template_parity

3. **Workflow compilation and re-entry** (AC3). workflow_catalog_reentry

4. **Conventions, skills and MCP** (AC4). local_context_mount_policy

5. **Lossless migration** (AC5). signed_export_catalog_roundtrip

### Source-to-local migration inventory

| Existing Tamma entity | Local destination and compatibility rule |
|---|---|
| [Shared config resolver](../../../../../Tamma/packages/shared/src/config/resolve-config.ts) and [agent normalizer](../../../../../Tamma/packages/shared/src/config/normalize-agents-config.ts) | Translate defaults, repository overrides and legacy agent/provider forms into `config.toml`, `providers.toml`, `chains.toml` and role TOMLs. Report legacy environment override mappings explicitly and keep credentials in the OS vault. |
| [Agent registry](../../../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/Agents/AgentRegistryService.cs) and [embedded prompt personas](../../../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Prompts) | Ship orchestrator, analyst, researcher, architect, planner, implementer, reviewer, tester, debugger and ux-designer, plus source roles/personas with durable IDs. Preserve legacy keys including `developer`, `senior_developer`, `product_owner`, `project_manager`, `scrum_master`, `tech_writer`, `devops`, `security` and `ux_designer`. Use explicit aliases where IDs differ and preserve role-specific actions. |
| [Prompt store](../../../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/PromptStore/PromptStoreService.cs) | Map baseline `_system.md`, per-action Markdown and imported overrides into `templates/prompts/<persona>/`. Preserve source revision and role/action lookup, with scoped overrides and dialect-specific render fixtures. |
| [Document type registry](../../../../../Tamma/apps/tamma-elsa/src/Tamma.Core/Documents/DocumentTypeKey.cs) and [Desktop document contracts](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md) | Use versioned `templates/documents/` keyed by canonical wire type. Import immutable revisions independently of editable templates. Place PR, commit, issue/story and Linear document templates under `templates/forge/`. |
| [TS workflow engine](../../../../../Tamma/packages/orchestrator/src/workflow-engine.ts), [Elsa mentorship definition](../../../../../Tamma/apps/tamma-elsa/workflows/autonomous-mentorship.json) and [Epic 38 mediation](../../../../../Tamma/docs/stories/epic-38/README.md) | Translate stage semantics and effect IDs into `workflows/*.yaml`, preserving workflow IDs and declaring resume mappings. Map agent-dispatch activities to local child turns and PR/CI activities to D8 connectors. Record unsupported legacy steps for explicit migration. |
| [Epic 44 work tracking](../../../../../Tamma/docs/stories/epic-44/README.md) | Keep project/work-item identities as typed workflow input references, with explicit source bindings in `connectors.toml`. Keep mutable work tracking and accepted planning outputs distinct from workflow definitions. |
| [Convention templates](../../../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/Conventions/ConventionTemplateService.cs) | Map convention keys/bodies to `conventions/`; index existing or imported skill metadata in `skills/` and bind allowed MCP servers through `mcp.toml`. |

## Data & Schemas

`ConfigSnapshot { project_id, generation, schema_version, digest, sources, asset_refs }`; `Source { layer, relative_path, pointer, digest }`; `Role { id, display_name, description, prompt_template, provider_chain, default_workspace_mode, allowed_tools, denied_tools, produces_documents, max_turns, max_concurrent_instances, mcp_mounts }`; `WorkflowDefinition { id, version, stages, typed_edges, gates }`. Store retained definition digests with run records and read live governance floors at effect admission.

## Events

Emit `CONFIG.SNAPSHOT.ACTIVATED`, `CONFIG.VALIDATION.FAILED`, `CONFIG.IMPORT.COMMITTED` and `WORKFLOW.DEFINITION.PINNED` with generation, hashes and diagnostic codes. Keep secret references, prompt content and full config material out of public events.

## TDD Test Plan

Write fixtures against the acceptance contract and exercise the normal daemon entry point alongside isolated reducers or adapters.

- **`Define typed merge rules: maps merge by stable identity and key, ordered chains/lists replace atomically, assets shadow by ID and version. Validate the full candidate before atomic replacement under expected generation and path digest; reconcile disk and activation on startup. Load `config.toml`, `providers.toml`, `chains.toml`, `governance.toml`, `connectors.toml`, `mcp.toml` and gitignored `local.toml`. Respect `TAMMA_HOME`, canonical repo roots and OS vault references.` (AC1).** Check distinct values at each layer, list replacement, provenance, cross-file references, stale save, parse errors, external edits, crash between save and activation and attempts to weaken floors.
- **`Build a versioned inventory from source and export with IDs, paths, hashes, dialect and migration disposition. Compile templates against declared variables, bounds and escaping; use deterministic render fixtures and validate typed outputs with D4. Bind role aliases explicitly and keep original persona keys. Preserve edits as overrides with source provenance.` (AC2).** Compare inventory to source/export, render role/action overrides and all 17 document fixtures, test missing variables, custom assets and unknown legacy entries without data loss.
- **`Compile typed DAG edges, role and template references, action IDs, bounded revision loops, bookmarks and durable resume keys. Translate legacy stages through explicit mappings, including Epic 38 mediation to daemon effects and tracker references from Epic 44. Persist pinned catalog and definition digests, stage-to-thread links and validated inputs. Use D4 re-entry and shared contracts. Authenticate gate responses across root chat, Task View, CLI inbox and mobile.` (AC3).** Run a local mixed-role workflow, crash during review and at accept, edit YAML and resume the pinned revision. Reject invalid graph/type edges, unresolved tracker refs and any remote agent dispatch effect.
- **`Index bounded skill metadata and resolve bodies/resources on authorized use. Canonicalize references under approved roots and handle repo trust before executing server commands or granting tools. Intersect role and governance policy with adapter capabilities; preserve denied tools and isolate server environment/credentials. Report mount health and optional incompatibility, and block runs missing required mounts.` (AC4).** Verify progressive loading, nested conventions, path escapes, untrusted repo server definitions, allow/deny conflicts and incompatible adapters without leaking secrets.
- **`Map and stage verified export entries, preserve original format for unmapped data with an actionable report, and require explicit resolution where conversion would change behavior. Use D1 import receipts and deterministic source IDs. Carry accepted document lineage, workflow generation and bookmarks forward through supported version mappings or suspend with a version diagnostic. Verify shared document/event/action contracts against pinned upstream fixtures.` (AC5).** Import legacy role/action overrides, convention files and interrupted workflow history into a nonempty home. Exercise collisions, bad signature, interrupted activation and repeat import. Compare IDs, hashes, rule resolution and re-entry.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Four-layer resolution | 1 | `Define typed merge rules: maps merge by stable identity and key, ordered chains/lists replace atomically, assets shadow by ID and version. Validate the full candidate before atomic replacement under expected generation and path digest; reconcile disk and activation on startup. Load `config.toml`, `providers.toml`, `chains.toml`, `governance.toml`, `connectors.toml`, `mcp.toml` and gitignored `local.toml`. Respect `TAMMA_HOME`, canonical repo roots and OS vault references.` |
| 2 — Role and template parity | 2 | `Build a versioned inventory from source and export with IDs, paths, hashes, dialect and migration disposition. Compile templates against declared variables, bounds and escaping; use deterministic render fixtures and validate typed outputs with D4. Bind role aliases explicitly and keep original persona keys. Preserve edits as overrides with source provenance.` |
| 3 — Workflow compilation and re-entry | 3 | `Compile typed DAG edges, role and template references, action IDs, bounded revision loops, bookmarks and durable resume keys. Translate legacy stages through explicit mappings, including Epic 38 mediation to daemon effects and tracker references from Epic 44. Persist pinned catalog and definition digests, stage-to-thread links and validated inputs. Use D4 re-entry and shared contracts. Authenticate gate responses across root chat, Task View, CLI inbox and mobile.` |
| 4 — Conventions, skills and MCP | 4 | `Index bounded skill metadata and resolve bodies/resources on authorized use. Canonicalize references under approved roots and handle repo trust before executing server commands or granting tools. Intersect role and governance policy with adapter capabilities; preserve denied tools and isolate server environment/credentials. Report mount health and optional incompatibility, and block runs missing required mounts.` |
| 5 — Lossless migration | 5 | `Map and stage verified export entries, preserve original format for unmapped data with an actionable report, and require explicit resolution where conversion would change behavior. Use D1 import receipts and deterministic source IDs. Carry accepted document lineage, workflow generation and bookmarks forward through supported version mappings or suspend with a version diagnostic. Verify shared document/event/action contracts against pinned upstream fixtures.` |

## Dependencies & Sequencing

- [D1-3 signed importer](../../epic-D1/story-D1-3/D1-3-legacy-tamma-single-user-state-importer.md)
- [D4 document and workflow contracts](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [D9-1 local execution](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D9-2 role-chain delegation](../story-D9-2/D9-2-orchestrator-multi-provider-delegation-and-panels.md)

Settle D9-2 role and chain contracts before compiling the full catalog. Keep D1 import verification and D4 resume ownership at their existing boundaries.

## Risks & Mitigations

- An older export may reference unsupported runtime state. Preserve its source and expose a version mismatch with the exact blocked stage.
- Repository overrides can mount executables or override render inputs. Gate trust in the daemon and validate canonical paths and tool permissions.
