# Story D7-5: Push, Live Activities, Voice & Offline Prompt Queue

Status: drafted

## User Story

As an **on-the-go reviewer who wants to know the moment something needs me —
and to act even from a lock screen, a subway, or a car**,
I want **content-free push (APNs/FCM) that wakes the app for E2EE sync, iOS
Live Activities + Lock-Screen widgets and Android Live Updates showing
workflow/decision/quota state, an on-device Voice Quick-Prompt with
edit-before-send, and a durable idempotent Offline Prompt Queue with honest
delivery states**,
So that **I get glanceable live state and one-tap decisions without the push
provider or relay ever seeing content, I can dictate a steering prompt safely
(transcribed on-device), and everything I queue offline delivers exactly-once
with truthful state — never silently dropped, never silently "sent", never
double-applied.**

## Priority

P1 — the always-with-you layer: D7-4 works when opened; D7-5 makes the phone
come to the user (notifications, live state, voice, offline). Not blocking
the v1.0 companion's core loops, but blocking the "on-the-go reviewer"
persona's full promise (PRODUCT-SPEC §2).

## Scope

**In scope:**

- **APNs/FCM integration (generic push triggers)**: daemon-registered push
  tokens; content-free trigger payloads (`{t, id, s}`); wake → E2EE sync →
  local notification rendering; per-category user toggles + quiet hours;
  critical/time-sensitive presentation opt-in for always-escalate
  approvals.
- **iOS Live Activities** (Dynamic Island + Lock Screen) for the three
  activity types (workflow progress, decision pending, quota failover) +
  App-Intent actions (Accept from the activity); **Lock-Screen/Home-Screen
  widgets** (decisions/workflows/quota) reading the local cache.
- **Android Live Updates** (plus notification-action fallback for older
  versions) for the same three types; **app widgets** mirroring the iOS set;
  Material You theming within the contrast gate.
- **Notification templates & deep links**: the MOBILE §7 template table
  (local rendering after sync), coalescing per workflow/state-class, badge
  = pending decisions.
- **Voice Quick-Prompt**: hold-to-talk mic FAB, on-device transcription
  (Apple Speech / Android SpeechRecognizer on-device; cloud dictation
  behind explicit opt-in), edit-before-send default, routes through the
  composer pipeline (queue/steer semantics).
- **Offline Prompt Queue (the engine)**: durable local store, six-state
  taxonomy (`queued-local → sending → delivered → acked | failed |
  superseded`), idempotent replay oldest-first (commandId), conflict
  rendering, edit/replace until `sending`, queue list UI (Settings + inline
  chips), relay-hold integration (D7-3's hold states fold into the same
  taxonomy).

**Out of scope:**

- The relay's hold mechanics (D7-3 — consumed here).
- The push *provider* accounts beyond integration wiring (APNs certs,
  Firebase project setup = ops checklist, not code).
- Remote PTY (D7-6) and the app shell (D7-4).
- Translating voice into anything but prompts (no voice-driven navigation
  in v1).

## Acceptance Criteria

1. **Content-free triggers, end to end.** APNs/FCM payloads contain only
   `{t, id, s}` (type, opaque id, seq hint) — verified by payload capture
   in the shared suite; on wake, the app syncs over E2EE and renders
   notifications locally; a failed sync renders "workstation needs you —
   reconnect to see details" (honest, no content guessing).
2. **Notification templates.** The five categories (decision, escalation,
   quota failover, PR/CI, workflow done) render per the MOBILE §7 table
   with actions (Android direct actions; iOS in-app after unlock) and deep
   links landing on the exact object; per-category toggles + quiet hours
   work; badge = pending decisions only.
3. **Coalescing.** A burst of N events on one workflow yields at most one
   notification per state-class per workflow (rate-limited locally);
   critical (always-escalate decision) notifications bypass quiet hours
   only when the user opted into time-sensitive presentation.
4. **iOS Live Activities.** The three activity types render/update/end
   correctly: progress (phase/percent/provider, stale-rate-limited
   updates), decision-pending (with Accept/Revise App Intent actions),
   failover; a decision resolved anywhere ends the activity on next sync;
   deep links land on the exact object.
5. **iOS widgets.** Decisions/workflows/quota widgets read the local cache
   with honest staleness ("3m ago"); tap deep-links work cold; refresh on
   foreground/background sync, never speculative.
6. **Android Live Updates.** The same three types over the Live Updates
   API (with the notification fallback for older versions — actions work
   in both paths); update cadence + coalescing match the iOS rules.
7. **Voice Quick-Prompt.** Hold-to-talk from the mic FAB (workflow detail +
   Inbox); release → on-device transcription displayed with
   edit-before-send as the default posture; send routes through the
   composer pipeline with queue-vs-steer semantics intact; cloud dictation
   requires an explicit Settings opt-in with its privacy trade-off stated.
8. **Voice privacy.** No audio persists beyond the session; the transcript
   becomes a normal DCB-audited prompt; the opt-in state is inspectable in
   Settings.
9. **Queue engine.** Prompts composed offline persist durably (survives
   app restart/OS reboot); states render the exact six-state taxonomy;
   replay is oldest-first, at-most-once (commandId); edit/replace until
   `sending`; deletion is local-only and always offered.
10. **Honest conflicts.** A queued decision superseded by another surface
    (e.g. desktop accepted at 14:02) renders `failed` with the conflict
    reason from the receipt/conflict contract — never a silent drop, never
    a double-apply (the end-to-end at-most-once test).
11. **Relay-hold folding.** Frames held at the relay (D7-3) appear in the
    same queue UI with `held` semantics until delivered; expiry receipts
    render `failed: expired — not delivered`.
12. **Wake-path reliability.** Push wake → E2EE sync → local render
    completes ≤ 5 s p95 on a warm app; cold-start wake ≤ 10 s p95
    (device-farm measured); missed pushes recover via the next sync (the
    cursor is the truth, the push is an accelerator).
13. **A11y & i18n.** Notification/activity/widget strings externalized and
    announced; voice flow is fully operable with SR (labels, states);
    quiet-hours/toggle UI passes the 44 px + announcement gates.

## Dependencies

- **D7-4** — the app shell, sync layer, command layer, queue *interface*
  (this story implements the engine behind it), deep-link routes.
- **D7-2/D7-3** — transport + relay hold states; the wake-trigger path
  (relay's content-free triggers land on this story's APNs/FCM wiring via
  the daemon's registered sender).
- **D2/D3/D4** — event families driving categories (decisions, failovers,
  PR/CI, workflow completion); the daemon's push-sender registration
  surface.
- **D6-6** — string catalog + announcement contracts (mobile event
  families extension).
- **External** — Apple dev program (APNs, ActivityKit, WidgetKit, App
  Intents), Firebase (FCM); device farm for the wake-path measurements.
- **Design corpus** — MOBILE-COMPANION-UX §4 (activities/widgets), §5
  (voice + queue), §7 (templates table — authoritative), DESIGN-STORIES
  J-09/J-10/J-11, §6 gates.

## Estimated Effort

7–9 days

## Dev Notes

- **The push is an accelerator, the cursor is the truth** (AC12): every
  notification decision is made *after* E2EE sync, from projection state —
  never from the push payload. This keeps the content-free principle and
  the honest-state contract aligned by construction.
- Live Activity updates ride the same coalescing as notifications (one
  update per state-class per workflow; the daemon batches — D7-3's wake
  cooldown is the server-side twin of this rule).
- App Intent actions (Accept/Revise from the Lock Screen) execute through
  the same `useRemoteCommand` path (receipts, conflicts) — a lock-screen
  accept that races a desktop accept must land in the honest conflict
  state, not a mystery.
- On-device transcription quality varies; edit-before-send is the product
  answer (never auto-send voice). The mic FAB's affordance must make
  "review before send" visually obvious.
- The queue's durability is tested by process death (the suite kills the
  app between enqueue and replay); "durable" means reboot-survivable, not
  "usually fine".
- APNs/FCM token registration happens post-pairing (the daemon needs the
  token bound to the device identity — never before approval; D7-1's
  registry carries it via the keychain-backed config, not SQLite).
- Widget staleness is a feature: the widget shows its data age; widgets
  never render unknown states as zeros (the QuotaBar contract).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
