# `@tamma/document-contracts`

Versioned wire contracts shared by `tammad` (Rust), the TammaDesktop clients (CLI, Desktop on Svelte 5, Mobile on Expo) and the `Tam-ma/tamma` SaaS. This package implements Story D2-5 (`versioned-schema-package`).

The zod definitions in `src/` are the source of truth. From them the package emits Draft 2020-12 JSON Schemas (`schemas/*.schema.json`) and ships a golden fixture corpus (`fixtures/`). Every consumer validates against the same corpus.

## Contents

| Contract | Schema file | Source |
|---|---|---|
| 17 Typed Work Document bodies | `findings`, `ambiguity-assessment`, `clarification`, `decomposition`, `plan`, `design`, `review`, `triage-decision`, `diagnosis`, `test-spec`, `acceptance-criteria`, `backlog-ordering`, `sprint-plan`, `test-plan`, `threat-model`, `ux-spec`, `prose` | `src/documents/bodies.ts` |
| Document envelope (lineage, provenance, `contentDigest`) | `document-envelope` | `src/documents/registry.ts` |
| DCB event envelope (`AGGREGATE.ACTION.STATUS`, `seq`, tags) | `event-envelope` | `src/event-envelope.ts` |
| `ContextHandoff`, `PROVIDER.QUOTA.RECOVERED` payload | `context-handoff`, `provider-quota-recovered` | `src/failover.ts` |
| `ServerProviderUsageLimits` (3-tier), Compatible Model Tiers | `server-provider-usage-limits`, `compatible-model-tiers` | `src/usage-limits.ts` |
| Action Catalog, Autonomy Dial (`70–100`) policy | `action-catalog`, `autonomy-policy` | `src/governance.ts` |
| IPC `daemon.hello` negotiation | `ipc-client-hello`, `ipc-server-hello` | `src/ipc.ts` |

## Wire conventions

- Object keys are camelCase. Enum values are the documented stable strings. Document type keys are kebab-case and byte-identical to SaaS `DocumentTypeKey`.
- Objects are closed (`additionalProperties: false`). The only exception is the event `payload`, which each event type's own payload schema closes.
- Timestamps are RFC 3339 UTC and must end in `Z`.
- `seq` is a positive signed 64-bit integer. It travels as a decimal string so JavaScript keeps full precision.
- `contentDigest` is `sha256:<hex>` over the RFC 8785 (JCS) canonical JSON of the document body.
- Regex patterns use only the subset that both ECMA-262 and the Rust `regex` crate support: no look-around and no back-references. A test enforces this.

## Two validation layers

1. **Shape**: types, enums, bounds and required fields. This layer is fully expressed in JSON Schema, so Rust (`serde` plus a JSON Schema validator), TypeScript and SaaS enforce it the same way.
2. **Deterministic semantics**: uniqueness, reference resolution, acyclic dependency graphs, rank order and cross-field invariants. JSON Schema cannot express these, so they live in zod `superRefine` blocks. Each failure has a stable code (for example `DECOMPOSITION.DEPENDENCY_CYCLE`), a JSON Pointer and a `repairable` flag. The Rust registry implements the same rules and must pass the same fixtures.

Some checks need reference sets from the caller: known review subjects, tasks, requirements and criteria. They run only when that set is passed to `validateDocumentBody` / `validateDocumentEnvelope`.

## Golden fixtures

```
fixtures/<contract>/valid/*.json     accepted by every consumer; parse round-trips unchanged
fixtures/<contract>/edge/*.json      boundary values (bounds, empty lists, max seq, RTL text, ...)
fixtures/<contract>/invalid/*.json   { layer: "shape" | "semantic", expect: { code, pointer }, input }
fixtures/ipc-negotiation/{compatible,incompatible-major,rejected}/*.json
                                     { server, clientHello, expected }
```

`invalid` fixtures marked `layer: "shape"` must be rejected by JSON Schema alone. Fixtures marked `layer: "semantic"` are valid in shape and must be rejected by the deterministic validator with the expected code at the expected pointer.

## Versioning and fail-closed negotiation

- **MAJOR**: any change that can make a previously valid payload invalid or change what it means. Peers reject a major mismatch during `daemon.hello`, before any request is routed or any effect runs.
- **MINOR**: additive changes (a new optional field or a new schema). Peers negotiate down to the lower minor.
- **PATCH**: documentation, fixture and validator fixes that leave the wire unchanged.

`negotiate()` reads `protocol.major` and `contracts.major` through a minimal probe that stays frozen across majors. A hello from a future major, carrying fields this version has never seen, therefore gets `IPC.PROTOCOL.MAJOR_MISMATCH` and not `MALFORMED`.

## Scripts

```sh
pnpm --filter @tamma/document-contracts test           # vitest: drift, determinism, corpus, IPC, governance
pnpm --filter @tamma/document-contracts typecheck
pnpm --filter @tamma/document-contracts schemas:emit   # regenerate schemas/ after editing src/
pnpm --filter @tamma/document-contracts schemas:check  # CI drift gate (exit 1 on stale/missing/orphaned)
pnpm --filter @tamma/document-contracts build
```
