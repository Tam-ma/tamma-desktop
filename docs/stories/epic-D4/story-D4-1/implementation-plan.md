# Implementation Plan — Story D4-1: Local Typed Work Documents Registry & Validators

## Scope & Deliverable

Deliver pure Rust document domain types and all 17 validators in `tamma-core`, a fail-loud registry with examples/contracts and SaaS fixture parity, plus `tamma-store` SQLite repositories for immutable document payloads, current projections, revision/parent links, DCB-backed state history, and bounded issue-lineage queries. Also deliver daemon/TypeScript contract exports needed by lifecycle, import, Orchestrator, and Desktop consumers. No producer workflow or acceptance routing is implemented here.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-1/D4-1-local-typed-work-documents-registry-and-validators.md` — acceptance criteria and 17-type invariant matrix.
- `docs/stories/epic-D4/README.md` — static vocabulary/dynamic composition and issue-anchor principles.
- `docs/architecture/SYSTEM-DESIGN.md` — `tamma-core`/`tamma-store` boundaries, DCB transactions, blob caps, and contract sharing.
- Companion repo `Tamma/docs/stories/epic-39/README.md` and Story 39-2/plan — envelope, registry, state/outcome and drift-test precedent.
- Companion repo `Tamma/apps/tamma-elsa/src/Tamma.Core/Documents/DocumentTypeKey.cs`, `DocumentEnvelope.cs`, `IDocumentType.cs`, `Types/*`, and Stories 41 document-type contracts — normative wire behavior.
- Companion repo Tamma Core document tests and Stories 44 `BacklogOrdering`/`SprintPlan` readers — valid domain fixtures and consumer expectations.
- Epic D2 event envelope, SQLite migration, content-addressed blob and pagination conventions.

## Design Decisions

- **D1 — One versioned contract package is the parity authority.** SaaS CI exports JSON Schema, canonical envelope/property fixtures, valid/invalid examples, expected stable violation codes, and a contract digest. Desktop checks that digest and runs the same fixtures; neither side copies expected JSON into ad hoc snapshots.
- **D2 — Rust vocabulary is static and fail loud.** `DocumentTypeKey` is a closed enum with explicit kebab-case strings. `DocumentTypeRegistry` indexes `&'static dyn DocumentType`; unknown/duplicate/unregistered cases are typed errors, not `None` or a generic Prose fallback.
- **D3 — Structural decoding and semantic validation are separate deterministic passes.** Serde/schema decoding reports malformed structure; semantic validators produce ordered `DocumentViolation { code, path, message }`. The lifecycle uses both but repair messages always use domain-phrased violations.
- **D4 — Domain envelopes are immutable values; SQL current projections are derived.** Payload and revision IDs never update in place. Lifecycle state changes are new envelope values/events and update the queryable current row in the same transaction. Superseding revisions create new document IDs.
- **D5 — Original timestamps and IDs survive import.** UUIDv7 generation applies to newly produced documents only. Imported envelopes retain source IDs/timestamps and gain separate import provenance, per D1-3.
- **D6 — Lineage uses indexed explicit links plus recursive queries.** `parent_document_id` and `supersedes_document_id` are indexed; Review subjects use a typed subject-reference index. A recursive CTE or bounded iterative query returns chains without an application-side unbounded fetch.
- **D7 — Prose audience is duplicated only as a coherent indexed projection.** Envelope audience is authoritative; payload audience must agree. Non-Prose audience follows SaaS nullability rules. No Markdown body structure beyond the contract is enforced.
- **D8 — Schema versions are explicit, not inferred from payload shape.** Decoding selects `(type, schemaVersion)`, supported additive unknown fields follow fixture policy, and unsupported versions fail with a typed upgrade/migration error.

## Implementation Steps

1. **Create the contract fixture channel.** Define/export the SaaS contract manifest and digest, all 17 JSON Schemas, envelope/name/null/timestamp/enum fixtures, valid/invalid examples and expected violation codes. Add a Desktop CI job that fails on unsupported digest/version drift.
2. **Implement core vocabulary and errors.** Add `DocumentTypeKey`, state/outcome enums, legal-transition data, wire parsers, typed errors, UUIDv7 helper, producer provenance, subject reference, and count/wire/state drift tests.
3. **Implement `DocumentEnvelope` and canonical JSON.** Add explicit serde field names, required anchors, optional audience/parent/supersedes, UTC millisecond handling, payload cloning/canonicalization, `create_draft`, `with_state`, `new_revision`, and unknown-field/version policies. Verify exact serialized property sets.
4. **Implement validator/registry primitives.** Add `DocumentType`, validation result/violation/example, deterministic contract renderer, workflow consumes/produces declaration, duplicate/unknown registry checks, and shared validators for IDs, scores, ordering, enums, references and DAG traversal.
5. **Implement the original ten types.** Port Findings, AmbiguityAssessment, Clarification, Decomposition, Plan, Design, Review, TriageDecision, Diagnosis, and TestSpec payload structs/schemas, semantic validators, examples and prompt contracts. Include blocking-Review clamp and dependency-cycle/reference tests.
6. **Implement the seven remaining types.** Port AcceptanceCriteria, BacklogOrdering, SprintPlan, TestPlan, ThreatModel, UxSpec, and Prose with all matrix rules and SaaS fixtures. Validate Prose audience coherence without imposing artificial Markdown sections.
7. **Complete registry drift/parity gates.** Require exactly 17 implementations, ≥2 examples each, deterministic rendering/violation ordering, all producer/consumer keys registered, all SaaS valid fixtures accepted and invalid fixtures returning matching codes. Add property/fuzz tests for cycle/reference/order invariants and parser robustness.
8. **Add SQLite document migrations.** Create current document projection, immutable payload/hash storage or blob references, parent/supersedes/subject links, source-import provenance, and indexes for issue/correlation/workflow/type/state/updated time. Include foreign-key and cascade rules that prohibit accidental history deletion.
9. **Implement transactional repository commands.** Persist envelope + payload + links + DCB event + projection atomically; enforce no in-place payload update, revision linkage, hash/collision checks, audience projection coherence, and idempotent command/source-ID behavior. Support daemon recovery/replay without revalidation side effects.
10. **Implement lineage query services.** Add bounded by-issue, by-ID, revision-chain, parent/child, Review-subject, workflow/correlation and imported-source queries with stable cursor sorting. Export Rust/JSON-RPC/TypeScript DTOs and blob descriptors for large bodies.
11. **Run standard verification and benchmarks.** Execute Rust fmt/clippy/tests, contract CI, SQLite restart/replay/concurrency tests, workspace typecheck/lint/build for generated TS contracts, and validation/lineage benchmarks. Inspect that no lifecycle/provider/UI behavior leaked into this story.

## Data/Schemas

```text
documents {
  document_id TEXT PRIMARY KEY,             -- UUIDv7 string / preserved import ID
  document_type TEXT NOT NULL,
  schema_version INTEGER NOT NULL,
  issue_id TEXT NOT NULL,
  correlation_id TEXT NOT NULL,
  workflow_id TEXT NULL,
  parent_document_id TEXT NULL REFERENCES documents,
  supersedes_document_id TEXT NULL REFERENCES documents,
  producer_role TEXT NOT NULL,
  producer_action TEXT NOT NULL,
  producer_workflow TEXT NOT NULL,
  state TEXT NOT NULL,
  audience TEXT NULL,
  payload_sha256 BLOB NOT NULL,
  payload_json TEXT NULL,                   -- bounded canonical JSON, or blob ref
  payload_blob_sha256 BLOB NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  import_source_id TEXT NULL,
  CHECK ((payload_json IS NOT NULL) != (payload_blob_sha256 IS NOT NULL))
}

document_subjects {
  review_document_id TEXT REFERENCES documents,
  subject_kind TEXT, subject_id TEXT, subject_revision TEXT NULL,
  PRIMARY KEY(review_document_id, subject_kind, subject_id)
}
```

Indexes cover `(issue_id, created_at, document_id)`, `(workflow_id, created_at)`, `(supersedes_document_id)`, `(parent_document_id)`, `(document_type, state)`, and `(subject_kind, subject_id)`. DCB events carry envelope/state history and mirror `issueId`, `workflowId`, `repoId`, and `providerInstanceId` tags where applicable. No secrets or tenant control-plane columns are added to document JSON.

## Events

- `DOCUMENT.RECORDED.SUCCESS` — new immutable document/revision persistence, envelope identity/type/lineage/hash; payload is referenced, not duplicated into tags.
- `DOCUMENT.RECORDED.FAILED` — typed validation/persistence category and safe identifiers; validation details may be bounded structured data.
- `DOCUMENT.STATE_CHANGED.SUCCESS` — storage representation of a legal state transition when invoked outside D4-2; D4-2 remains the normal producer of semantic `DOCUMENT.PRODUCED|VALIDATED|REVIEWED|ACCEPTED|REJECTED|ESCALATED` events.
- Query APIs emit no per-read DCB events. Metrics may count duration/rows without storing document bodies in logs.
- Contract fixture generation emits no runtime events.

## TDD Test Plan

- **Vocabulary drift** — exactly 17 exact wire strings, case-sensitive parse/round-trip, duplicate/unknown/unregistered failures, exact state/outcome sets and every legal/illegal transition.
- **Envelope golden tests** — exact property names/order where canonicalization requires it, UUIDv7/UTC milliseconds, missing required anchors/type, unknown additive fields, unsupported version, audience coherence, immutability and revision links.
- **Per-type table-driven tests** — at least one valid/invalid example for every type and one focused test per matrix invariant, including dangling/self/cyclic dependencies, score bounds, blocking Review, unresolved Clarification, missing test/acceptance coverage, total backlog order, sprint capacity, threat mitigation, UX reachability/accessibility, and Prose freedom.
- **Cross-repo fixture parity** — all SaaS valid/invalid fixtures and expected codes, enum/null/optional/timestamp/property behavior, deterministic contract rendering, and deliberate mismatch failure. Run on both SaaS exporter and Desktop consumer CI.
- **Validator properties/fuzz** — arbitrary DAGs/cycles, duplicate IDs/ranks, NaN/out-of-range numbers, deep/wide payloads, malformed UTF-8/JSON, stable violation ordering, no panic, and bounded resource behavior.
- **Store transaction tests** — event+document+links+projection atomicity, rollback at each failure point, duplicate command/source ID, payload hash collision/mismatch, illegal in-place mutation, revision and audience coherence, and daemon-only write ownership.
- **Lineage integration** — issue with multiple types/revisions/parents/Reviews, exact ordering/pagination, dangling/cycle handling, imported original IDs, large blob payload, empty unknown issue, and restart/replay equivalence.
- **Concurrency/recovery** — concurrent new revisions and state transitions resolve by ID/generation; WAL crash recovery yields one logical document history and no duplicate target sequence.
- **Performance** — benchmark all validators and representative 10k-document issue/project lineage datasets with bounded query pages and memory; enforce agreed regression thresholds.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — exact 17-key registry | Steps 2, 7 | Count/wire/unknown/duplicate drift tests |
| 2 — immutable compatible envelope | Step 3 | Golden serialization/state/revision tests |
| 3 — all deterministic validators | Steps 4–6 | Per-type invariant and determinism tests |
| 4 — SaaS wire parity | Steps 1, 7 | Cross-repository schema/fixture/digest CI |
| 5 — examples/contracts/drift | Steps 4–7 | Registry example/render/graph gates |
| 6 — transactional daemon persistence | Steps 8–9 | Atomicity/rollback/hash/restart tests |
| 7 — issue/revision lineage | Step 10 | Query/pagination/imported-lineage integration |
| 8 — closed states/outcomes | Step 2 | Exhaustive transition/outcome tests |
| 9 — local-only anchors, no code type | Steps 2, 6, 8 | Envelope/registry shape and scratch-anchor tests |
| 10 — quality/performance | Steps 7, 11 | Rust/workspace checks, fuzz, replay and benchmarks |

## Risks & Mitigations

- **The SaaS contract changes while Rust types are being ported.** Mitigation: versioned digest/fixtures and two-sided CI; fail loudly and update consciously rather than accepting a renamed field silently.
- **A validator is consistent but semantically wrong.** Mitigation: port domain examples/consumer readers and require human review of the matrix, especially Review blocking, tracker ordering, sprint capacity, threat and UX rules.
- **Current SQL projection is mistaken for mutable domain history.** Mitigation: DCB event transaction and immutability constraints/tests; replay equivalence after restart.
- **Recursive lineage becomes cyclic or unbounded.** Mitigation: foreign keys plus cycle validation, depth/page bounds, deterministic cursor ordering, and hostile graph tests.
- **Prose becomes over-validated.** Mitigation: only closed kind/audience, nonempty UTF-8 Markdown and envelope coherence; valid free-form fixture examples guard against template creep.
- **Canonicalization changes hashes across platforms.** Mitigation: explicit UTF-8/JSON canonical form, shared golden hashes, no platform-native timestamps or float formatting, and cross-OS fixture CI.
- **Large payloads stall IPC/SQLite.** Mitigation: bounded inline threshold, content-addressed blobs, streaming descriptors, pagination, and representative benchmarks.
