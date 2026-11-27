# Implementation Plan — Story D7-5: Push, Live Activities, Voice & Offline Prompt Queue

## Scope & Deliverable

When this story is done, the companion comes to the user: **APNs/FCM
content-free triggers** wake the app for E2EE sync and render the five
notification categories locally (per-category toggles, quiet hours, coalescing,
decision badge, time-sensitive opt-in for always-escalate); **iOS Live
Activities** (Dynamic Island + Lock Screen, three types with App-Intent
actions) and **Lock-Screen/Home-Screen widgets**; **Android Live Updates**
(+ notification-action fallback) and app widgets; the **Voice Quick-Prompt**
(hold-to-talk, on-device transcription default, edit-before-send, explicit
cloud opt-in); and the **Offline Prompt Queue engine** behind D7-4's
`PromptQueueApi` — durable, six-state taxonomy, oldest-first at-most-once
replay, conflict honesty, relay-hold folding. Wake-path budgets measured on
the device farm.

## Pre-Reading

- `docs/stories/epic-D7/story-D7-5/D7-5-push-live-activities-voice-and-offline-prompt-queue.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §4 (activities/widgets specs),
  §5 (voice + queue taxonomy), §7 (notification templates — authoritative
  table)
- `docs/design/DESIGN-STORIES.md` J-09/J-10/J-11, §6 gates
- `docs/architecture/SYSTEM-DESIGN.md` §6.3 (content-free posture), §5
  (idempotency)
- `docs/spec/PRODUCT-SPEC.md` §3.4, §5
- Platform docs to verify at implementation: ActivityKit + WidgetKit + App
  Intents (iOS), Android Live Updates API + notification actions + widgets,
  Apple Speech / Android SpeechRecognizer on-device modes, APNs/FCM payload
  rules
- Sibling plans: D7-4 (shell, sync, command layer, queue interface),
  D7-2/D7-3 (transport + holds + wake triggers), D6-6 (strings/
  announcements), D2/D3/D4 (event families + push-sender registration)

## Design Decisions

- **D1 — Decide-after-sync.** The push handler's only job: wake →
  `Connection.sync()` → then evaluate projections → render/clear local
  notifications, update activities/widgets. Payload `{t, id, s}` is a hint,
  never content (AC1). Missed pushes self-heal at the next sync (cursor is
  truth) — the category renderer is idempotent over projection state.
- **D2 — One category renderer, three output surfaces.**
  `notify.evaluate(projections)` emits a normalized set of
  `UserVisibleUpdate {category, objectId, priority, coalesceKey}`; iOS
  notifications + Live Activities + widgets and Android equivalents are
  *renderers* of that set. Rules (coalescing, quiet hours, badge,
  time-sensitive) live once, in the evaluator — not per platform.
- **D3 — Queue engine behind D7-4's interface.** `PromptQueueEngine`
  implements `PromptQueueApi`: durable table (Expo SQLite), state machine
  (`queued-local → sending → delivered → acked | failed | superseded`),
  `commandId` dedupe, oldest-first replay on reconnect (subscribes to
  transport state), conflict mapping from receipt/conflict responses
  (AC10), relay-hold state folding (queries D7-3's hold-state API;
  `held → delivered` mirrors, `expired → failed: expired`). D7-4's
  local-only implementation is deleted on integration (lockstep MODIFY in
  its plan).
- **D4 — Voice is a prompt source, not a feature fork.** The mic flow ends
  in the standard composer pipeline (text + queue/steer choice +
  commandId); transcription is a UI step with edit-before-send enforced
  (no auto-send path exists in code). On-device engine default; the cloud
  opt-in is a Settings toggle whose privacy copy ships from the catalog.
- **D5 — Activity update cadence is projection-driven and rate-limited.**
  Updates fire on state-class changes only (phase transitions, decision
  arrival/resolution, failover) with a 30 s min-gap per activity —
  matching D7-3's wake cooldown; burst coalescing before any platform call.
- **D6 — Widget data = the cache + a staleness stamp.** Widgets read the
  same local store the tabs read (shared via app-group/container access);
  refresh triggers: foreground, background sync completion. No widget-side
  fetching logic.
- **D7 — Token registration post-approval.** Push token registration
  happens after pairing approval (bound to the device identity; stored via
  the keychain-backed config on the daemon side). Registration is
  re-asserted on token rotation with the same DPoP-bound command path.

## Implementation Steps

1. **CREATE `apps/mobile/src/notify/evaluate.ts`** — the normalized
   evaluator (D2): projection → `UserVisibleUpdate[]` with category rules,
   coalesce keys, quiet hours, badge, time-sensitive policy; unit-tested
   against projection fixtures (the rules table is the test).
2. **CREATE `apps/mobile/src/notify/push.ts`** — APNs (expo-notifications
   or native config plugin) + FCM registration (D7), token lifecycle, the
   wake handler (D1): sync → evaluate → dispatch to renderers.
3. **CREATE the iOS renderer** — local notifications (categories, actions,
   deep links), **Live Activities** via ActivityKit (three types,
   App-Intent actions routed through `useRemoteCommand`), update/end
   semantics (D5); the native module/config-plugin work (entitlements,
   Info.plist).
4. **CREATE iOS widgets** — WidgetKit (decisions/workflows/quota) reading
   the shared cache + staleness (D6); deep links cold-capable.
5. **CREATE the Android renderer** — Live Updates API for the three types
   + notification-action fallback (both paths through the evaluator's
   update set); app widgets (collection widget for workflows); Material
   You within the contrast gate.
6. **CREATE `apps/mobile/src/voice/QuickPrompt.tsx`** — hold-to-talk FAB,
   on-device transcription (platform engines; cloud opt-in toggle +
   privacy copy), edit-before-send screen, hand-off to the composer
   pipeline (D4).
7. **CREATE `apps/mobile/src/queue/PromptQueueEngine.ts`** (D3) — durable
   table + state machine + replay + conflict mapping + relay-hold folding;
   integrate as D7-4's `PromptQueueApi` implementation (delete the
   local-only one; lockstep MODIFY).
8. **CREATE the queue UI** — Settings queue list (states, edit/replace/
   delete, conflict reasons, expiry notices) + the inline "N queued" chip
   in composer contexts.
9. **CREATE tests + device-farm measurements** (below) + the notification/
   activity copy review against MOBILE §7 (strings catalog entries).

## Data & Schemas

- **Phone-local (durable):** queue table (D7-4's schema + engine fields:
  `lastError`, `relayHoldId?`), notification preference state, voice
  opt-in flag. Widget cache = the shared projection store.
- **Daemon:** push-sender registration (keychain-backed config: APNs/FCM
  credentials + per-device tokens bound to deviceId — never SQLite).
- **Wire:** no new contracts beyond D7-3's `WakeTrigger` + D7-4's queue
  interface; notification content is local-only by design.

## Events

- **Consumed (the evaluator's inputs):** decision/escalation/quota/PR-CI/
  workflow-completion projection deltas (the D2/D3/D4 families) — the
  same stream the tabs render.
- **Caused:** queue-driven commands replay through the standard command
  surface (receipted, `surface: 'mobile'`); nothing new.
- **Daemon-side (push path):** the daemon's trigger-sender emits opaque
  wake requests only (D7-3's wake-triggers contract) — no content events
  exist for push, by design.

## TDD Test Plan

Jest/RTL (logic + renderers against fixtures); device farm (or simulators +
headless harness where farm unavailable) for wake-path budgets; shared
payload-capture suite with D7-3.

- **`evaluate.test.ts`** — the rules table: five categories × states →
  expected update sets; coalescing (N-event burst → one per class per
  workflow); quiet hours + time-sensitive opt-in; badge = decisions only.
  **AC2/3.**
- **`push.wake.test.ts`** — wake → sync → evaluate → render (scripted
  transport); sync failure → "reconnect to see details" honest notice;
  payload contains only `{t, id, s}` (capture fixture, shared suite).
  **AC1.**
- **`live-activities.ios.test.ts`** — three types render/update/end from
  update sets; decision resolved anywhere ends the activity (next sync);
  Accept App-Intent routes through `useRemoteCommand` (receipt + race →
  conflict state); 30 s min-gap + state-class-only updates. **AC4.**
- **`widgets.test.ts`** — cache render + staleness stamps; cold deep links;
  unknown quota renders hatched, never zero. **AC5 (and Android twin).**
- **`live-updates.android.test.ts`** — both paths (Live Updates + fallback
  actions) render the same update sets; cadence/coalescing match. **AC6.**
- **`QuickPrompt.test.tsx`** — hold-to-talk → transcript → edit screen →
  composer handoff (queue/steer intact); no auto-send path exists (static
  check: no send call reachable from transcription without editor);
  cloud-opt-in gating + privacy copy. **AC7/8.**
- **`PromptQueueEngine.test.ts`** — durability across app kill (enqueue →
  kill → relaunch → replay); six-state transitions; oldest-first replay;
  at-most-once (commandId replay returns original receipt);
  edit/replace-until-sending; delete local-only. **AC9.**
- **`queue.conflicts.test.ts`** — desktop-resolved race → `failed` with
  the conflict reason from the receipt contract; relay expiry →
  `failed: expired`; no double-apply (end-to-end with the loopback
  daemon). **AC10/11.**
- **`relay-hold.folding.test.ts`** — hold states query → queue states
  (`held → delivered`, `expired → failed`); integration against
  miniflare (D7-3). **AC11.**
- **`wake-path.farm.ts`** — warm wake ≤ 5 s p95, cold ≤ 10 s p95 (measured
  on farm/simulators over 50 iterations); missed-push recovery via next
  sync (kill-push → sync → renders correctly). **AC12.**
- **`mobile-notify.a11y.test.tsx`** — notification/activity/widget strings
  externalized + announced (coverage fixture extension — lockstep with
  D6-6); voice flow SR-operable; toggles pass 44 px. **AC13.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 content-free triggers | 2 | `push.wake.test.ts` + shared capture |
| 2 notification templates | 1, 2, 3, 5 | `evaluate.test.ts`, renderer suites |
| 3 coalescing + quiet hours | 1 | `evaluate.test.ts` |
| 4 iOS Live Activities | 3 | `live-activities.ios.test.ts` |
| 5 iOS widgets | 4 | `widgets.test.ts` |
| 6 Android Live Updates + widgets | 5 | `live-updates.android.test.ts` |
| 7 voice quick-prompt | 6 | `QuickPrompt.test.tsx` |
| 8 voice privacy | 6 | static no-auto-send check + opt-in test |
| 9 queue engine | 7 | `PromptQueueEngine.test.ts` |
| 10 honest conflicts | 7 | `queue.conflicts.test.ts` |
| 11 relay-hold folding | 7 | `relay-hold.folding.test.ts` |
| 12 wake-path budgets | 2, 9 | `wake-path.farm.ts` |
| 13 a11y & i18n | 6, 8, 9 | `mobile-notify.a11y.test.tsx` |

## Risks & Mitigations

- **Platform API churn (ActivityKit/Live Updates shapes).** Mitigation:
  the evaluator/renderer split isolates platform code; verify current API
  shapes at implementation (Pre-Reading note); fallback paths are
  first-class (Android) and iOS activities degrade to notifications
  gracefully.
- **Push delivery unreliability (throttling, doze modes).** Mitigation:
  D1's decide-after-sync + cursor-as-truth; pushes are accelerators —
  missed ones heal; the farm test includes a missed-push scenario.
- **Queue vs relay-hold state duplication confusion.** Mitigation: one
  taxonomy (the six states), hold is an input folded in (D3's mapping
  table is the single translation), queue UI never shows two parallel
  states for one command.
- **On-device transcription availability/quality variance.** Mitigation:
  edit-before-send always; platform engine availability detected with an
  honest "on-device transcription unavailable" state (cloud opt-in
  offered then, never defaulted).
- **Background execution limits kill wake-sync on iOS.** Mitigation:
  BackgroundTasks budget used sparingly (sync-on-wake only); the farm
  measurements include background-mode runs; worst case = notification
  shows the honest "reconnect to see details" path (by design).

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | evaluator + push registration/wake | 1.5 |
| 3–5 | iOS activities/widgets + Android renderers | 2.0 |
| 6 | voice quick-prompt | 1.0 |
| 7–8 | queue engine + queue UI (+ D7-4 integration) | 1.5 |
| 9 | suites + farm measurements + copy review | 1.0 |
| **Total** | | **7.0** (story estimate: 7–9 days) |
