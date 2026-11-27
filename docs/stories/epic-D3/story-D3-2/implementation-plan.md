# Implementation Plan — Story D3-2: Subscription CLI and ACP Driver Adapters

## Scope & Deliverable

Implement the provider adapter abstraction and versioned structured runtime adapters for all listed subscription and API families. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D3-2](./D3-2-subscription-cli-and-acp-driver-adapters.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Multi-account providers and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [t3code provider constraints](../../../../../t3code/docs/internals/providers.md)

## Design Decisions

- **D1 — Capabilities are per instance and installed runtime.** Discover using structured negotiation or a pinned version table with a reason. Unsupported operations fail before effects.
- **D2 — Keep native ownership behind the adapter.** Native session IDs and interactive option IDs stay opaque. Instance-scoped supervisors manage helper tools and async response mechanisms.
- **D3 — Normalize outcomes with uncertainty.** Return quota, auth, transient, denied, cancelled, unsupported and unknown-outcome categories. Error text never drives UI routing or contains secrets.

## Implementation Steps

1. **Create `crates/tamma-providers/src/adapter.rs`** (AC1). Define typed trait, capability snapshot and normalized failure set. Wrap all operations in generation-scoped cancellation/deadlines and enforce approvals, bounded reads and backpressure.

2. **Add `drivers/{claude,codex,antigravity}.rs` and SDK bridge bindings** (AC2). Use the documented structured CLI/SDK or app-server adapter for the pinned version. Preserve Codex async-question message semantics and distinguish Antigravity's workspace history from native conversation rollback.

3. **Add `drivers/acp.rs` and registry resolver** (AC3). Validate registry manifest, artifact identity and entrypoint before acquiring a lease. Use bounded stdio request correlation and negotiate protocol, model and input capabilities.

4. **Add `drivers/{opencode,cursor,gemini,pi}.rs`** (AC4). Use supported structured interfaces, scope server/MCP registrations to instance or thread as needed, preserve native Pi session IDs and disable unsupported operations. Avoid progress-string parsing for domain decisions.

5. **Add `drivers/{api,ollama}.rs` and compatible endpoint bindings** (AC5). Resolve explicit endpoint/account key scope, use cancellable bounded typed HTTP streams, and separate reported usage from unknown and estimates. Use portable canonical input if native threads are absent.

6. **Wire `health.rs` and request response normalization** (AC6). Use bounded version/init probes and explicit unsupported results. Leave OAuth and authenticated catalog refresh in explicit commands. Preserve native request and option IDs across normalization.

## Data & Schemas

`ProviderAdapter` async methods cover quiet `health`, `capabilities`, explicit setup and catalog, `start/resume`, `send/steer/cancel`, typed `respond`, `probeUsage`, and optional fork/rollback. `ProviderRunContext` carries instance, run, attempt fence, canonical workspace, pinned model, and authorization. `NativeProviderEvent` envelopes carry sequence, stable provider item IDs and normalized payloads. Qualify quota failures by window/model and add accounting usage IDs where available.

## Events

Emit `PROVIDER_RUN.START.SUCCEEDED/FAILED` and `PROVIDER_RUN.FINISH.SUCCEEDED/FAILED/CANCELLED/UNCERTAIN`. Persist approval/question requests and normalized outcomes through the command writer. High-volume token deltas and quiet health logs stay bounded outside the durable event stream.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`adapter_conformance` (AC1).** Drive scripted implementations through workflow admission and verify ordered output, precise quota/error classification, capability denial before I/O and cancellation.
- **`primary_cli_driver_matrix` (AC2).** Replay version fixtures and run vendor-smoke harnesses when available. Verify a Codex question after session exit and an unsupported Antigravity rollback without mutation.
- **`acp_registry_kimi_glm_matrix` (AC3).** Exercise scripted Kimi/GLM sessions, optional method rejection, malformed responses and integrity mismatch.
- **`additional_cli_driver_matrix` (AC4).** Run protocol fixtures with settings and permission IDs. Demonstrate OpenCode helper isolation and Pi resume where supported.
- **`api_and_local_fake_server` (AC5).** Use local fake endpoints to exercise streaming, auth binding, timeouts, absent usage, partial completion and quota errors.
- **`quiet_health_and_response_scope` (AC6).** Assert side-effect counters remain zero on probes and that each supported response mode reaches its intended native operation exactly once.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Unified adapter and stream semantics | 1 | `adapter_conformance` |
| 2 — Claude Code, Codex and Antigravity | 2 | `primary_cli_driver_matrix` |
| 3 — ACP registry | 3 | `acp_registry_kimi_glm_matrix` |
| 4 — Additional local CLI drivers | 4 | `additional_cli_driver_matrix` |
| 5 — API/BYOK and local inference | 5 | `api_and_local_fake_server` |
| 6 — Quiet health and setup | 6 | `quiet_health_and_response_scope` |

## Dependencies & Sequencing

- [D3-1](../story-D3-1/D3-1-multi-account-provider-instance-registry-and-isolation.md) — Instance credentials, environment context and binary leases
- [D2-5](../../epic-D2/story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) — Private worker protocol for SDK-backed adapters

Pin trait and conformance suite with two scripted adapters. Implement protocol families as isolated modules, then run the whole matrix through daemon admission.

## Risks & Mitigations

- A version update can break protocol fields or capabilities. Keep version boundaries explicit, reject unsupported versions early, and test response fixtures per supported capability.
- Some CLI actions invoke hooks, MCP tools or browser auth. Keep those outside health checks and establish per-driver governance enforcement before exposing a capability.
