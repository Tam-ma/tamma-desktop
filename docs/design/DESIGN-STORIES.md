# TammaDesktop — Master Design Stories Index

**Version:** 1.0.0
**Status:** Design Baseline — the UX acceptance layer that Epic D6 (and the UX
halves of D5/D7) implement against
**Companion documents:** [DESKTOP-UI-UX-DESIGN.md](./DESKTOP-UI-UX-DESIGN.md) ·
[MOBILE-COMPANION-UX-DESIGN.md](./MOBILE-COMPANION-UX-DESIGN.md) ·
[DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md)

---

## 1. Purpose & How to Use This Document

This is the **journey index**: every user journey the product must support, its UX
acceptance criteria (numbered, testable — the UX half of a story's ACs), the
interaction prototype that pins it, the accessibility gates that apply, and the
story/stories that implement it.

Workflow for a UX story (D6-*):

1. Read the journey(s) the story owns (§3) — the journey's UX ACs are copied into
   the story's Acceptance Criteria (merged with the engineering ACs from the
   implementation plan).
2. Build the prototype (§5) first when the journey is marked `prototype-first`.
3. Implement against the design-system primitives (§4 of the design-system doc) —
   a new component outside the catalog requires a design-review note.
4. Pass the a11y gates (§6) — they are DoD blockers, not polish.

**Status legend:** every journey lists `Implements:` story ids. D5 = desktop shell
construction (parallel epic), D6 = this epic's UX stories, D7 = mobile companion.

---

## 2. Global UX Invariants (apply to every journey)

These invariants are the product-level UX contract; each is testable and each
appears (re-stated) in the owning story's ACs:

1. **Honest states** — no surface renders an optimistic or fabricated state;
   "unknown", "syncing", "queued", "offline" are explicit rendered states
   (DESIGN-SYSTEM §1 rule 4).
2. **Reversibility** — every inbox/list action has a surfaced inverse, audited as a
   DCB event; irreversible actions are the always-escalate class with explicit
   confirmation (DESKTOP §5.2).
3. **Latency budgets** — palette < 50 ms; project/workflow switch < 100 ms;
   event→render ≤ 50 ms p95; streaming/diff 60 fps floor (DESKTOP §14.1).
4. **Keyboard parity** — every pointer-reachable action is keyboard-reachable;
   F6 cycles the five regions; focus is always visible (DESKTOP §13).
5. **Decision primacy** — pending decisions are impossible to lose: badge,
   rail badge, status-bar ⚑, tray state, and mobile push all carry them;
   snooze hides the card, never the badge (DESKTOP §5.2/§10.4).
6. **Autonomy visibility** — the dial is always visible; its value and the
   always-escalate floor are never more than one interaction away (DESKTOP §10.1).
7. **No motion without meaning** — motion follows the token set; nothing animates
   content or badges; reduced-motion is honored (DESIGN-SYSTEM §5/§6).
8. **Content-free push** — mobile push payloads carry triggers, never content
   (MOBILE §7).
9. **A11y gates** — WCAG 2.1 AA, SR announcements per the 3-verbosity engine,
   44 px touch targets (DESIGN-SYSTEM §6; D6-6).
10. **One mental model** — decision cards, account switchers, dial, snooze are the
    *same components* on desktop and mobile; a user learns them once.

---

## 3. Journey Catalog

### J-01 — First run: discovery & first autonomy setup

**Persona:** all (first launch) · **Trigger:** app install / first daemon start ·
`prototype-first`

The welcome window discovers local repos, installed subscription CLIs
(claude/codex/antigravity/kimi/glm/opencode/cursor/gemini) and their account
health, walks account accent assignment, creates the scratch project, and sets the
initial Autonomy Dial (default 70).

**UX ACs:**
1. Welcome opens ≤ 1 s after daemon-ready; discovery progress renders per-source
   (repos / CLIs / accounts) with honest per-item states
   (found · logged-in · expired · absent · unknown).
2. Every discovery result is actionable inline (add to project / sign in
   guidance / retry health check); failures show the daemon's reason verbatim.
3. No credential material is displayed or stored anywhere outside the OS keychain.
4. Initial dial step defaults to 70 with the effect summary and always-escalate
   ticks visible before confirmation.
5. Every step is skippable; the flow is re-runnable from the palette
   (`command.welcome.rerun`) and completes in ≤ 5 min for a typical machine.
6. Finishing (or skipping) lands in the main shell with an Inbox that has a
   contextual empty state (never a blank screen).

**Implements:** D6-1 (owns), D5 shell, D2 daemon/discovery seams, D3 account
health.

### J-02 — Daily inbox triage (supervise without babysitting)

**Persona:** solo engineer (daily) · **Trigger:** opening the app / morning scan

The user scans the Inbox, reads what needs decisions, pin what matters, snooze the
rest, and gets out.

**UX ACs:**
1. Inbox default view ranks decision-bearing cards first; pinned cards always
   first; snoozed cards hidden with a visible collapsed strip.
2. Unread watermarks mark user-relevant events and clear on open (never
   auto-decay).
3. Every card action (pin/snooze/settle/archive) renders its inverse within 8 s
   inline and forever in the action history; conflicts (pin+snooze) ask, never
   guess.
4. Snoozed-then-woken cards reappear with a chip; the snooze menu shows the wake
   time before choosing.
5. Settled workflows leave the default view; unsettling restores with the
   worktree cost shown when re-registration is needed.
6. Cards never re-order under the pointer (stable sort; virtualized at 60 fps for
   1 000 cards).

**Implements:** D6-5 (reversible actions + empty states), D5 inbox construction,
D6-2 (badge semantics).

### J-03 — Decide: accept a document (the 15-second decision)

**Persona:** solo engineer / on-the-go reviewer · **Trigger:** decision badge /
push notification

From badge → Inbox → DecisionCard → Accept (or Revise), with the "why me" context
and lineage one tap away.

**UX ACs:**
1. Badge → card → action is ≤ 2 interactions (desktop) / ≤ 1 (mobile deep link).
2. The card states why the decision reached a human: autonomy level, rule, and
   role context (e.g. "dial 82: Design documents require human acceptance").
3. Accept executes through the idempotent command surface and renders the
   daemon's receipt; a conflict renders "already decided at <time> on <surface>"
   — never silent loss.
4. Always-escalate decisions are visually distinct (border + class name) and
   cannot be bulk-accepted.
5. The subject document's lineage (J-05/J-06 surfaces) is reachable from the card
   without losing the decision context (back returns exactly here).

**Implements:** D6-3 (owns), D7-4 mobile twin, D4 decision seams.

### J-04 — Revise with notes (the feedback loop)

**Persona:** solo engineer · **Trigger:** decision card with concerns ·
`prototype-first`

The user rejects-with-direction: opens the review findings, annotates the diff,
and sends notes into the bounded revise loop, then watches the lifecycle ring
progress.

**UX ACs:**
1. Revise-with-notes opens an inline composer (never a modal stack) prefilled with
   the selected findings; notes are required (empty submit disabled with reason).
2. Inline diff comments (click line → note) accumulate into the same notes
   payload; comments are persisted content (document store), not UI state.
3. Sending emits the revise round visibly: lifecycle ring shows `revising` +
   `round 2/3`; the bounded-rounds meter is honest.
4. Rounds-exhausted escalates as a DecisionCard with the full lineage attached.
5. The whole loop is reconstructable from the DCB stream (replay test).

**Implements:** D6-3 (owns), D4 lifecycle seams.

### J-05 — Time-travel: "what did the workflow actually do?"

**Persona:** terminal-first power user / debugging · **Trigger:** something odd ·
`prototype-first`

The user scrubs the DCB timeline to any sequence point and every pinned surface
re-renders as-of that cursor.

**UX ACs:**
1. Scrubbing re-renders the event stream + all open inspector tabs to the
   as-of-seq state in ≤ 100 ms for a typical workflow window; read-only banding is
   unmistakable.
2. The density ribbon marks error/failover hot spots; keyboard scrubbing is
   fully supported.
3. Fork view keeps a live window plus a pinned window; Resume live never loses
   the pinned cursor (it stays in its own window).
4. Scrubbing never mutates state (pure projection query).
5. Event payloads open fully (secret-scrubbed) with copy-as-JSON.

**Implements:** D5 (scrubber construction), D6-5 (focus/perf polish), D2 replay
engine.

### J-06 — Mid-run policy change (turn the dial while it runs)

**Persona:** solo engineer · **Trigger:** trust shift mid-workflow

The user changes the autonomy dial (or an override) while workflows run.

**UX ACs:**
1. The dial is reachable from any surface in one interaction (status bar) and is
   keyboard-operable end to end.
2. A mid-run change shows the toast naming affected running workflows and that
   they re-read policy at the next gate; the change is audited (`POLICY.CHANGED`).
3. Always-escalate tick marks show exactly what each level buys; the floor
   cannot be visually lowered below policy.
4. The escalation badge never disappears due to dial changes; only resolution
   clears it.
5. Per-document-type overrides are listed with jump-to-edit from the dial
   popover.

**Implements:** D6-2 (owns), D4 policy seams.

### J-07 — Quota failover: watch, understand, pre-empt, redeem

**Persona:** multi-subscription optimizer · **Trigger:** weekly cap approaching /
failover toast

The user sees quota windows live, understands a failover (ContextHandoff), pins an
account, or redeems banked reset credits.

**UX ACs:**
1. Session/weekly/monthly bars render live with `resetsAt`; unknown is hatched,
   never zero.
2. A failover toast/banner names both accounts and the reason; the
   ContextHandoff summary (delta + checkpoint) is inspectable in ≤ 1 interaction.
3. The provider chain builder is drag-reorder with an honest effect preview;
   saving emits the audited chain change.
4. Manual account switch is explicit (reason recorded) vs. automatic chain
   behavior clearly distinguishable in the UI and the audit trail.
5. Banked reset-credit redemption is explicit, receipted, and shown in cost
   history.
6. Approaching-exhaustion (≥ 90 %) turns amber with the next chain account named
   — the user can pre-empt; otherwise the daemon failovers (banner, J-07.2).

**Implements:** D6-4 (owns), D3 quota/failover engine, D7-4 mobile widgets.

### J-08 — Pair a phone (QR + SAS + approval)

**Persona:** all mobile users · **Trigger:** Settings → pair · `prototype-first`

**UX ACs:**
1. The full flow (scan → SAS → approve) completes in ≤ 60 s with both SAS codes
   visible simultaneously; mismatch fails loudly with re-run.
2. The QR token's 5-minute/single-use expiry is stated on the QR card and
   enforced with a regenerate action.
3. Host approval is a queue; approving shows the device label + SAS + fingerprint
   prefix; rejecting is immediate and honest on both ends.
4. Revocation closes sessions immediately and the phone shows the revoked state
   with a re-pair CTA — never a mysterious failure.

**Implements:** D7-1 (owns; UX halves), mobile spec §2.

### J-09 — Approve from the phone (away from desk)

**Persona:** on-the-go reviewer · **Trigger:** content-free push wake-up

**UX ACs:**
1. Push → deep link → DecisionCard in ≤ 15 s (including E2EE sync), landing on
   the exact decision.
2. Push payloads carry no user content; if sync fails, the notification says so
   honestly ("reconnect to see details").
3. Live Activity / Live Update for a pending decision updates on state changes
   and dismisses when resolved anywhere (first completion wins).
4. Accepting from the phone produces the same receipt/conflict UX as desktop
   (J-03.3) — identical mental model.

**Implements:** D7-4 + D7-5 (owners), D7-3 trigger transport.

### J-10 — Offline: queue now, deliver honestly

**Persona:** commuter · **Trigger:** subway/airplane mode

**UX ACs:**
1. Composing/sending offline visibly queues with the exact state taxonomy
   (`queued-local` → `sending` → `delivered` → `acked` | `failed` |
   `superseded`); no state is ever faked.
2. The queue is editable/replaceable until `sending`; deletion is local-only.
3. On reconnect, replay is oldest-first, at-most-once, with conflicts surfaced
   (e.g., "already decided by desktop at 14:02").
4. Cached surfaces (diffs, lineage, cost) render instantly from cache with honest
   staleness ("3m ago").

**Implements:** D7-5 (owns), D7-2/D7-3 transport.

### J-11 — Voice quick-prompt

**Persona:** on-the-go reviewer · **Trigger:** mic FAB

**UX ACs:**
1. On-device transcription is the default; cloud dictation requires explicit
   opt-in (stated in Settings next to the toggle).
2. Transcription shows edit-before-send as the default posture; send routes
   through the standard composer pipeline (queue/steer semantics intact).
3. Audio never persists beyond the session; the transcript becomes a normal
   DCB-audited prompt.
4. The mic affordance is reachable one-handed from workflow detail and Inbox.

**Implements:** D7-5 (owns).

### J-12 — Emergency terminal (remote PTY takeover)

**Persona:** power user · **Trigger:** "I need to run one command now"

**UX ACs:**
1. Default remote terminal is read-only tail — always available, never requires a
   lease.
2. Takeover explains the effect (provider writes pause at next boundary) before
   confirmation; the lease releases on disconnect or explicit release; takeover
   is audited and visible on the desktop terminal header ("held by iPhone").
3. The mobile terminal is readable at phone width; landscape supported.
4. No lease → no writes: the write path is structurally impossible without the
   lease (single-writer invariant, D7-6 protocol).

**Implements:** D7-6 (owns).

### J-13 — CLI ↔ Desktop handoff (same session, two surfaces)

**Persona:** terminal-first power user · **Trigger:** `/desktop` or "Open in
terminal"

**UX ACs:**
1. `/desktop` in the TUI opens the desktop window on the exact same daemon
   session (workflow, scroll position preserved by canvas state).
2. "Open in terminal" from the desktop attaches the TUI to the same session;
   PTY writer-lease rules apply (J-12 semantics).
3. Neither direction ever spawns a second divergent session of the same workflow.
4. The handoff works with the desktop app closed (launches) and open (focuses).

**Implements:** D1/D5 (transport), D6-5 (focus-flow polish), D7-6 (lease
mechanics).

### J-14 — Scratch promotion (idea → project)

**Persona:** solo engineer · **Trigger:** scratch workflow grew real

**UX ACs:**
1. Promotion is offered wherever the scratch context appears; the flow states
   target dir, git-init vs. push-remote, and the move (not copy) semantics.
2. Failure leaves the scratch untouched with the daemon's error verbatim.
3. Promotion is reversible within 24 h from the action history; the projection
   re-tags the workflow's project (immutable events untouched).
4. The promoted project appears in the switcher with a healthy chip after the
   daemon registers it.

**Implements:** D6-1 (discover/affordance), D5 (switcher), D2 (registry).

### J-15 — Keyboard-only full loop

**Persona:** accessibility / power users · **Trigger:** always

A user completes J-02 → J-03 → J-04 entirely by keyboard (and SR on the desktop
path).

**UX ACs:**
1. F6 cycles the five regions with announcement; Esc pops up a level; no traps.
2. The decision loop (focus inbox → select card → open decision → accept/revise →
   receipt notice) is completable with zero pointer use, verified by an automated
   keyboard-only e2e script.
3. Screen-reader announcements for the loop follow the 3-verbosity engine at each
   setting (quiet announces the decision; standard adds state; verbose narrates).
4. Focus restoration is exact: closing the palette/dial popover returns focus to
   the invoking element.

**Implements:** D6-5 (focus flows), D6-6 (owns the SR/keyboard gates).

---

## 4. UX Acceptance Criteria → Story Cross-Reference Matrix

| Journey | D6-1 | D6-2 | D6-3 | D6-4 | D6-5 | D6-6 | D7 (which) |
|---|---|---|---|---|---|---|---|
| J-01 first run | **owns** | dial defaults | — | account health UI | empty states | welcome a11y/i18n | — |
| J-02 inbox triage | — | badge semantics | decision preview | chain line on card | **owns** | SR/list a11y | D7-4 mobile inbox |
| J-03 decide | — | why-line | **owns** | — | focus flows | card a11y | D7-4/D7-5 |
| J-04 revise loop | — | — | **owns** | — | — | composer a11y | D7-4 diff review |
| J-05 time-travel | — | — | lineage ring | — | **perf/focus** | scrubber a11y | — |
| J-06 mid-run dial | — | **owns** | — | — | toast flows | dial a11y | D7-5 policy from mobile |
| J-07 quota failover | — | — | — | **owns** | honest states | meter a11y | D7-4 widgets |
| J-08 pairing | — | — | — | — | — | pairing a11y | **D7-1** |
| J-09 phone decision | — | — | shared card | — | — | 44px targets | **D7-4/5** |
| J-10 offline queue | — | — | — | — | honest states | queue a11y | **D7-5** |
| J-11 voice | — | — | — | — | — | mic a11y | **D7-5** |
| J-12 PTY takeover | — | — | — | — | — | terminal a11y | **D7-6** |
| J-13 CLI↔Desktop | — | — | — | — | focus polish | — | D7-6 lease |
| J-14 scratch promote | **owns** | — | — | — | reversibility | — | — |
| J-15 keyboard loop | — | dial kbd | card kbd | — | **owns** | **owns** | D7-4 |

---

## 5. Interaction Prototype Backlog

Clickable/HTML prototypes pinned before implementation of `prototype-first`
journeys (built in `docs/design/prototypes/<id>/`, one static page each, token
accurate — reusing `packages/design-tokens` output; zero app dependencies):

| ID | Prototype | Pins | Journey | Story gate |
|---|---|---|---|---|
| P-01 | First-run wizard flow | discovery states, dial intro | J-01 | D6-1 pre-work |
| P-02 | Inbox card + reversible actions + snooze menu | action contract, conflict ask, undo chip | J-02 | D6-5 pre-work |
| P-03 | DecisionCard + revise-with-notes + lifecycle ring | the decision/revise loop anatomy | J-03/J-04 | D6-3 pre-work |
| P-04 | Autonomy Dial popover + mid-run toast | ticks, effect summary, toast copy | J-06 | D6-2 pre-work |
| P-05 | Account switcher + chain builder + failover banner | chain drag, ContextHandoff inspect | J-07 | D6-4 pre-work |
| P-06 | Timeline + scrubber + fork view | density ribbon, read-only banding | J-05 | D6-5/D5 review |
| P-07 | Mobile pairing + decision deep link (frame mock) | SAS compare, phone decision | J-08/J-09 | D7-1/D7-4 review |
| P-08 | Empty & error states gallery | every surface's honest states | global | D6-5 review |

Prototype acceptance: a stakeholder walkthrough of the journey completes without
narration; keyboard-only pass succeeds; contrast checks pass on both themes.

---

## 6. Accessibility Gates (DoD blockers for every D6/D7 UX story)

1. **Contrast**: WCAG 2.1 AA verified (CI suite) on both built-in themes + any
   theme the story touches; state colors verified with icons+text (not color
   alone).
2. **Keyboard**: the story's flows pass the keyboard-only e2e script; F6/Tab/Esc
   contract intact; focus restoration verified.
3. **Screen reader**: the story's state transitions announce per the
   3-verbosity engine at each level (automated announcement-snapshot tests);
   `assertive` used only for decision-required/error.
4. **Motion**: no new motion outside the token set; `prefers-reduced-motion`
   verified for every animated affordance the story adds.
5. **Touch** (mobile-facing stories): all interactive targets ≥ 44 × 44 px
   (automated layout audit).
6. **i18n**: no new inline strings (CI lint); new strings land in the catalog
   with pseudo-loc layout pass.
7. **Honest states**: every async/lazy/unknown path the story introduces renders
   an explicit state (review checklist item, not vibes).

---

## 7. Design Review & Sign-off

- Each D6 story's plan lists the prototypes it must walkthrough (§5) — a design
  review note (findings + resolutions) is committed beside the story before
  implementation starts.
- Component-catalog changes (new primitive, anatomy/state change) require a PR
  that updates [DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md)
  in lockstep (governance rule §7 of that doc).
- Journey changes (new journey, AC changes) update this index in the same PR —
  the index is the contract, stories cite it rather than restating it.
