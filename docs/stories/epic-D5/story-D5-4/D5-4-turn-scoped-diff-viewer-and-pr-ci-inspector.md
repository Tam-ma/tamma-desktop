# Story D5-4: Turn-Scoped Diff Viewer & PR/CI Inspector

Status: drafted

## User Story

As a **developer reviewing autonomous code and document changes before publication**,
I want a Web-Worker syntax-highlighted unified/split turn-scoped diff and document diff, inline line comments that create a revision turn, and a PR/status/review-guide/CI/merge inspector,
So that I can review the exact immutable change, give actionable feedback, diagnose checks, and merge only when evidence and governance permit—without exposing tokens or reviewing stale code.

## Priority

P0 — Human review and merge verification are core trust surfaces for autonomous issue→PR execution. A stale or incorrectly anchored diff/comment can approve the wrong change; an ungoverned merge control defeats the Action Catalog.

## Scope

- Implement daemon-provided exact turn/base/head diff queries, file tree, unified/split virtualized rendering, Worker highlighting/incremental loading and document revision diffs.
- Implement revisioned local inline comments/ranges and submission into the appropriate code/document lifecycle revision operation.
- Implement PR creation/status/review guides/CI logs/check detail and exact-head governed merge/reconciliation.
- Add large-diff performance, binary/rename/generated-file handling, stale-comment UI, secret redaction and safe external navigation.

Out of scope: a new Git/diff algorithm in the frontend, direct GitHub/GitLab tokens in the WebView, arbitrary shell/merge execution, visual polish beyond accessible usable review (D6), and automatic publication of local comments as remote PR reviews without an explicit governed action.

## Acceptance Criteria

1. **Every diff is bound to an immutable subject.** A code diff request identifies workflow, turn/checkpoint, canonical repository, base/head revisions and diff hash; a range/final PR diff identifies its own exact revisions. The daemon computes/transfers file/line data, not the frontend's mutable working-tree guess. If HEAD/worktree changes, the existing view remains labeled with its revision and offers a separate refresh/new diff rather than silently retargeting comments.
2. **Unified and split views handle real repositories.** Users can navigate a file tree/search, switch unified/split, expand context on demand, toggle whitespace where supported, and inspect add/delete/modify/rename/mode-change/binary/submodule/generated/large-file states. Files/hunks are virtualized and incrementally loaded; binary/oversized content is honestly capped with native download/open actions subject to policy, never rendered as empty text.
3. **Worker highlighting and diff preparation are cancellable and current.** Tokenization/highlighting and expensive row preparation run in a Web Worker with bounded chunks and subject/request generation IDs. Changing files/revisions/mode cancels or discards stale results, main-thread scrolling remains responsive, and a 5k-line representative diff meets D5-6's 60 fps floor/120 Hz-capable zero-dropped-frame release scenario on controlled hardware.
4. **Document diffs preserve typed meaning.** Users can compare two immutable revisions of any of the 17 document types with canonical JSON/structural field changes, stable paths, added/removed/changed items and lineage/Review context; Prose additionally gets readable Markdown/text diff with audience labels. Canonicalization avoids false changes from object key order, invalid/unknown versions remain inspectable with diagnostics, and structural diffs never silently “repair” the source documents.
5. **Inline comments remain anchored and become revision work.** Single/multi-line comments bind path, subject diff/document hash, old/new side and line/range plus original context. Draft batches persist locally/daemon-side across view switches; changed heads mark them outdated while preserving original anchors/context. Submitting a batch creates one receipted RevisionRequest for the exact code turn or document revision, enters D4-3/D4-2's bounded revise/steer path, and shows acknowledged/applied/conflict status rather than editing code or chat-only feedback directly.
6. **PR creation is governed, evidence-based and idempotent.** The form uses accepted diff Review, acceptance verification and an explicit base/head/remote; title/body/draft/base/head inputs are validated by the daemon. Creation requires current D4-5 authorization, uses a stable operation/idempotency key and reconciles remote lookup after timeout/crash. Existing/updated PRs are reported honestly; PR creation does not auto-merge or publish local comments remotely.
7. **PR, review guides and CI state are actionable and traceable.** The inspector shows PR number/URL/state/head/base, review decisions, required/optional checks, mergeability/branch protection and observation/staleness time. Review guides derive linked AcceptanceCriteria, Plan/TestSpec, blocking/nonblocking Review findings, changed files and test evidence with source links. CI jobs/steps/checks update from daemon events; logs are capped/searchable/tailable/downloadable blobs with secret redaction and safe external links.
8. **Merge is a separate exact-head gate.** Merge/squash/rebase choices are limited to repository/platform-supported and policy-allowed methods. Before execution the daemon revalidates expected PR head SHA, base, accepted reviews, acceptance verification, required checks, branch protection/up-to-date state, pending blocking findings, budget/provider requirements where relevant and current AlwaysHuman/action policy. Changed head or failed/stale evidence requires refresh/new approval; uncertain remote results reconcile by operation ID before retry and never report success speculatively.
9. **The inspector preserves the native trust boundary.** Git/platform credentials remain in daemon/keychain; frontend receives redacted DTOs/log blobs only. Repository/PR/CI/external links are allowlisted/brokered, local comment/diff/log content cannot inject HTML/script into the privileged WebView, and no log search/detail response includes raw secrets or unbounded payloads.
10. **Real review/PR/CI E2E and performance pass.** Tests cover exact turn/range/doc diffs, all file edge cases, Worker races, 5k-line scrolling, comment draft/outdated/revision races, PR create/update/timeout/duplicate, CI stream/log redaction, changed-head merge denial, mandatory human merge at dial 100, crash reconciliation and successful controlled merge. Standard frontend/Rust/daemon checks pass on all three OS families.

## Dependencies

- **Prerequisite:** D2 `tamma-git` worktrees/turn checkpoints/diff engine/blobs and platform adapters; D4-1/D4-2 documents/revisions; D4-3 review/acceptance/PR/merge operations; D4-5 governance; D5-3 selection/Composer infrastructure.
- **Integration:** D3 provider/platform account metadata and D5-6 Worker/performance harness.
- **Reference:** Existing Tamma PR/review-guide/CI/merge behavior and wire fixtures where applicable.

## Estimated Effort

7–9 days

## Dev Notes

- Diff and comment subject hashes are correctness features, not cache conveniences. Include them in every Worker request, comment and RevisionRequest.
- Unified/split rendering should share one normalized row model so line anchors do not diverge between modes.
- Local review comments become lifecycle revision input first. Remote PR review publication, if offered, is a separate explicit effect with its own receipt and governance.
- CI log streaming needs both byte and line caps plus truncation markers. A truncated log is useful evidence only if the UI makes the truncation visible.
- Merge reconciliation must query by PR/head/operation identity after uncertain errors. A timeout is not proof that merge did not happen.
