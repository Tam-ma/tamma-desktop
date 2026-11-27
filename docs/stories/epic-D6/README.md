# Epic D6: Design Stories & UX Polish

## Overview

Epic D5 builds the Desktop shell — regions, tabs, palette, theming — as *construction*.
Epic D6 makes it a product. The design authority is the four-document design corpus:

- [docs/design/DESKTOP-UI-UX-DESIGN.md](../../design/DESKTOP-UI-UX-DESIGN.md) — the
  desktop surface contracts (layout, Inbox action contract, 4-mode canvas, composer,
  inspector, status bar, palette, keyboard/motion/perf budgets)
- [docs/design/MOBILE-COMPANION-UX-DESIGN.md](../../design/MOBILE-COMPANION-UX-DESIGN.md)
  — the mobile counterpart (paired surface contracts D7 implements)
- [docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md](../../design/DESIGN-SYSTEM-AND-COMPONENTS.md)
  — token-first dual-surface system, the 21 v1 primitives, the a11y/announcement
  engine
- [docs/design/DESIGN-STORIES.md](../../design/DESIGN-STORIES.md) — the journey
  index: UX acceptance criteria, prototype backlog, a11y gates, cross-reference
  matrix

D6 stories are **UX stories**: each owns one journey (or cluster) from the index,
copies the journey's UX acceptance criteria into its own ACs, walks through the
pinned prototype, implements against the design-system primitives, and passes the
a11y gates. The split with D5 is deliberate: D5 answers "does the shell exist and
bind to the daemon"; D6 answers "is using it good, honest, reversible, fast, and
accessible."

## Design principles (settled)

- **Honest states everywhere.** No optimistic UI, no fake progress, no silent
  queues. "Unknown", "syncing", "offline", "queued-local" are rendered states
  (J-10's six-state taxonomy is the model).
- **Reversibility as a contract.** Pin/unpin, snooze/unsnooze, settle/unsettle,
  archive/unarchive — every inverse is surfaced in-place (8 s undo chip) and
  forever (action history), and every action is a DCB event. Snooze never hides a
  pending decision badge; the badge is non-hideable (D6-2/D6-5).
- **The dial is ambient.** Autonomy (70–100) is always visible in the status bar,
  one interaction from anywhere, audited on every change, with always-escalate
  tick marks that tell the truth about what each level buys. Mid-run policy
  changes are events the running workflows re-read — the UI never pretends a
  running workflow was retroactively re-leashed (D6-2).
- **One mental model across surfaces.** DecisionCard, ProviderAccountChip,
  QuotaBar, AutonomyDial, SnoozeMenu are the same components on desktop and
  mobile; D6 builds them once in the design system and D7 consumes the RN twins.
- **Keyboard parity and the F6 region contract** are construction rules, not
  polish: every pointer-reachable action is keyboard-reachable; five focus
  regions; focus always visible and always restored (D6-5/D6-6).
- **Motion and perf are budgets, not vibes.** 120 Hz-capable compositor-only
  motion from the token set; 60 fps floor under streaming/diff; snap-close panels;
  CI frame-budget audits (D6-5, enforced with D5's perf gate).
- **Accessibility is a DoD blocker.** WCAG 2.1 AA on both built-in themes and any
  imported theme; the 3-verbosity screen-reader announcement engine for engine
  state; `prefers-reduced-motion`; 44 px mobile targets; no inline strings + i18n
  CI (D6-6).
- **Design docs are the contract.** A D6 story cites the journey and design-doc
  sections it implements; changing a component's anatomy/states/a11y contract
  updates the design-system doc in the same PR (governance §7 there).

## Stories

| Story | Title | Priority | Status | Est. Effort |
|-------|-------|----------|--------|-------------|
| D6-1 | [First-Run Welcome & Local Discovery UX](./story-D6-1/D6-1-first-run-welcome-and-local-discovery-ux.md) | P0 | drafted | 5–7 days |
| D6-2 | [Autonomy Dial Status Bar & Mid-Run Policy UX](./story-D6-2/D6-2-autonomy-dial-status-bar-and-mid-run-policy-ux.md) | P0 | drafted | 4–6 days |
| D6-3 | [Decision Cards & Document Lineage Inspector UX](./story-D6-3/D6-3-decision-cards-and-document-lineage-inspector-ux.md) | P0 | drafted | 6–8 days |
| D6-4 | [Provider Account Switcher & Quota Failover UX](./story-D6-4/D6-4-provider-account-switcher-and-quota-failover-ux.md) | P0 | drafted | 5–7 days |
| D6-5 | [Empty States, Reversible Actions & Focus Flows UX](./story-D6-5/D6-5-empty-states-reversible-actions-and-focus-flows-ux.md) | P1 | drafted | 5–7 days |
| D6-6 | [Accessibility, Screen-Reader Announcements & i18n](./story-D6-6/D6-6-accessibility-screen-reader-announcements-and-i18n.md) | P1 | drafted | 6–8 days |

## Sequencing

- D6-1 can start as soon as D5's shell + D2's discovery RPCs exist; it does not
  block the others.
- D6-2 and D6-3 are the critical path (product identity: the dial and the
  decision loop). D6-3 depends on D4's `tasks_inbox` projection + decision
  resume surface; D6-2 on D4's policy store.
- D6-4 depends on D3's quota windows/failover engine and the `ContextHandoff`
  artifact.
- D6-5 and D6-6 sweep every surface — schedule them last within the epic, but
  their *contracts* (reversibility taxonomy, honest-state rules, F6, announcement
  engine, string externalization) are designed up front and consumed by all other
  stories as they land.

## Dependencies

- **D5 (Desktop shell)**: regions, inbox list, canvas modes, inspector tabs,
  palette registry, theme pipeline — D6 refines and completes rather than
  re-builds. Where a D6 AC requires a D5 seam that D5 did not build, the D6 plan
  defines the seam and the change is a lockstep MODIFY, flagged in both plans.
- **D2 (daemon/discovery)**: local discovery RPC (repos, subscription CLIs,
  account health), scratch registry + promotion, replay engine (scrubber).
- **D3 (providers)**: quota windows (`usedPercent`, `resetsAt`), failover events,
  `ContextHandoff` summaries, banked credits.
- **D4 (workflows/agents)**: autonomy dial policy store + `POLICY.CHANGED`,
  `tasks_inbox` projection, document lifecycle phases, decision resume surface,
  acceptance rules read model (for tick marks).
- **Design corpus**: the four `docs/design/*` documents — source of truth for
  every AC here.

## Out of scope

- Building the mobile surfaces (Epic D7 — D6 defines the shared components and
  contracts they consume).
- New daemon capabilities (any needed RPC lands in the owning epic's plan; D6
  stories only define the UX contract and the client).
- Theme *authoring* tooling beyond import + verification (importer spec is in the
  design-system doc, implemented here; a theme editor is not v1).
