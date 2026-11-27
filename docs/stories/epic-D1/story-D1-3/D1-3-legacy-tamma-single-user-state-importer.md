# Story D1-3: Legacy Tamma Single-User State Importer

Status: drafted

## User Story

As a **developer moving my existing single-user Tamma history to TammaDesktop**,
I want to import the signed `tamma-local-export-v1.tar.gz` produced by Tamma Story 47-2 into `~/.tamma/tamma.db` idempotently, with integrity verification and guided OS-keychain re-authentication,
So that my events, typed documents, issue lineage, conventions, workflows, budgets, prompt overrides, and action policies survive the product split without duplicate history or insecure secret migration.

## Priority

P0 — The SaaS single-user removal window cannot safely close until local users have a verified migration path. Silent data loss, duplicate autonomous runs, or importing credentials into SQLite would block release.

## Scope

- Add a local import command and daemon RPC for the Story 47-2 archive format.
- Verify archive structure, signature, manifest, component checksums, schema versions, entity counts, and bounded extraction before import.
- Translate personal-tenant and control-plane user-keyed rows into the single-machine model while preserving stable source identifiers and lineage.
- Make retries safe through an import ledger and source-ID uniqueness, with atomic live-database commit and crash rollback.
- Import historical workflows as inert/resumable state; never automatically repeat external effects.
- Guide provider/Git/integration credential re-auth into the OS keychain after data migration.

Out of scope: producing the exporter in the SaaS repository, direct PostgreSQL migration, raw secret export/decryption, automatic workflow resume, and SaaS tenant/RBAC recreation in the single-user product.

## Acceptance Criteria

1. **The exact v1 archive contract is recognized.** `tamma import-local <archive>` and its daemon RPC accept only a supported `tamma-local-export-v1.tar.gz` with a canonical manifest containing export ID, format version, source versions, component inventory, byte/entity counts, SHA-256 digests, and exporter signature metadata. Unknown major versions and missing required components fail with a typed error and exit `12`.
2. **Integrity and archive safety are verified before live writes.** The importer validates the exporter signature using the configured trusted release key, every component checksum and size, manifest/entity counts, JSON/SQLite schema validity, and cross-file references. Duplicate paths, absolute paths, `..` traversal, links, unsupported special files, decompression/size bombs, and malformed SQLite input are rejected without writing to the live database.
3. **Import is idempotent and atomic.** A completed `export_id + manifest_digest` retry returns the original import receipt and leaves all table counts, target event sequences, document IDs, and projections unchanged. Each source entity has a unique `(export_id, kind, source_id)` mapping. The live import transaction commits mapped rows, event/document projections, and the completed ledger entry together; crash/cancellation before commit leaves no visible partial import and a subsequent invocation can safely retry.
4. **DCB events are preserved and replayable.** Original event IDs, names, occurred-at timestamps, aggregate/correlation data, payloads, and tags are retained, including `issueId`, `workflowId`, `repoId`, and `providerInstanceId` where present. Target-global sequence numbers may be newly assigned in deterministic source order, but the original source sequence/ID remains queryable and no event is executed as a new command during import.
5. **Documents and lineage survive.** All exported document envelopes/payloads retain source identity, type/schema version, issue/correlation anchors, producer provenance, state, timestamps, parent/supersedes links, and audience where present. Imported revisions and `Review` subjects resolve to imported targets; dangling lineage fails validation rather than being silently flattened.
6. **Conventions and user settings are lossless within the declared mapping.** Repository conventions, ordering, scopes, budgets, prompt overrides, provider metadata, action policies, autonomy/document overrides, and workflow/decision/bookmark state are imported with source IDs and content hashes. Personal tenant/user keys map to the explicit local principal/project mappings, not to fabricated SaaS tenants. Unsupported fields are reported in a manifest-level mapping report, never dropped silently.
7. **No raw secret is imported or logged.** The importer rejects unexpected secret-bearing archive fields and stores only declared secret requirements/references. Provider tokens, OAuth refresh tokens, Git credentials, API keys, and pairing keys are absent from SQLite, events, logs, CLI output, and temporary final artifacts. Temporary extracted files are permission-restricted and securely cleaned on success/failure.
8. **Guided re-auth is actionable and per account.** After commit, the CLI lists each required provider/Git/integration credential by safe display name and `ProviderInstanceId`, launches the supported OAuth/device/keychain flow or secure hidden prompt, and stores the resulting credential in the OS keychain/per-instance protected store. Re-auth can be resumed independently; imported workflows needing missing credentials remain paused with `reauth_required` rather than failing in a provider loop.
9. **Historical work cannot auto-execute unexpectedly.** Imported active/suspended workflows enter an `imported_paused` state; pending decisions remain visible with their lineage, and replay works immediately. Explicit resume re-evaluates current config, provider eligibility, budgets, autonomy, and always-escalate policy before any new effect. Previously completed push/PR/merge events are history only.
10. **The result is auditable and repeatable.** Human and JSON summaries report export ID/digest, imported counts per kind, source-to-target mapping report location, re-auth pending/completed counts, paused workflows, and warnings. Two imports of the same archive produce identical final logical state; tampered archives fail before commit, and all applicable tests run against the real daemon/SQLite store without PostgreSQL or Docker.

## Dependencies

- **Prerequisite:** Tamma Story 47-2 signed JSON+SQLite exporter and versioned archive/schema/trust contract.
- **Prerequisite:** D1-1 daemon client/state root and Epic D2 sole-writer SQLite, DCB replay, blob store, and migration transaction APIs.
- **Prerequisite:** D3 provider-instance metadata and keychain/profile isolation; D4-1/D4-2 document and bookmark readers for full lifecycle resume validation.
- **Feeds:** Migration release gate and Tamma Epic 47's final single-user removal.

## Estimated Effort

6–8 days

## Dev Notes

- Treat the archive as hostile even when signed: signature validation authenticates the producer but does not make path traversal or resource exhaustion safe.
- Preserve original IDs wherever the target namespace permits. A collision with a different entity is an import error; it must not trigger an unrecorded remap.
- Target event sequence and original source sequence are separate facts. Never insert historical events with hand-picked target sequence numbers that could break the live monotonic cursor.
- Use a staging directory/database for parsing and validation, then one live-store transaction. This avoids visible partial projections and keeps retries straightforward.
- Secret-field detection should combine an exporter allowlist with a denylist scan for common credential material; report only field path and category, never the matched value.
- Re-auth is post-commit and independently retryable. Data migration can be complete while execution remains intentionally blocked on credentials.
