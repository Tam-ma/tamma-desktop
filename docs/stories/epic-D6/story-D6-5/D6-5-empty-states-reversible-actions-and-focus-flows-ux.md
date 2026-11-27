# Story D6-5: Empty States, Reversible Actions & Focus Flows UX

Status: drafted

## User Story

As a **daily user of every TammaDesktop surface (Inbox, canvas, inspector,
composer, status bar) — including keyboard-only and screen-reader users**,
I want **a uniform reversible-action contract (snooze/unsnooze, settle/unsettle,
archive/unarchive — with in-place undo and a permanent action history),
contextual empty states that tell me the truth about why a surface is empty,
F6 focus-region cycling with exact focus restoration, and streaming/motion
defaults that never drop frames and never close slowly**,
So that **I can act quickly without fear of losing state (every action is
undoable or honestly irreversible), I always understand what a surface's
emptiness means, I can drive the whole app from the keyboard without losing my
place, and the app feels native-instant even while events stream in.**

## Priority

P1 — the polish layer that turns D5's construction into a trustworthy daily
driver; the contracts it owns (reversibility taxonomy, honest empty states, F6
focus, snap motion, zero-drop streaming) are *designed* up front and consumed by
D6-1..D6-4 as they land, then swept to completion here. It is also the UX half
of the CLI↔Desktop handoff focus flow (J-13).

## Scope

**In scope:**

- The **reversible-action contract** implemented across every surface that has
  list/card actions: Inbox (pin/snooze/settle/archive + inverses), workflow
  detail (settle), scratch (promote + 24 h inverse), snooze everywhere
  (`SnoozeMenu` on DecisionCards' escalate-later), the 8 s undo chip + overflow
  inverse + action-history panel (event-audited).
- The **contextual empty-state system**: per-surface empty states (Inbox,
  Workflows, Issues, Cost, Timeline, DAG, Lineage, Diff, Terminal, Preview,
  PR/CI, palette no-results, daemon-down banner) — each rendering current
  context (what's running, why empty, the next useful action).
- **F6 focus-region cycling** across the five regions with SR announcements,
  region roots, exact focus restoration (palette/popover/dialog close), and the
  rebind-editor guard that refuses F6/Tab/Esc shadowing.
- **Zero-drop streaming** defaults: append-only render paths, chunk batching at
  animation-frame granularity, autoscroll-follow rules ("jump to live" pill),
  dropped-frame counters surfaced in diagnostics.
- **Snap motion defaults**: token-true motion (open 160 ms, close 0 ms),
  `prefers-reduced-motion` handling, and the badge/streaming no-animation
  rules enforced by lint + review.
- The **action-history panel** (per-card `INBOX.*`/lifecycle events with inline
  inverses — the visible half of reversibility).

**Out of scope:**

- New inbox *state machines* (the daemon owns events/projections — D2; this
  story implements the contract + UI).
- Mobile focus/empty states (D7-4 — RN twins of empty-state components only,
  if shared).
- The perf *harness* itself (D5's CI perf gate — this story fixes breaches and
  adds the streaming dropped-frame counter to the diagnostics drawer).
- New component primitives beyond `SnoozeMenu` (already spec'd) and the
  EmptyState/UndoChip/AutoScrollPill helpers.

## Acceptance Criteria

1. **Reversibility taxonomy.** Every list/card action in the Inbox and
   workflow detail surfaces is one of: reversible-in-place (pin/unpin,
   snooze/unsnooze, archive/unarchive), reversible-with-cost (settle/unsettle —
   worktree re-registration cost shown before confirming the inverse), or
   guarded-irreversible (none in the inbox family; destructive actions route to
   DecisionCards). A table in the test plan enumerates every action and its
   class — the enumeration is the test.
2. **In-place undo.** Every reversible action shows an inline "Undo" chip for
   8 s; undo executes the exact inverse event; after 8 s the inverse remains
   available in the card's overflow menu. Timers pause on hover/focus of the
   chip (never count down under the user's cursor/finger).
3. **Action history.** The per-card action history panel lists the card's
   `INBOX.*` / `WORKFLOW.SETTLED` events (actor, timestamp, until-when) with
   the inverse inline where one exists; it is a projection render (no second
   store).
4. **Conflict asking.** Pin+snooze conflict asks the user which wins (never
   silently resolves); the choice is audited in the resulting event's data.
5. **Snooze contract.** SnoozeMenu presets (1h/4h/tomorrow/custom) show the
   wake time before choosing; snoozed cards leave the default view with a
   collapsed strip ("3 snoozed, next wake 16:02"); waking reappears with a
   chip; a snoozed card's pending decision badge persists (D6-2's invariant,
   asserted here from the Inbox side).
6. **Settle/unsettle honesty.** Settle emits `WORKFLOW.SETTLED` and prunes the
   worktree per D2 policy; unsettling shows the re-registration cost when the
   prune already ran and offers the inverse with that cost stated; a pending
   decision blocks settle with the reason.
7. **Contextual empty states.** Each surface's empty state renders context +
   next action: Inbox ("Nothing needs you — 2 workflows running, next review
   est. 18m"), Workflows (no project selected → project switcher CTA; project
   with none → "start from an issue" CTA), Timeline/DAG/Lineage (select a
   workflow CTA), Diff/Terminal/Preview/PR-CI (per their honest reasons,
   DESKTOP §16), palette no-results (teaching text). No bare illustrations
   without information.
8. **Daemon-down honesty.** The global daemon-down banner freezes live regions
   on last frame with a timestamp, offers start/diagnose, and no surface offers
   fake interaction (buttons that would need the daemon disable with reasons).
9. **F6 cycling.** `F6`/`⇧F6` cycles the five regions with SR region
   announcements; `Esc` pops focus up a level; region roots are stable when
   content changes; a scripted test cycles all regions across three canvas
   modes.
10. **Exact focus restoration.** Closing palette/popover/dialog (incl. snap
    panels) returns focus to the exact invoking element; a focus-restoration
    test covers every registered overlay (enumerated from the overlay
    registry — the registry is the test source).
11. **Rebind guard.** The keybinding editor refuses assignments that shadow
    F6/Tab/Esc (with the override-anyway confirmation behind an explicit
    action); defaults never collide with OS screen-reader keys.
12. **Zero-drop streaming.** Transcript, PTY, and event-stream surfaces render
    through the append-only fast path with frame-batched chunks; autoscroll
    follows only when the user is at bottom, scrolling up shows the "jump to
    live" pill; a 5-minute simulated stream at burst rate yields zero dropped
    frames in the diagnostics counter and 60 fps floor in the CI perf gate.
13. **Snap motion defaults.** Panels/popovers open in 160 ms and close at 0 ms
    (snap); `prefers-reduced-motion` collapses all motion to ≤ 80 ms fades or
    none; badges/counts/streams never animate — enforced by a motion-usage
    lint (allow-listed properties only) plus visual review.
14. **A11y & i18n.** Undo chips announce politely ("snoozed until 16:02 —
    undo available"); empty states are heading-level-2 regions with
    actionable CTAs focusable in order; all strings externalized.

## Dependencies

- **D5** — surfaces to polish, overlay/palette framework, perf gate harness,
  keybinding editor, diagnostics drawer.
- **D2** — inbox/workflow projection commands (`INBOX.*`, `WORKFLOW.SETTLED`,
  scratch promotion tombstones), daemon state events.
- **D6-1..D6-4** — the surfaces whose contracts are swept here (their plans
  consume this story's contracts as designed; this story completes + enforces).
- **D6-6** — announcement engine + string catalog (consumed; lint pilot from
  D6-1 generalizes there).
- **Design corpus** — DESKTOP §5 (inbox action contract), §13 (F6), §14
  (motion/streaming), §16 (error/empty states); DESIGN-STORIES §2 invariants,
  J-02/J-15, P-02/P-06/P-08 prototypes; DESIGN-SYSTEM §4.20 `SnoozeMenu`, §5
  (motion), §6 (a11y).

## Estimated Effort

5–7 days

## Dev Notes

- This story's *contracts* land early (they're in the design corpus and
  consumed by the other D6 plans); the story's *work* is the sweep: enumerate
  every action/surface/overlay, implement what's missing, enforce with tests
  and lints. Treat the enumerations (actions, empty states, overlays) as
  first-class test fixtures — they are the definition of done.
- The undo chip's 8 s timer pausing on hover/focus is a trust detail: never
  expire an affordance under the pointer.
- Zero-drop streaming is a *render architecture* rule (append-only + batching +
  virtualization) — no per-surface heroics. If a surface can't comply, it
  doesn't ship in the streaming path.
- The motion lint (transform/opacity allow-list + duration token check) is
  deliberately blunt; the escape hatch is a code-review-justified allow-list
  entry, never a disable comment.
- F6 announcements use the region names from the layout contract (nav-rail,
  canvas, inspector, composer, status-bar) — one vocabulary everywhere (SR,
  tests, docs).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
