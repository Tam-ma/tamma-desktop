# Implementation Plan — Story D6-5: Empty States, Reversible Actions & Focus Flows UX

## Scope & Deliverable

When this story is done, every desktop surface implements the uniform UX
contracts: the **reversible-action contract** (undo chip + overflow inverse +
action-history panel across Inbox/workflow-detail/scratch surfaces, conflict
asking, settle/unsettle cost honesty), the **contextual empty-state system**
(all surfaces + the daemon-down banner), the **F6 focus-region system** (cycling
+ announcements + exact focus restoration + rebind guard), and the **streaming/
motion defaults** (append-only fast path, frame batching, autoscroll-follow +
"jump to live", dropped-frame counter, snap-close motion, motion lint). The
deliverable includes the three enumerations as test fixtures (actions,
empty states, overlays) — they are the completion definition — plus the P-02/
P-06/P-08 prototype walkthrough notes.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-5/D6-5-empty-states-reversible-actions-and-focus-flows-ux.md`
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §5.2 (action contract table — the
  enumeration's source), §13 (F6 + keyboard table), §14 (motion/streaming/perf),
  §16 (error/empty/degraded states)
- `docs/design/DESIGN-STORIES.md` §2 (global invariants 1/2/3/4/7), J-02, J-15,
  §5 prototypes P-02/P-06/P-08, §6 gates
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.20 `SnoozeMenu`, §5
  (iconography & motion), §6 (a11y)
- `docs/spec/PRODUCT-SPEC.md` §5 (frame budgets)
- `docs/architecture/SYSTEM-DESIGN.md` §5 (subscription partitioning), §7
  (crash recovery + perf regression gate)
- Sibling plans: D5 (surfaces, overlay/palette framework, perf harness,
  keybinding editor, diagnostics drawer), D2 (inbox/workflow commands +
  projections, scratch promotion), D6-1..D6-4 (surfaces swept), D6-6
  (announcer/strings/lints generalization)

## Design Decisions

- **D1 — Enumerations are fixtures.** `action-catalog.fixture.ts` (every list/
  card action × class × inverse event), `empty-states.fixture.ts` (every
  surface × empty variant), `overlay-registry.ts` (every overlay with its
  focus-restoration target) live in the shared test-fixtures package and are
  imported by the suites — new actions/surfaces/overflows must extend the
  fixture to pass CI (the fixture is the contract, AC1/7/10's test source).
- **D2 — Undo is a client-side invocation of the inverse command.** The chip
  calls the daemon's inverse command (`INBOX.ITEM.UNSNOOZED` etc.); the 8 s
  window is presentation, the reversibility is the event pair. Timer pause on
  hover/focus; expiry moves the affordance to overflow (never removes it).
- **D3 — Action history is a projection render.** The panel queries the
  workflow's `INBOX.*`/`WORKFLOW.SETTLED` events (existing read API); inverse
  buttons appear for events whose inverse command exists in the catalog (D1);
  no second store, no client-side log.
- **D4 — Empty states are components, not strings.** `EmptyState {icon?,
  title, contextLine, cta?}` — the context line is computed from projections
  (running counts, next estimates) by per-surface selectors; honest by
  construction (no hardcoded "nothing here" lies). The daemon-down banner is
  its own global component driven by the transport state.
- **D5 — Focus system is a service.** `FocusService` owns the five region
  roots (registry), the F6 cycle, Esc pop-up, and focus restoration; every
  overlay registers with it (the overlay registry, D1) and receives
  `restoreFocusOnClose` behavior for free. The keybinding editor consumes the
  same registry to guard F6/Tab/Esc (AC11).
- **D6 — Streaming fast path is one implementation.** `StreamRenderer` (used
  by transcript, PTY tail, event stream): append-only rows, rAF-batched
  chunk application, virtualized, autoscroll-at-bottom detection with the
  jump-to-live pill, dropped-frame counter feeding diagnostics. Surfaces don't
  re-implement; they configure.
- **D7 — Motion lint + snap defaults.** ESLint rule: animated properties must
  be in {transform, opacity}, durations must be motion tokens, close
  transitions must be 0 ms (the `snap-close` utility); `prefers-reduced-motion`
  handled by the token layer. Allow-list entries require a comment
  justification string (grep-able in review).
- **D8 — This story sweeps, the contracts pre-exist.** D6-1..D6-4's plans
  already consume the contract shapes (their ACs cite this story). The sweep
  = implement missing pieces + enumerate + enforce; expect MODIFY work on
  surfaces landed by earlier D6 stories (listed per-surface in the steps).

## Implementation Steps

1. **CREATE the fixtures + registries (D1):**
   `apps/desktop/src/testing/fixtures/action-catalog.fixture.ts`,
   `empty-states.fixture.ts`, and `apps/desktop/src/features/focus/overlayRegistry.ts`
   — seeded from the design docs; extended as surfaces land.
2. **CREATE `apps/desktop/src/features/focus/FocusService.ts`** — region roots,
   F6/⇧F6 cycle with SR announcements, Esc pop-up, restoration API; MODIFY the
   shell to register the five roots; MODIFY the keybinding editor (D5) to add
   the guard (D5).
3. **CREATE `apps/desktop/src/components/actions/UndoChip.tsx`** — 8 s window,
   hover/focus pause, expiry → overflow handoff, polite announcements; wire
   into the action dispatch wrapper (one wrapper, all surfaces).
4. **CREATE `apps/desktop/src/components/actions/ActionHistoryPanel.tsx`** —
   projection query + inverse rendering (D3); MODIFY Inbox card overflow +
   workflow detail to host it.
5. **FINALIZE `SnoozeMenu` + snooze flows** (design-system §4.20): presets
   with wake times, custom guard, collapsed snoozed strip in the Inbox,
   wake chips; MODIFY DecisionCard's escalate-later to use it.
6. **MODIFY Inbox + workflow detail actions** to the full contract: conflict
   asking (pin+snooze), settle/unsettle cost flow (re-registration estimate
   from the daemon), decision-blocks-settle guard; all through the dispatch
   wrapper (undo + audit for free).
7. **CREATE `apps/desktop/src/components/states/EmptyState.tsx` +
   `DaemonDownBanner.tsx`** + per-surface selectors (D4); MODIFY every
   enumerated surface's empty render path (the fixture drives the checklist).
8. **CREATE `apps/desktop/src/components/stream/StreamRenderer.tsx`** (D6) +
   jump-to-live pill + dropped-frame counter (diagnostics drawer hook);
   MIGRATE transcript, PTY tail, and event-stream surfaces onto it.
9. **CREATE the motion lint** (D7) in the ESLint config + the `snap-close`/
   `open-160` utilities in the token layer; MODIFY existing surfaces' motion
   usages to comply.
10. **CREATE the sweep suites** (below) + P-02/P-06/P-08 walkthrough notes
    (`story-D6-5/design-review.md`).

## Data & Schemas

- **No daemon schema changes.** All reversibility is event pairs on existing
  projections; empty-state context lines come from existing summary
  projections; the scratch-promotion 24 h inverse window relies on D2's
  tombstone mapping (its plan owns the retention).
- **Client-local:** undo-timer state (ephemeral); overlay registry (static);
  dropped-frame counters (diagnostics ring buffer, never persisted).

## Events

- **Consumed (projection renders):** `INBOX.ITEM.PINNED/UNPINNED/SNOOZED/
  UNSNOOZED/ARCHIVED/UNARCHIVED`, `WORKFLOW.SETTLED/UNSETTLED`,
  `PROJECT.SCRATCH.PROMOTED`, `WORKFLOW.*` summaries (empty-state context),
  transport/daemon state events (banner).
- **Caused (daemon-side via the dispatch wrapper):** every inverse above —
   the wrapper's tests assert the event pair round-trip for the full
   enumeration (AC1's table).
- **Emitted client-side:** none.

## TDD Test Plan

Vitest + RTL; the fixture-driven suites are the core; Playwright for the
keyboard-only loop and the streaming perf run (CI perf harness).

- **`action-catalog.sweep.test.ts`** — for every entry in the fixture: the
  surface renders the action; executing it emits the forward event (mocked
  facade spy); the inverse command exists and the chip/overflow/history offer
  it; classes (reversible-in-place / with-cost / guarded) render their exact
  affordances (cost shown before confirming for settle). **AC1/2/6.**
- **`UndoChip.test.tsx`** — 8 s window with fake timers; pause on hover/focus
  (no expiry under the pointer); expiry moves affordance to overflow;
  undo invokes the inverse command; announcements polite. **AC2/14.**
- **`ActionHistoryPanel.test.tsx`** — event list renders actor/time/until;
  inverse inline where the catalog has one; pure projection (spy: no client
  store writes). **AC3.**
- **`ConflictAsk.test.tsx`** — pin+snooze asks; choice audited in the event
  data (spy payload); never silently resolved. **AC4.**
- **`SnoozeContract.test.tsx`** — presets show wake times; custom guarded to
  the future; collapsed strip counts + next wake; wake reappearance chip;
  snoozed card keeps its decision badge (Inbox side of D6-2's invariant).
  **AC5.**
- **`EmptyStates.sweep.test.tsx`** — every fixture surface × variant renders
  title + truthful context (selector outputs pinned) + focusable CTA in tab
  order; daemon-down banner freezes regions with timestamp + disables
  daemon-dependent buttons with reasons. **AC7/8.**
- **`FocusService.test.tsx`** — F6/⇧F6 cycle across all five regions × three
  canvas modes with SR announcements; Esc pops; region roots stable under
  content change. **AC9.**
- **`FocusRestoration.sweep.test.tsx`** — every registered overlay closes →
  focus returns to the exact invoker (enumerated from the registry). **AC10.**
- **`RebindGuard.test.tsx`** — F6/Tab/Esc assignments refused with the
  override confirmation path. **AC11.**
- **`StreamRenderer.test.tsx`** — append-only render (row identity stable);
  rAF batching coalesces bursts; autoscroll follows only at bottom; scroll-up
  shows the pill; jump returns to live. **AC12.**
- **`streaming.perf.e2e.ts`** (CI perf harness) — 5-minute simulated burst
  stream on transcript + event stream: dropped-frame counter = 0, fps ≥ 60
  floor, no layout shift (CLS = 0) while appending. **AC12/13.**
- **`motion-lint.test.ts`** — the lint flags non-allow-listed properties,
  non-token durations, non-zero close transitions; the codebase passes clean
  (allow-list entries carry justification comments). **AC13.**
- **`keyboard-loop.e2e.ts`** — J-15's scripted loop: inbox → decision →
  accept → receipt, zero pointer; focus restoration exact at each step.
  **AC9/10 (journey gate).**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 reversibility taxonomy | 1, 4, 6 | `action-catalog.sweep.test.ts` |
| 2 in-place undo | 3 | `UndoChip.test.tsx` |
| 3 action history | 4 | `ActionHistoryPanel.test.tsx` |
| 4 conflict asking | 6 | `ConflictAsk.test.tsx` |
| 5 snooze contract | 5 | `SnoozeContract.test.tsx` |
| 6 settle/unsettle honesty | 6 | sweep test (cost class) |
| 7 contextual empty states | 7 | `EmptyStates.sweep.test.tsx` |
| 8 daemon-down honesty | 7 | sweep test (banner variant) |
| 9 F6 cycling | 2 | `FocusService.test.tsx` |
| 10 exact focus restoration | 2 | `FocusRestoration.sweep.test.tsx` |
| 11 rebind guard | 2 | `RebindGuard.test.tsx` |
| 12 zero-drop streaming | 8 | `StreamRenderer.test.tsx`, perf e2e |
| 13 snap motion defaults | 9 | `motion-lint.test.ts`, perf e2e |
| 14 a11y + i18n | 3, 5, 7 | announcement assertions + strings lint |

## Risks & Mitigations

- **Sweep scope creep (every surface, three epics' worth).** Mitigation: the
  fixture enumerations bound the work; surfaces outside the fixtures are
  follow-ups with visible gaps (the fixture diff is the backlog).
- **Timer-based undo flakiness in CI.** Mitigation: fake timers everywhere +
  a single timer service (no scattered `setTimeout`s).
- **The motion lint fights legitimate cases (e.g., the amber pulsing dot).**
  Mitigation: the allow-list with justification comments (D7) — explicit,
  reviewable, grep-able; the dot is the sole v1 entry.
- **D5's overlay framework may not centralize close behavior.** Mitigation:
  the overlay registry + `FocusService` provide it additively; overlays
  migrate as they're touched (registry completeness is the sweep's gate, not
  a big-bang rewrite).
- **Streaming perf regressions from other epics' surfaces.** Mitigation: the
  perf e2e + dropped-frame counter run in the shared CI perf gate (D5's
  harness); regressions fail the build, not a backlog item.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | fixtures + FocusService + shell wiring | 1.0 |
| 3–4 | undo chip + action history | 0.75 |
| 5–6 | snooze + inbox/detail contract completion | 1.0 |
| 7 | empty states + daemon-down banner | 0.75 |
| 8 | StreamRenderer + migrations | 1.0 |
| 9–10 | motion lint + sweep suites + perf e2e + notes | 1.5 |
| **Total** | | **6.0** (story estimate: 5–7 days) |
