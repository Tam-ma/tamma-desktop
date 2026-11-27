# Story D6-3: Decision Cards & Document Lineage Inspector UX

Status: drafted

## User Story

As a **supervisor whose Task View inbox contains the decisions the autonomy
engine routed to me (acceptance, review verdicts, always-escalate approvals)**,
I want **Decision Cards that show the subject document, why the decision reached
me, and the produce→validate→review→revise→accept lifecycle state — plus a
Document Lineage view tracing Issue → Findings → Decomposition → Plan → Review,
and an inline revise-with-notes loop that feeds my concerns back into the
bounded revision cycle**,
So that **I can make a trustworthy decision in under a minute with full context
(and from my phone, identically), knowing every response is idempotent, audited,
and resumes the suspended workflow — and my revision notes become part of the
document record, not a vanished UI comment.**

## Priority

P0 — this is the human half of the autonomy model (PRODUCT-SPEC §3.1: Task View
decision inbox; the epic-39 lineage: "who decides" lands here). The lifecycle
ring and lineage view are the product's explainability surface. Without D6-3 the
drivetrain runs but cannot be supervised sanely.

## Scope

**In scope:**

- `DecisionCard` primitive (desktop + RN twin spec): subject document, autonomy
  context ("why me"), severity/finding chips, compact diff-summary link, action
  set (accept / revise-with-notes / escalate-later / ask orchestrator),
  always-escalate variant, receipt/conflict states.
- Desktop decision surfaces: Inbox primary rows, inline chat escalations, the
  Documents Lineage detail pane — one component, three placements.
- The **Documents Lineage canvas mode** (DESKTOP §7.4): lineage graph from the
  document store (issue-anchored), `DocumentCard` nodes, per-document detail
  pane with the `LifecycleRing` (produce → validate → review → revise → accept,
  bounded rounds meter, escalated notch), lineage export (`⌘E`).
- The **inline revise-with-notes loop**: note composer + inline diff comments
  accumulating into the revise payload; round visibility (`revising · round
  2/3`); rounds-exhausted escalation rendering with full lineage attached.
- The idempotent respond path (desktop half): `decision.respond` command with
  `command_id`, receipt rendering, honest conflict notice ("already decided on
  <surface> at <time>").
- Mobile twins: RN `DecisionCard` + compact lineage list + revise composer
  (component specs + contract tests here; app integration is D7-4).

**Out of scope:**

- The daemon's decision/resume machinery, `tasks_inbox` projection semantics,
  role routing (D4 — this story consumes its seams and renders its data).
- The Review document type and its validators (D4 document core).
- The AnnotatableDiff rendering internals (design-system primitive, built in
  D5/D6-5 — consumed here with the comment→notes contract).
- Mobile app shell/navigation (D7-4).

## Acceptance Criteria

1. **Card anatomy (desktop + mobile twin).** A DecisionCard renders: `⚑ DECISION
   REQUIRED` header with age; the subject document (type, id, title); the
   autonomy context line naming level, rule, and role basis (e.g. "dial 82:
   Design documents require human acceptance"); severity/finding chips when the
   subject is a Review; a compact diff-summary link when the subject has a diff;
   and the action set. The RN twin renders identical fields in compact layout.
2. **One component, three placements.** Inbox rows, inline chat escalations,
   and the Lineage detail pane use the same component; a visual/contract
   snapshot test pins identical anatomy across placements.
3. **Always-escalate variant.** Decisions of an always-escalate class render a
   destructive border + the action class name; they cannot be bulk-accepted
   (multi-select excludes them with an explanatory notice).
4. **Idempotent respond path.** Accept/Revise execute through
   `decision.respond` carrying a client `command_id`; the UI renders the
   daemon's receipt (who decided, when, resulting workflow state). Replays of
   the same command (double-click, retry) return the original receipt; a
   genuinely conflicting decision renders "already decided at <time> on
   <surface>" — never silent loss, never double-apply.
5. **Why-me context is data, not prose.** The context line renders from the
   `tasks_inbox` projection's autonomy-context payload (D4); the client never
   composes its own explanation.
6. **Revise-with-notes loop.** Revise opens an inline composer (never a modal
   stack over the card) prefilled with selected findings; notes are required to
   submit (empty submit disabled with reason); inline diff comments (line-click
   → note) accumulate into the same payload; sending visibly transitions the
   subject's `LifecycleRing` to `revising` with the bounded-rounds meter
   (`round 2/3`).
7. **Notes are content.** Submitted notes persist as document/Review revision
   data through the daemon (D4 revise path) — reload, restart, and the mobile
   app all render them from the store; nothing note-like lives in UI state.
8. **Rounds-exhausted honesty.** A typed-unhandleable escalation
   (RoundsExhausted / ValidationExhausted / ReviewUndecidable /
   AmbiguityAboveThreshold) renders a DecisionCard with the outcome type and
   the **full document lineage attached** (expandable), per the epic-39
   escalation contract.
9. **Lineage view.** The Documents Lineage mode renders the issue-anchored
   document chain (Issue → Findings → Decomposition → Plan → Reviews →
   outcome) as `DocumentCard` nodes with lifecycle rings; generation
   left-to-right, branches collapsible; selecting a node scopes the detail
   pane (schema summary, ring, actions) without losing selection on data
   refresh (stable ids).
10. **Lifecycle ring fidelity.** The ring renders phases
    produced/validating/validated/in-review/revising/accept/accepted plus the
    escalated notch and the rounds meter — driven by the document projection's
    phase data; a phase change re-renders in place with a polite announcement.
11. **Lineage export.** `⌘E` exports the selected issue's chain as markdown
    (documents, ring states, links) via a save dialog; the export is a pure
    client render of projection data (no daemon export endpoint needed in v1).
12. **Deep-link contract.** The card is deep-linkable (`tamma://decision/<id>`
    on mobile; palette + notification + badge targets on desktop) and back
    navigation returns exactly to the originating context (Inbox row / chat
    message / lineage node).
13. **A11y & i18n.** Cards are heading-level-3 articles with labeled actions;
    conflict notices are `role=alert`; the ring is decorative with phase text
    in labels; the full decide loop passes the keyboard-only script; all
    strings externalized (incl. RN twin).

## Dependencies

- **D4** — `tasks_inbox` projection (with autonomy-context payload), decision
  resume command (`decision.respond`), document store + lineage read API,
  lifecycle phase projection, revise-with-notes path, escalation events with
  lineage payloads.
- **D5** — canvas mode registration (⌘4), Inbox row slots, chat message embed
  slots, AnnotatableDiff primitive, detail-pane scaffolding.
- **D6-2** — escalation badge deep-links into these cards (focus command).
- **D6-5** — inline composer + focus contract (consumed).
- **D6-6** — announcement engine + string catalog (consumed; pilot in D6-1).
- **D7-4** — consumes the RN twins defined here.
- **Design corpus** — DESKTOP §5.1/§7.1/§7.4, MOBILE §3.1, DESIGN-STORIES
  J-03/J-04 + P-03 prototype, DESIGN-SYSTEM §4.4–§4.6 (DocumentCard,
  LifecycleRing, DecisionCard), §4.12 (AnnotatableDiff comment contract).

## Estimated Effort

6–8 days

## Dev Notes

- The decision loop is the **product's trust moment**: when in doubt, prefer
  fewer pixels + more certainty (receipt, conflict, why-me) over decoration.
  P-03 prototype walkthrough is a pre-work gate.
- DecisionCards are *projections of suspended workflows* (D4 bookmarks). The UI
  never re-derives eligibility or routing — it renders `tasks_inbox` rows and
  writes through the one resume command. First authorized completion wins;
  the conflict notice is the honest rendering of losing that race.
- Inline chat escalations reuse the card verbatim — chat is a rendering
  surface, not a second decision path (the epic-39 "no chat-side backdoor"
  rule, transposed to desktop).
- Diff comments and revise notes share one payload shape (`{findingRefs?,
  lineRefs: {file, hunk, line}[], text}`) so the daemon persists one thing.
- The lineage graph reads the document lineage API (D4) — the client does not
  reconstruct lineage from raw DCB events (that would duplicate the projection).
- Mobile twins: spec + contract tests + a RN storybook-style harness live here
  so D7-4 integrates, not re-implements. Keep the RN twin dependency-light
  (no desktop-only imports in the shared component package).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
