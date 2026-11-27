# Implementation Plan — Story D5-4: Turn-Scoped Diff Viewer & PR/CI Inspector

## Scope & Deliverable

Deliver exact revision-bound code/document diff views with virtualized unified/split rendering and cancellable Web-Worker highlighting, revisioned inline comments that enter lifecycle revision work, and a daemon-mediated PR/create/status/review-guide/CI-log/merge inspector. Include stale-subject/head handling, uncertain-remote reconciliation, secret-safe logs/links and 5k-line performance verification.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-4/D5-4-turn-scoped-diff-viewer-and-pr-ci-inspector.md` — acceptance criteria and immutable-subject invariants.
- D2 `tamma-git` worktree/turn/diff/remote APIs, blob/log limits and platform credential boundaries.
- D4-1 document types/lineage, D4-2 revise protocol, D4-3 Review/acceptance/PR/merge journals and D4-5 action gates/scoped authorization.
- D5-3 canvas selection/document routes/draft patterns and D5-6 Worker/performance gate conventions.
- Existing workspace syntax-highlighting/editor/virtualization/Worker dependencies and test conventions confirmed in manifests before selection.
- Companion repo Tamma PR/CI/review-guide/merge implementations and fixtures for behavioral parity where relevant.

## Design Decisions

- **D1 — The daemon owns diff computation and normalized subject identity.** Frontend sends `{repoId, base, head, turnId?}` or `{documentId, fromRevision, toRevision}` and receives a subject hash plus normalized file/row/page model. Working-tree changes never retarget an open subject.
- **D2 — One normalized row model drives unified and split views.** Stable row IDs carry file/old/new line numbers/hunk/context and side mapping. This lets comments retain identity across view modes and incremental pages.
- **D3 — Worker results are generation-fenced.** Every parse/highlight request includes subject hash + request generation; responses with stale generation are discarded. Chunks/yields/cancellation bound CPU and transfer only needed rows/highlight tokens.
- **D4 — Comments anchor to immutable original context, with optional non-authoritative remapping.** New heads may suggest mapped lines, but original subject/side/range/context remains authoritative and outdated status is visible. Submission always names the original subject plus current target revision selection explicitly.
- **D5 — Local comment batches create one RevisionRequest.** Code comments route to D4-3's review/revise turn; document comments route to D4-2 bounded revise with the related decision/Review. No direct file edits or implicit remote PR review publication.
- **D6 — PR and merge are distinct journalized operations.** PR create uses accepted evidence and idempotency/reconcile. Merge revalidates exact expected head/evidence/policy at execution and redeems a scoped authorization; changed head invalidates prior approval.
- **D7 — Logs and external navigation are untrusted content.** Blob-backed capped lines/chunks, explicit truncation, secret scrubbing and safe native external URL broker are mandatory; no raw log HTML or platform token enters renderer.

## Implementation Steps

1. **Define diff/comment/PR/CI contracts.** Add immutable code/document subject IDs/hashes, normalized file/hunk/row/page models, Worker protocol/generation, comment anchor/batch/RevisionRequest, PR/check/review-guide/merge DTOs and observation/staleness metadata.
2. **Implement daemon diff query adapters.** Bind D2 Git/turn checkpoint/base-head diff and D4-1 document revisions to canonical pages/file metadata; cover rename/binary/mode/submodule/generated/large files, stable hash/cursor and no mutable-working-tree retargeting.
3. **Build Worker normalization/highlighting pipeline.** Use the workspace-approved highlighter/tokenizer in a Web Worker, chunk bounded work, implement cancellation/stale-generation fencing, language fallback and transfer-efficient highlight segments. Keep large diff/JSON canonicalization off the UI thread where appropriate.
4. **Build virtualized diff viewer.** Implement file tree/search, unified/split shared rows, context expansion, whitespace option, binary/large/generated states, hunk/file keyboard navigation, stale revision banner/refresh and accessible line/change labels. Lazy-load visible hunks/highlights.
5. **Implement typed document diff.** Canonicalize JSON without semantic reordering artifacts, derive stable JSON Pointer/domain item changes, render structured all-type diff and Prose text/Markdown diff with audience/lineage/Review context and unknown-version diagnostics. Never write normalized output back to source.
6. **Implement inline comment drafts/anchors.** Add old/new side single/range selection, path/subject/hash/context capture, revisioned draft persistence, edit/delete/batch review, changed-head outdated display and optional explicitly labeled remap suggestions. Preserve original anchor across modes/reloads.
7. **Implement RevisionRequest submission.** Batch comments into canonical redacted-ish user content blobs (not secret-filtered destructively), bind exact source/current target/decision revision, call D4-3/D4-2 revise with command ID, render requested/acknowledged/applied/conflict/exhausted and prevent duplicate submission. Keep remote publication separate.
8. **Implement PR creation and status.** Add validated title/body/draft/base/head/remote form, accepted Review/verification preconditions, action gate/idempotency/reconciliation and PR projection subscriptions. Render PR state/reviews/required checks/mergeability/observedAt and generate linked review guides from Plan/AcceptanceCriteria/TestSpec/Reviews/files/tests.
9. **Implement CI inspector/log streaming.** Add check/job/step tree, required/optional/conclusion/annotations, polling/event staleness, bounded searchable/tailable log blobs with truncation markers/download, redaction and safe external links. Link failures to D4-3 Diagnosis/retry operations.
10. **Implement merge gate and reconciliation.** Add allowed-method selection and exact-head preflight of evidence/checks/reviews/branch protection/policy/scoped approval; journal/redeem/reconcile merge by operation ID/PR/head. Handle changed head, required-check failure, timeout/crash and already-merged remote truth without speculative success.
11. **Harden and verify end to end.** Execute standard frontend/Rust/workspace checks, Worker/unit/component/Git/document tests, controlled remote PR/CI/merge E2E, crash/race/secret/XSS/URL corpus, 5k-line/100k-row performance and three-OS accessibility/frame-budget suites.

## Data/Schemas

```text
CodeDiffSubject { repoId, workflowId, turnId?, baseRevision, headRevision, diffSha256 }
DocumentDiffSubject { documentId, fromDocumentRevisionId, toDocumentRevisionId,
                      documentType, schemaVersion, subjectSha256 }

DiffRow {
  rowId, fileId, hunkId, kind: context|add|delete|meta,
  oldLine?: integer, newLine?: integer, text?: string,
  highlightGeneration?: integer
}

review_comment_batches {
  batch_id TEXT PRIMARY KEY, workflow_id TEXT, subject_sha256 BLOB,
  target_revision TEXT NULL, revision INTEGER,
  state TEXT CHECK(draft|submitted|applied|outdated|conflicted|failed),
  comments_blob_sha256 BLOB, command_id TEXT NULL UNIQUE,
  revision_request_id TEXT NULL, created_at TEXT, updated_at TEXT
}

pr_projection {
  pr_id TEXT PRIMARY KEY, workflow_id TEXT, remote TEXT, number INTEGER,
  url TEXT, base_ref TEXT, head_ref TEXT, head_sha TEXT,
  state TEXT, is_draft INTEGER, mergeability TEXT NULL,
  review_summary_json TEXT, branch_protection_json TEXT,
  observed_at TEXT, last_operation_id TEXT NULL
}

ci_check_projection {
  check_id TEXT PRIMARY KEY, pr_id TEXT, provider_check_id TEXT,
  name TEXT, required INTEGER, status TEXT, conclusion TEXT NULL,
  head_sha TEXT, log_blob_sha256 BLOB NULL, log_truncated INTEGER,
  observed_at TEXT, details_json TEXT NULL
}
```

Comment anchors include old/new side, line/range and context inside the comments blob. Local paths/tokens are not placed in broad telemetry. PR/CI projections update from daemon remote reconciliation/events and retain observation time.

## Events

- `REVIEW.COMMENT_BATCH.SAVED|OUTDATED|SUBMITTED|CONFLICTED` — batch/subject/hash/count/revision, no line comment body in tags.
- `REVISION.REQUESTED|ACKNOWLEDGED|APPLIED|FAILED` — code/document subject, source comments/Review/decision and operation ID.
- Existing `DOCUMENT.REVISE.*`, `WORKFLOW.*`, `GIT.TURN.*` and `DECISION.*` provide revision progress.
- `PR.CREATE.REQUESTED|RECONCILED|CREATED|UPDATED|FAILED`, `PR.MERGE.REQUESTED|RECONCILED|COMPLETED|FAILED` — remote/PR/head/operation/receipt and reason.
- `CI.CHECK.UPDATED|LOG_APPENDED|LOG_TRUNCATED` — check/head/status/log hash/truncation, never raw secrets.
- `ACTION.GATE.*` and `ACTION.AUTHORIZATION.*` record PR/merge governance without tokens or unbounded request bodies.

## TDD Test Plan

- **Git diff fixture matrix** — exact turn/range subjects, add/delete/modify/rename/mode/binary/submodule/generated/large/Unicode/CRLF/no-newline/whitespace files, stable hashes/rows/pages and working-tree change does not retarget view.
- **Unified/split component tests** — shared row identity, context expansion, file tree/search, old/new line labels, keyboard/hunk navigation, stale revision banner and all non-text states.
- **Worker race/performance tests** — cancellation/generation fencing, slow/highlit chunk interleaving, unknown language, malformed tokens, 5k-line diff and large-row model main-thread frame/scroll/memory budgets.
- **Document diff tests** — all 17 types, object-key-order canonicalization, arrays/items/add/remove/change/stable paths, Prose audience/text diff, invalid/unknown version diagnostics and no source mutation.
- **Comment anchor/draft tests** — old/new sides/ranges/modes, reload persistence, changed-head outdated/original context, optional remap non-authority, concurrent batch edit and exact subject/current target.
- **RevisionRequest integration** — code and document routes, one batch/operation, expected decision/document revision, requested/acknowledged/applied/conflict/rounds exhausted, retry receipt and no direct file edit/remote publication.
- **PR create/reconcile tests** — evidence/policy/base-head validation, existing PR, timeout before/after remote create, crash/retry/idempotency, update/head changes and no auto-merge/comment publication.
- **PR/guide/CI projection tests** — review/required-check/branch-protection/staleness rendering, criterion-plan-test-file evidence links, job/step/log tail/search/truncation/download/redaction and safe links.
- **Merge matrix** — supported methods, exact expected head, changed head, stale/failed checks/review/verification, branch protection, dial-100 AlwaysHuman, scoped authorization hash, timeout/already-merged/crash reconciliation and no speculative success.
- **Security/accessibility/E2E** — token canaries across DTO/log/events, log/comment/Markdown XSS, unsafe external URLs, keyboard-only diff/comment/merge flow and controlled real Git/bare remote/platform fake three-OS runs.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — immutable turn/range subjects | Steps 1–2 | Git subject/hash/worktree-change fixture tests |
| 2 — complete unified/split rendering | Steps 3–4 | File-edge-case/shared-row/keyboard component tests |
| 3 — current cancellable Worker performance | Step 3 | Generation-race and 5k-line frame/memory benchmarks |
| 4 — meaningful typed document diff | Step 5 | All-type/canonicalization/Prose/no-mutation tests |
| 5 — anchored comments → revision | Steps 6–7 | Anchor/outdated/draft/race and code/document revise integration |
| 6 — governed idempotent PR creation | Step 8 | Evidence/policy/timeout/crash/existing-PR reconciliation |
| 7 — PR/review-guide/CI inspection | Steps 8–9 | Projection/evidence-link/log/redaction/staleness tests |
| 8 — exact-head separate merge gate | Step 10 | Changed-head/policy/check/crash/already-merged matrix |
| 9 — native trust/content safety | Steps 9–11 | Secret/XSS/URL/token-boundary tests |
| 10 — real E2E/performance/accessibility | Step 11 | Controlled three-OS PR/CI/merge and frame/keyboard suites |

## Risks & Mitigations

- **Comments attach to the wrong lines after HEAD changes.** Mitigation: immutable original subject/side/range/context, outdated state and non-authoritative remap only; changed-target tests.
- **Worker highlighting stalls or renders stale content.** Mitigation: bounded chunks/cancellation/generation fencing and slow-worker/frame-budget tests.
- **Canonical JSON diff invents changes from formatting.** Mitigation: shared canonicalization/golden fixtures and no write-back to source; Prose gets separate text diff.
- **Timeout creates duplicate PR or merge.** Mitigation: stable operation keys, unknown state and remote query-before-retry by PR/head/operation identity.
- **An old approval authorizes a new head.** Mitigation: scoped authorization includes expected head/evidence generation and merge preflight rechecks everything at execution.
- **CI logs leak secrets or exhaust the renderer.** Mitigation: daemon redaction, line/byte caps/blob pages/truncation markers, canary tests and no raw unbounded log DTO.
- **Local comments unexpectedly publish to a remote provider.** Mitigation: separate local RevisionRequest default and explicit governed remote-publication action if later added; negative tests in PR creation.
