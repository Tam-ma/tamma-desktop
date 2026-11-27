# Implementation Plan — Story D6-3: Decision Cards & Document Lineage Inspector UX

## Scope & Deliverable

When this story is done, the desktop has the complete **decision loop**: the
`DecisionCard` primitive (three placements — Inbox rows, inline chat
escalations, Lineage detail pane), the idempotent `decision.respond` client path
with receipt/conflict rendering, the inline **revise-with-notes** composer fed
by AnnotatableDiff line comments, the **Documents Lineage** canvas mode (⌘4)
with `DocumentCard` nodes + detail pane + `⌘E` markdown export, and the
`LifecycleRing` primitive rendering produce→validate→review→revise→accept with
the bounded-rounds meter and escalated notch. The **mobile twins** (RN
DecisionCard, compact lineage list, revise composer) are spec'd + contract-
tested here for D7-4 to integrate. All data flows through D4's seams
(`tasks_inbox` projection, document lineage API, decision resume command,
revise path); the client re-derives nothing.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-3/D6-3-decision-cards-and-document-lineage-inspector-ux.md`
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §5.1 (card anatomy), §7.1 (chat inline),
  §7.4 (lineage blueprint), §9.1 (diff comments)
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §3.1 (mobile card anatomy)
- `docs/design/DESIGN-STORIES.md` J-03/J-04 (UX ACs), P-03 prototype, §6 gates
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.4 `DocumentCard`, §4.5
  `LifecycleRing`, §4.6 `DecisionCard`, §4.12 `AnnotatableDiff` (comment
  contract), §6 (a11y)
- `docs/spec/PRODUCT-SPEC.md` §3.1 (Task View, autonomy dial, lifecycle), §5
- `docs/architecture/SYSTEM-DESIGN.md` §5 (idempotent commands +
  `command_receipts`), ADR-D2 (`tasks_inbox` projection listed)
- Tamma epic-39 lineage contracts (wire-compatible via
  `@tamma/document-contracts`): the `AGGREGATE.ACTION.STATUS` document event
  family, the escalation-with-lineage payload shape, the "no chat-side
  backdoor" rule (39-19) this plan transposes to desktop chat
- Sibling plans: D4 (tasks_inbox + respond + lineage API + revise path +
  escalation events), D5 (canvas modes, Inbox slots, chat embeds,
  AnnotatableDiff), D6-2 (badge focus command), D6-5 (inline composer/focus),
  D6-6 (announcer/strings), D7-4 (RN integration)

## Design Decisions

- **D1 — One decision write path.** Every card action calls
  `decision.respond({decisionId, response: 'accept'|'revise'|'decline',
  notes?, commandId})`. `commandId` is UUIDv7, generated once per user
  interaction (regenerating on retry is a bug — at-most-once semantics). The
  client renders the receipt (`{decidedBy, decidedAt, workflowResumedTo,
  receiptId}`) or the conflict (`{resolvedAt, resolvedBy, surface}`) from the
  daemon's response — never an optimistic "accepted".
- **D2 — Why-me is a rendered payload.** `tasks_inbox` rows carry
  `autonomyContext {level, ruleRef, roleBasis, docType}` (D4); the context
  line is a catalog template + that payload. The client composes zero
  explanations (AC5).
- **D3 — Three placements, one component.** `DecisionCard` takes a
  `variant: 'inbox'|'chat'|'detail'` prop that changes chrome only (density,
  footer actions). Anatomy contract (fields + order) is snapshot-tested
  identical across variants; placement-specific behaviors (focus commands,
  back navigation) are injected, not forked.
- **D4 — Notes payload is one shape.** `{text, findingRefs?: string[],
  lineRefs: {file, hunk, line}[]}` — produced by both the note composer and
  AnnotatableDiff's line-comment affordance; consumed by D4's revise path.
  Line comments are collected client-side into the payload at submit; they are
  **not** persisted individually before submit (nothing half-sent).
- **D5 — Lineage reads the document API, not the event stream.** The client
  fetches `documents.lineage(issueId)` (D4: nodes + edges + per-node phase +
  summary + issue anchor) and renders; refresh is projection-delta-driven
  (`DOCUMENT.*` events invalidate the fetch). Stable node ids keep selection
  across refreshes (AC9).
- **D6 — The ring is a pure function of phase data.** `LifecycleRing` props
  map 1:1 to the projection's `lifecyclePhase`, `roundsUsed`, `roundsMax`,
  `outcome?` fields — no client-side phase inference; `escalated` requires the
  typed outcome payload (AC8's four outcome types render distinctly).
- **D7 — Mobile twins live in a shared RN-safe package.**
  `packages/design-tokens` sibling `packages/ui-shared` (RN-compatible
  components + prop contracts, no DOM APIs). D7-4 imports the RN twins; this
  story ships them + a contract test harness (render fixtures against both
  platforms' expected output shapes). Desktop keeps its React components; the
  twins share the prop types and the string catalog.
- **D8 — Chat escalations are embeds, not second-class.** The chat message
  renderer accepts a `decisionRef` embed that mounts `DecisionCard
  variant='chat'`; responding from chat goes through D1 identically — the same
  event, the same receipt (transposed 39-19 rule).
- **D9 — Export is client-side markdown.** `⌘E` walks the fetched lineage and
  renders markdown (title, issue anchor, per-node: type/id/phase/summary,
  ring state, links) via the system save dialog. No daemon endpoint in v1
  (noted as a D4 follow-up if mobile needs server-side export).

## Implementation Steps

1. **CREATE `packages/contracts/src/rpc/decisions.ts`** — `TaskInboxRow
   {decisionId, subject: DocumentRef, autonomyContext, severityChips?,
   diffSummaryRef?, createdAt, alwaysEscalateClass?}`, `DecisionRespondRequest/
   Response {receipt | conflict}`, `ReviseNotesPayload` (D4), `DocumentLineage
   {issue, nodes: {docId, docType, phase, roundsUsed?, roundsMax?, outcome?,
   summary}[], edges: {from, to}[]}`.
2. **CREATE `packages/ui-shared/src/DecisionCard/`** — prop types + string
   catalog entries + the RN twin (`DecisionCard.native.tsx`) with the six
   states (pending/submitting/resolved-elsewhere/revise-composer + always-
   escalate variant), per design-system §4.6; contract harness
   (`decision-card.contract.test.ts`) asserting field parity.
3. **CREATE `apps/desktop/src/components/decision/DecisionCard.tsx`** — the
   desktop implementation of the same contract (variants inbox/chat/detail);
   conflict notice `role=alert`; action buttons → `useDecisionRespond`.
4. **CREATE `apps/desktop/src/features/decisions/useDecisionRespond.ts`** — D1:
   command wrapper (commandId generation discipline, receipt/conflict state
   machine, error rendering with the daemon's reason).
5. **CREATE `apps/desktop/src/features/decisions/ReviseComposer.tsx`** — inline
   composer (required notes, finding chips prefill, collected lineRefs display
   with jump-to-diff); submit → `decision.respond` with the D4 payload.
6. **EXTEND AnnotatableDiff usage (D5 primitive)** — wire the comment
   affordance to a `LineNoteCollector` store (component-scoped, ephemeral,
   surfaced in the ReviseComposer); the collector is the only comment state,
   and it exists solely to build the submit payload (nothing persisted
   client-side, D4).
7. **CREATE `apps/desktop/src/components/documents/LifecycleRing.tsx` +
   `DocumentCard.tsx`** — per design-system §4.4/§4.5, pure projection props
   (D6); RN twins in `ui-shared` for the compact lineage list.
8. **CREATE `apps/desktop/src/features/lineage/LineageCanvas.tsx`** — the ⌘4
   mode: generation layout (nodes by generation, collapsible branches),
   selection scoping, detail pane (schema summary + ring + actions),
   delta-driven refresh, stable-id selection; `⌘E` export (D9).
9. **MODIFY shell seams (D5)**: register canvas mode ⌘4, Inbox primary rows,
   chat `decisionRef` embed renderer (D8), the
   `inbox.focusFirstDecision` handler (D6-2's stub target), and the
   `tamma://decision/<id>` deep-link route (desktop scheme registration for
   notifications/badge).
10. **CREATE tests + P-03 walkthrough note** (`story-D6-3/design-review.md`).

## Data & Schemas

- **No daemon schema changes.** Consumed projections: `tasks_inbox` (rows with
  `autonomyContext`), `documents` (lineage + phases). Caused writes: rows in
  `command_receipts` (via the respond command, at-most-once).
- **Wire schemas:** as in step 1 (Zod + generated types; frames ≤ 1 MiB;
  lineage responses paginate nodes at 128/initial window per the replay-bound
  doctrine, cursor for deep chains).
- **Client-local:** ephemeral note/lineRef collection (component state,
  cleared on submit/leave); nothing durable.

## Events

- **Consumed (projection deltas):** `TASK.ASSIGNED` / `TASK.REASSIGNED` /
  `TASK.COMPLETED` (inbox rows), `APPROVAL.REQUESTED` / `APPROVAL.PROVIDED`
   (decision lifecycle), `DOCUMENT.PRODUCED / .VALIDATED / .VALIDATION.FAILED /
   .REVIEW.COMPLETED / .REVISION.REQUESTED / .REVISION.COMPLETED / .ACCEPTED /
   .ESCALATED` (lineage + ring phases; names follow the Tamma document-event
   family for wire parity), `WORKFLOW.RESUMED` (receipt aftermath).
- **Caused (daemon-side, via `decision.respond`):** `APPROVAL.PROVIDED` (or
   `REVISED`-family) + `TASK.COMPLETED` with `surface` tag + receipt data;
   this story's tests assert the shapes client-visibly.
- **Emitted client-side:** none.

## TDD Test Plan

Vitest + RTL (desktop), RN contract harness (twins), Playwright for the loop
e2e; fixtures from `@tamma/document-contracts` samples.

- **`DecisionCard.anatomy.test.tsx`** — all fields render for a rich fixture
  (review subject with severities + diff link); variant snapshots: identical
  field ORDER across inbox/chat/detail (chromé diffs only); always-escalate
  variant: border + class name + excluded from bulk-accept with notice.
  **AC1/2/3.**
- **`useDecisionRespond.test.ts`** — accept: receipt renders (decidedBy/at,
  resumed state); same commandId replay returns the original receipt (spy);
  conflicting decision: conflict notice with surface + time, `role=alert`,
  no double-apply (command called once); network retry mid-flight reuses the
  commandId. **AC4.**
- **`DecisionCard.whyMe.test.tsx`** — context line renders the payload through
  the catalog template; unknown ruleRef degrades to an honest generic line
  (never blank, never client-composed). **AC5.**
- **`ReviseComposer.test.tsx`** — empty-notes submit disabled with reason;
  lineRefs from the collector render with jump links; submit payload matches
  D4's shape exactly (fixture assert); ring transitions to `revising` with
  `round 2/3` on the projection delta. **AC6.**
- **`ReviseNotes.persistence.test.tsx`** — after submit, reload + a simulated
  mobile fetch render the notes from the document store (never from client
  state). **AC7.**
- **`EscalationLineage.test.tsx`** — each of the four typed outcomes renders
  the distinct notch + outcome name + expandable full lineage (nodes present,
  correct generation order). **AC8.**
- **`LineageCanvas.test.tsx`** — generation layout for a 3-generation fixture;
  branch collapse/expand; selection survives a delta refresh (stable ids);
  detail pane shows schema summary + ring + actions; `⌘E` produces the
  expected markdown (golden file). **AC9/11.**
- **`LifecycleRing.test.tsx`** — every phase + escalated notch + rounds meter
  from projection fixtures; decorative a11y (phase text in parent labels).
  **AC10.**
- **`DecisionCard.native.contract.test.ts`** — RN twin renders the same field
  set (harness snapshot); 44 px target audit on all actions. **AC1/13 (mobile
  half).**
- **`decision-loop.e2e.ts` (Playwright)** — from badge focus (D6-2 command) →
  card → revise-with-notes (with one diff line comment) → submit → receipt →
  lineage mode shows `revising`; keyboard-only run of the same script; back
  navigation returns to the originating Inbox row exactly. **AC12 + J-03.**
- **`strings.test.ts`** — zero inline literals across the feature + twins.

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 card anatomy + mobile twin | 2, 3, 7 | `DecisionCard.anatomy`, native contract test |
| 2 one component, three placements | 3, 9 | variant snapshot test |
| 3 always-escalate variant | 3 | anatomy test (bulk-exclusion) |
| 4 idempotent respond + conflict | 4 | `useDecisionRespond.test.ts` |
| 5 why-me is data | 1, 3 | `DecisionCard.whyMe.test.tsx` |
| 6 revise-with-notes loop | 5, 6 | `ReviseComposer.test.tsx` |
| 7 notes are content | 5, 6 | `ReviseNotes.persistence.test.tsx` |
| 8 rounds-exhausted + lineage | 7, 8 | `EscalationLineage.test.tsx` |
| 9 lineage view | 8 | `LineageCanvas.test.tsx` |
| 10 lifecycle ring fidelity | 7 | `LifecycleRing.test.tsx` |
| 11 lineage export | 8 | golden-file test |
| 12 deep-link + back contract | 9 | `decision-loop.e2e.ts` |
| 13 a11y + i18n | 2, 3, 5 | announcement snapshots, `strings.test.ts`, 44px audit |

## Risks & Mitigations

- **D4's inbox/lineage seams drift (parallel authoring).** Mitigation:
  contracts-first (step 1) + fail-closed rendering (unknown docType/severity
  degrade visibly, never crash); the facade pattern from D6-1 applies.
- **Lineage graphs can be deep (many revise rounds).** Mitigation: generation
  collapse + 128-node initial window with cursor fetch (D5 doctrine); ring
  rounds cap display at "n/max" with the store holding truth.
- **Mobile twin divergence over time.** Mitigation: the contract harness runs
  in CI for both twins; any desktop anatomy change must update the twin's
  fixture in the same PR (design-system governance rule).
- **Diff-comment affordance depends on D5's AnnotatableDiff maturity.**
  Mitigation: the `LineNoteCollector` interface is thin; if D5's primitive
  lacks line-affordances at integration time, the composer still works from
  findings alone and the lineRefs path is feature-flagged off honestly
  (visible "line comments available on the Diff tab" notice — no dead UI).
- **Chat embed renderer is D5 surface.** Mitigation: D8's embed contract is a
  typed message payload; if D5's chat embeds lag, Inbox + detail placements
  ship first and the chat embed lands as a lockstep MODIFY (flagged in both
  plans).

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | contracts + RN twin + harness | 1.0 |
| 3–4 | desktop card + respond hook | 1.0 |
| 5–6 | revise composer + diff comment collector | 1.0 |
| 7 | ring + document card (+ twins) | 0.75 |
| 8 | lineage canvas + export | 1.25 |
| 9–10 | shell wiring + suites + e2e + P-03 note | 1.5 |
| **Total** | | **6.5** (story estimate: 6–8 days) |
