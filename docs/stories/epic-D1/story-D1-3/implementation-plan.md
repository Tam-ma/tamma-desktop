# Implementation Plan — Story D1-3: Legacy Tamma Single-User State Importer

## Scope & Deliverable

Deliver `tamma import-local` and a daemon-owned importer for the Story 47-2 `tamma-local-export-v1.tar.gz`. The importer verifies signature, manifest, checksums, bounds, and schemas in a restricted staging area; builds deterministic source mappings; commits all live rows and projections atomically; emits an auditable report; and drives independent guided keychain re-auth. Retried archives are no-ops returning the original receipt, and imported workflows cannot execute until explicit policy-checked resume.

## Pre-Reading

- `docs/stories/epic-D1/story-D1-3/D1-3-legacy-tamma-single-user-state-importer.md` — acceptance criteria and migration boundaries.
- `docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md` — state root, security, JSON output, and exit code `12`.
- `docs/architecture/SYSTEM-DESIGN.md` — sole-writer store, event cursors, blobs, keychain, and crash recovery.
- Companion repo `Tamma/docs/architecture/SAAS-PURE-EXTRACTION-DESIGN.md` §4 — exporter contents and raw-secret exclusion.
- Tamma Story 47-2 exporter contract and golden fixtures when published — normative manifest/signature/schema details; this plan must not fork them.
- D4-1 document envelope/lineage contracts and D4-2 bookmark/re-entry invariants.
- Epic D3 provider profile/credential reference conventions and Epic D2 migration/backup APIs.

## Design Decisions

- **D1 — The exporter owns the wire contract; the importer owns defensive validation.** Manifest field names, canonicalization, signature algorithm, trusted key identity, and component names come from the versioned 47-2 contract. Unknown algorithms or versions fail closed rather than being “best effort.”
- **D2 — Validation and transformation occur in staging, never in the live store.** Extract to a `0700` temporary directory under `TAMMA_HOME`, reject unsafe tar entries while streaming, parse embedded SQLite read-only with resource limits, and produce a validated mapping plan. Only then open one live write transaction.
- **D3 — Live commit is atomic; retry is recognized before work.** `import_runs` uniquely keys `(export_id, manifest_digest)`. A matching completed run returns its receipt. A matching incomplete run has no visible rows after crash and is restarted/resumed in staging. A completed export ID with a different digest is a conflict, not a second import.
- **D4 — Stable source identity and target cursor identity are distinct.** Preserve original event/document/entity IDs and source sequence in provenance/mapping tables. Allocate target event `seq` through the normal store sequencer in deterministic source order. Import appends historical events with an `imported` marker and never dispatches them to workflow side effects.
- **D5 — Collision means verify-or-fail, never silently rewrite.** If an original UUID already exists, it is accepted only when the completed import mapping and canonical content hash match exactly. Otherwise abort with the kind/source ID and safe target ID.
- **D6 — Imported execution state defaults to paused.** Preserve original phase/bookmark/decision payloads, but wrap nonterminal workflows in `imported_paused` with a reason such as `credentials_required` or `explicit_resume_required`. Resume is a new governed command, not a continuation triggered by projection rebuild.
- **D7 — Re-auth is a separate receipted phase.** Secret requirements are metadata records. Credential UI uses secure native/OS flows and stores opaque keychain references. It never passes through archive JSON, event payloads, process arguments, or ordinary text logs.
- **D8 — No silent loss report.** Every source table/entity class maps to imported, intentionally historical-only, or unsupported. Unsupported required data fails import; optional unknown extensions appear in a structured report with counts and no raw sensitive values.

## Implementation Steps

1. **Freeze and publish the importer contract tests.** Obtain 47-2 golden archives, trusted test keys, canonical manifest examples, and entity-count fixtures. Add version/signature/checksum test vectors before writing extraction code.
2. **Implement bounded archive inspection.** Stream tar entries with a closed allowed-file policy; reject traversal, absolute names, duplicate normalized paths, symlinks/hardlinks/devices, excessive entries, compression ratio, and total/per-file size. Verify the archive/manifest signature and every SHA-256/byte count before proceeding.
3. **Implement staging readers.** Parse manifest and JSON components with strict required fields and forward-compatible extension reporting. Open SQLite components read-only, run integrity/schema checks, bound queries, and close them before live commit. Never run arbitrary SQL from the archive.
4. **Build a canonical import plan.** Validate entity counts and references, classify personal-tenant/control-plane ownership, map source repos to explicit local projects, order source events deterministically, and construct document lineage maps. Generate safe secret requirements without copying values.
5. **Add ledger and source-mapping migrations.** Create import-run, source-map, and re-auth requirement records in the daemon store with uniqueness and content-hash constraints. Add original source sequence/provenance indexes needed for replay and lineage queries.
6. **Implement the live transaction.** Recheck the completed ledger, create a consistent backup/snapshot according to D2 policy, allocate target sequences, insert events/documents/conventions/policies/workflows/bookmarks/decisions and source mappings, rebuild affected projections in the same transaction or validate incremental projection updates, and mark the run complete. Roll back everything on any error/cancellation.
7. **Implement idempotent completion and reporting.** Return the original result for repeated digest, conflict for same export ID/different digest, and clear validation failures for malformed input. Write a redacted mapping report with per-kind counts, warnings, paused workflows, and original/target IDs.
8. **Add historical replay and explicit resume gating.** Verify DCB/document queries read imported state. Ensure event append does not trigger schedulers/providers. Implement `workflow.resume_imported` as a separate command that rechecks re-auth, repo presence, provider/quota, budget, governance, and bookmark validity.
9. **Implement guided re-auth.** List safe requirement metadata, orchestrate provider OAuth/device flow or Git/integration secure entry, store directly in OS keychain/per-instance protected store, mark only the matching requirement complete, and support `--reauth-only` retry. Never echo credentials or place them in CLI arguments.
10. **Implement CLI output and cleanup.** Add human/`--json` results, cancellation, exit `12` for integrity/migration failure, `4` when explicitly required re-auth remains incomplete, and `0` for committed import with clearly reported optional pending re-auth. Remove staging artifacts on all exits while retaining only non-sensitive ledger/report data.
11. **Run real migration E2E.** Import a representative legacy export into the packaged daemon, restart, replay, inspect lineage/inbox, re-auth a test account, explicitly resume a safe workflow, then import again and compare logical snapshots/counts/hashes. Run tamper/crash/concurrency suites on all supported platforms.

## Data/Schemas

Normative archive fields are inherited from 47-2; expected logical shape:

```text
ExportManifest {
  format: "tamma-local-export-v1", exportId, createdAt,
  source: { productVersion, schemaVersions, personalTenantRef, localPrincipalRef },
  components: [{ path, kind, schemaVersion, bytes, entities, sha256 }],
  signature: { algorithm, keyId, canonicalDigest, value }
}

import_runs {
  import_id UUID PK, export_id TEXT, manifest_sha256 BLOB,
  archive_sha256 BLOB, status TEXT CHECK(staging|ready|completed|failed),
  started_at, completed_at NULL, report_blob_sha256 NULL,
  UNIQUE(export_id, manifest_sha256)
}

import_source_map {
  export_id TEXT, kind TEXT, source_id TEXT,
  target_id TEXT, source_sequence INTEGER NULL, content_sha256 BLOB,
  PRIMARY KEY(export_id, kind, source_id),
  UNIQUE(kind, target_id, export_id)
}

reauth_requirements {
  requirement_id UUID PK, import_id UUID FK, provider_instance_id TEXT NULL,
  integration_kind TEXT, display_name TEXT, secret_ref TEXT,
  status TEXT CHECK(pending|completed|failed|skipped), updated_at TEXT
}
```

Imported workflows retain their original phase/bookmark payload and gain `import_state = imported_paused`, `import_id`, and `resume_reason`. Original event IDs/data/tags are immutable; target `seq`, import provenance, and source sequence are indexed separately. No secret-value column exists.

## Events

- `MIGRATION.IMPORT.STARTED` — export ID/digest, source format, no source path if sensitive.
- `MIGRATION.IMPORT.VERIFIED` — verified component/entity counts and key ID.
- `MIGRATION.IMPORT.PROGRESS` — phase and counts, throttled and non-sensitive.
- `MIGRATION.IMPORT.COMPLETED` — receipt, target seq range, per-kind counts, paused workflow count.
- `MIGRATION.IMPORT.FAILED` — stable reason/category and rollback confirmation, never offending secret values.
- `MIGRATION.REAUTH.REQUIRED|COMPLETED|FAILED` — requirement/provider display metadata only.
- `WORKFLOW.IMPORTED_PAUSED` and `WORKFLOW.IMPORT_RESUME_REQUESTED` — original/current phase and policy-check result.

Import audit events are appended through the normal DCB sequencer after/alongside the imported historical range as defined by the store transaction; replay must distinguish historical occurrence time from import time.

## TDD Test Plan

- **Golden v1 fixtures** — valid minimal and full archives, exact signature/canonicalization, every component checksum/count, source versions, and mapping report.
- **Negative integrity matrix** — bad signature/key/algorithm, unsupported major version, modified bytes, truncated tar/SQLite, mismatched count/digest, duplicate source IDs, and cross-file dangling reference; all fail before live writes.
- **Archive security corpus** — `../`, absolute/platform-specific paths, duplicate normalized names, symlink/hardlink/device entries, huge sparse/compressed files, excessive entries, deep JSON, malformed SQLite, and unexpected executable content.
- **Idempotency** — import twice sequentially and concurrently; same receipt and unchanged logical snapshot/target seq/document IDs/counts. Same export ID with altered digest conflicts; distinct valid exports remain independent.
- **Atomic crash tests** — interrupt before validation, during staging, immediately before commit, during commit, and after commit before response; restart and prove either no visible import or one complete import, never partial projections.
- **Event preservation** — exact original IDs/names/timestamps/payload/tag comparisons, deterministic source ordering, new monotonic target cursors, issue/workflow/repo/provider queries, replay without tool/provider invocation.
- **Document/convention preservation** — all 17 type envelopes when present, revisions, parent/supersedes/Review subject links, audience/provenance, convention order/scope, policy/budget/prompt/workflow/bookmark mappings, and unsupported-field report.
- **Secret scanning** — known canary credentials in forbidden fields cause rejection and never appear in any file/log/event/output; valid export contains only secret metadata. Temporary permissions and cleanup verified on success/failure.
- **Re-auth E2E** — multiple accounts same driver, OAuth/device and hidden input doubles, keychain reference binding, retry after cancellation, no process-argument leaks, and missing credentials keep workflows paused.
- **Resume governance** — completed workflows never resume, imported paused workflow resumes only explicitly, current dial/always-escalate/budget/provider/quota are re-evaluated, and pending decisions follow first-completion-wins.
- **Real backup/rollback** — failed import leaves preexisting local projects/events/documents untouched; valid import survives daemon restart and backup/restore preflight.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — exact v1 recognition | Steps 1–3 | Golden/unsupported-version contract fixtures |
| 2 — signature/checksum/archive safety | Step 2 | Integrity and hostile-archive corpus; no-live-write assertion |
| 3 — idempotent atomic import | Steps 5–7 | Sequential/concurrent retry and crash-at-commit tests |
| 4 — event preservation/replay | Steps 4, 6, 8 | Exact event comparison and no-effect replay |
| 5 — document lineage | Steps 4, 6 | All-type lineage/reference tests |
| 6 — conventions/settings mapping | Steps 4, 6–7 | Per-kind hashes/counts and no-silent-drop report |
| 7 — no raw secrets | Steps 2–4, 10 | Canary scans, permissions and cleanup tests |
| 8 — guided keychain re-auth | Step 9 | Multi-account re-auth E2E and leak inspection |
| 9 — no automatic execution | Steps 6, 8 | Imported-paused and governed explicit-resume tests |
| 10 — auditable repeatability | Steps 7, 10–11 | Human/JSON report, second-import snapshot, real daemon E2E |

## Risks & Mitigations

- **Exporter and importer contracts drift while developed in separate repos.** Mitigation: versioned schema package, signed golden fixtures in both CI pipelines, and a required contract-version bump rather than ad hoc field aliases.
- **Large export causes long exclusive SQLite transaction.** Mitigation: do expensive verification/transformation in staging, precompute mappings, use one optimized commit, expose progress/cancellation before commit, and benchmark representative archives; do not sacrifice atomic visibility.
- **Historical event append triggers live automation.** Mitigation: a store-level import mode that appends without dispatch, imported-paused guards, and provider/tool invocation assertions in replay/resume tests.
- **UUID or project identity collisions corrupt lineage.** Mitigation: verify exact mapping/content or fail; explicit project mapping and content hashes; never generate untracked replacement IDs.
- **Secrets hide in unexpected exporter fields.** Mitigation: closed schema allowlist plus secret-pattern scan, no value logging, bounded staging permissions, and canary tests.
- **User assumes pending re-auth means import failed.** Mitigation: distinct data-import and re-auth receipts/states, actionable summary, and safe independent retry.
- **Imported policy weakens current governance.** Mitigation: explicit resume re-evaluates current effective floors; imported always-escalate settings compose monotonically and cannot disable platform defaults.
