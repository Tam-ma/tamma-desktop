# Implementation Plan — Story D6-2: Autonomy Dial Status Bar & Mid-Run Policy UX

## Scope & Deliverable

When this story is done, the desktop shell has the **persistent status bar**
(DESKTOP §10, 28 px, non-hideable) with: the compact `AutonomyDial` + full dial
popover (70–100 slider, always-escalate tick marks + labels from D4's
action-catalog read model, live effect summary, per-document-type overrides with
jump-to-edit); the **non-hideable escalation badge** (pending-decision count,
deep-links the Inbox's first DecisionCard); the mid-run **`POLICY.CHANGED` toast**
(naming affected running workflows, next-gate re-read semantics); and the
truth readouts (transport/daemon dot, RSS, IPC latency heartbeat with
amber/red thresholds). Dial edits commit through `policy.dial.set` only, with
receipt-confirmed rendering. Quota/failover slots render honest `unknown`
shells until D6-4 lands their data.

## Pre-Reading

- `docs/stories/epic-D6/story-D6-2/D6-2-autonomy-dial-status-bar-and-mid-run-policy-ux.md`
- `docs/design/DESKTOP-UI-UX-DESIGN.md` §10 (status bar spec — authoritative),
  §14 (motion/perf), §13 (keyboard/F6)
- `docs/design/DESIGN-STORIES.md` J-06 (UX ACs), P-04 prototype, §2 invariants
  6/7, §6 gates
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §4.3 `AutonomyDial`, §4.21
  `ConnectionStatusDot`, §2 (tokens), §6.2 (announcement engine)
- `docs/spec/PRODUCT-SPEC.md` §3.1 (dial semantics — read-when-needed, never
  cached; always-escalate classes), §5 (latency budgets)
- `docs/architecture/SYSTEM-DESIGN.md` §5 (summary-level subscription
  partitioning), §7 (resource telemetry), §2 ADR-D2 (policy lives in the
  SQLite projections)
- Sibling plans: D5 (status bar slot, popover/toast framework, settings shell),
  D4 (policy store, `policy.dial.set`, `POLICY.CHANGED`, action-catalog read
  model, overrides), D6-1 (AutonomyDial primitive ownership), D6-3
  (DecisionCard deep-link target), D6-4 (QuotaBar/FailoverNotice data), D6-5
  (toast + focus restoration contract), D6-6 (announcer, string catalog)

## Design Decisions

- **D1 — The status bar is a summary-only subscriber.** It subscribes to
  `workflow.summary` deltas, the policy projection, `tasks_inbox.summary`
  (badge count), telemetry heartbeat, and transport state — never per-event
  streams. This keeps the always-on region O(1) regardless of event volume
  (SYSTEM-DESIGN §5; AC13).
- **D2 — One dial component, three homes.** `AutonomyDial` (compact + popover
  variants) lands in the shared component package exactly per the design-system
  spec §4.3. D6-1 may land it first (welcome intro); this story adds the
  status-bar compact form + popover chrome + override list. Whoever lands second
  consumes; no fork (same lockstep rule as D6-1's plan records).
- **D3 — Ticks and effect summary are read-model renders, one source.** The
  client fetches `policy.catalog` (D4 read model: action classes, each class's
  allowed-from level, per-type overrides, current dial) and renders ticks,
  summary, and override list from it. A consistency test asserts tick data and
  summary text derive from the same fetch (AC5). The client never encodes class
  names or thresholds.
- **D4 — Receipt-confirmed writes, no optimistic value.** `policy.dial.set`
  returns the daemon's confirmed value + event id; the UI shows `pending`
  (subtle, ≤ 50 ms typical) then the confirmed value. A failed write re-renders
  the old value with the daemon's error in the popover footer (honest, AC3).
- **D5 — Mid-run toast is event-driven, not write-driven.** The toast listens
  to `POLICY.CHANGED` events (any surface: status bar, wizard, mobile, CLI)
  and checks the running-workflow projection at event time: zero running →
  no toast; ≥ 1 → toast. This makes the toast honest for remote-originated
  changes too (mobile edit while desktop has workflows running — AC8's real
  case).
- **D6 — The badge is a projection count, not a UI counter.** Escalation badge
  count = `tasks_inbox` pending-decision projection for the user. Snooze
  changes card visibility only (the Inbox view's concern, D6-5) — the
  projection count is untouched, hence the badge survives snooze (AC10). The
  component's doc-comment states the invariant.
- **D7 — Toast framework shared with D6-5.** The toast system (queue,
  dedupe, dismiss, focus-safe) is specified in D6-5's plan; if D6-2 lands
  first, it lands the minimal queue + the contract, D6-5 generalizes. The
  `POLICY.CHANGED` toast is one registered template.
- **D8 — Latency heartbeat is a client measurement.** The connection manager
  pings (frame round-trip) every 2 s, computes rolling p95, exposes
  `ipc.latency` to the status bar; thresholds 50 ms/150 ms per the story. RSS
  readouts come from the daemon's telemetry stream (SYSTEM-DESIGN §7).

## Implementation Steps

1. **CREATE `apps/desktop/src/components/status/StatusBar.tsx`** — the 28 px
   region: layout slots (dial · badge · quota · transport · telemetry), region
   landmark `status-bar`, keyboard focus root; renders `ConnectionStatusDot`,
   telemetry readouts, and the quota shells (`QuotaBar` in `unknown` state —
   D6-4 swaps data in).
2. **CREATE/EXTEND `AutonomyDial`** in the shared component package (per
   design-system §4.3): compact variant (status bar) + popover variant
   (slider, ticks, summary, overrides). ARIA slider contract, verbosity-aware
   live announcements, keyboard operation (±1, ⇧±5, typed entry).
3. **CREATE `apps/desktop/src/features/policy/PolicyCatalogClient.ts`** —
   read-model fetch + invalidation on `POLICY.CHANGED` (ticks/summary/overrides
   refresh on next open, AC4); typed from the shared contracts package
   (`PolicyCatalog {dial, classes: {id, label, allowedFromLevel}[],
   overrides: {docType, value}[], effectTemplates}`).
4. **CREATE `apps/desktop/src/features/policy/DialPopover.tsx`** — popover chrome
   (snap-close, focus restoration to invoker), tick rendering with labels,
   effect-summary line (template from the string catalog, data from D3's fetch),
   override list + jump-to-edit deep link (Settings route, D5 seam).
5. **CREATE `apps/desktop/src/features/policy/useDialWrite.ts`** — wraps
   `policy.dial.set` with `pending/confirmed/error` states (D4); emits nothing
   client-side (the daemon's `POLICY.CHANGED` is the record).
6. **CREATE `apps/desktop/src/features/policy/PolicyChangedToast.tsx`** + toast
   registration: event-driven (D5), affected-workflow names from the
   `workflow.summary` projection at event time, "re-reads at next gate" copy,
   dismiss + audit-trail link (filters DCB Events tab to `POLICY.CHANGED`).
7. **CREATE `apps/desktop/src/components/status/EscalationBadge.tsx`** — count
   from `tasks_inbox.summary`; click → focus command (`inbox.focusFirstDecision`,
   shared with D6-3); doc-comment invariant (non-hideable); tray + window-title
   mirroring via the shell's tray service (D5 seam).
8. **CREATE `apps/desktop/src/features/telemetry/heartbeat.ts`** — ping loop,
   rolling p95, thresholds; render in StatusBar (amber/red + diagnostics action
   opening the diagnostics drawer).
9. **MODIFY the shell (D5 seams)**: register the status-bar region in the F6
   cycle and layout (it is the fifth region), the `⌘L` binding, and the
   `command.dial.open` palette entry.
10. **CREATE tests + strings** (below) + P-04 prototype walkthrough note
    (`story-D6-2/design-review.md`).

## Data & Schemas

- **No daemon schema changes.** Consumed: policy projection (D4), action
  catalog read model (D4), `tasks_inbox` summary, `workflow.summary`, transport
  + telemetry streams.
- **Wire additions (contracts package):** `PolicyCatalog` (above),
  `PolicyDialSetRequest {value: 70..100, surface: 'status-bar'|'welcome'|
  'mobile'|'cli'}`, `PolicyDialSetResponse {confirmedValue, eventId}`.
- **Client-local:** rolling latency window (ring buffer, 30 samples) —
  never persisted.

## Events

- **Consumed (projections):** `POLICY.CHANGED` (toast trigger + catalog
  invalidation), `TASK.*`/`APPROVAL.*` → `tasks_inbox.summary` count (badge),
  `WORKFLOW.*` summary deltas (running set for the toast),
  `DAEMON.TELEMETRY.SAMPLED` (RSS), transport state events.
- **Caused (daemon-side, via `policy.dial.set`):** `POLICY.CHANGED` with tags
  `{actor, surface}` and data `{field: 'dial'|'override'|'rules', oldValue,
  newValue}` — emitted by D4's command handler; this story's tests assert its
  presence/shape from the client-visible stream (AC9).
- **Emitted client-side:** none (UI-only).

## TDD Test Plan

Vitest + RTL; contract tests against fixtures; one Playwright shell-level test
for window-state enumeration.

- **`StatusBar.presence.test.tsx`** — renders in every window state fixture
  (maximized, compact width, each canvas mode, inspector collapsed/expanded);
  no prop/setting path hides it; ≥ 28 px height in all. **AC1.**
- **`AutonomyDial.test.tsx`** — slider semantics: value 70–100 clamps; arrows
  ±1 / ⇧±5; typed entry; ARIA min/max/now + live announcement snapshots at
  three verbosity levels; tick labels render from `PolicyCatalog` fixture;
  catalog change → ticks change on reopen without restart. **AC2/3/4/12.**
- **`DialPopover.test.tsx`** — ⌘L opens (≤ 80 ms budget asserted via mock clock);
  snap-close + focus restored to invoker; effect summary regenerated from
  catalog; overrides render + jump-to-edit link target; consistency test:
  summary text and ticks derive from the same fetch (spy). **AC4/5/6/7/13.**
- **`useDialWrite.test.ts`** — `pending → confirmed` renders confirmed value
  (no optimistic); failed write re-renders old value + daemon error in footer;
  request carries `surface: 'status-bar'`. **AC3.**
- **`PolicyChangedToast.test.tsx`** — event with 0 running workflows → no
  toast; ≥ 1 → toast within 200 ms of the event, naming workflows + re-read
  copy; remote-surface origin renders the same; dismiss + audit link; assertive
  vs polite announcement split. **AC8/12.**
- **`EscalationBadge.test.tsx`** — count mirrors projection; snoozing the
  decision's card (D6-5 mock) leaves the badge count unchanged; click focuses
  the first pending decision (focus command spy); count changes announce
  politely; theme/density fixtures don't affect presence. **AC10/12.**
- **`heartbeat.test.ts`** — rolling p95 computation; 49/51/149/151 ms →
  ok/amber/amber/red; diagnostics action present on red. **AC11.**
- **`PolicyCatalog.contract.test.ts`** — Zod round-trip; unknown class fields
  fail closed (class hidden from ticks, summary degraded honestly).
- **`dial.e2e.ts` (Playwright smoke)** — open popover → drag/type value →
  assert `POLICY.CHANGED` visible in the DCB Events tab filtered list; F6
  cycle includes the status bar region; budget: popover open ≤ 80 ms.
  **AC2/9/13.**
- **`strings.test.ts`** — zero inline literals in the feature tree.

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 non-hideable status bar | 1, 9 | `StatusBar.presence.test.tsx` |
| 2 dial always visible + popover | 1, 2, 4 | `DialPopover.test.tsx`, `dial.e2e.ts` |
| 3 continuous slider, receipt-confirmed | 2, 5 | `AutonomyDial.test.tsx`, `useDialWrite.test.ts` |
| 4 tick marks from read model | 3, 4 | `AutonomyDial.test.tsx` |
| 5 floor not visually lied about | 3, 4 | consistency test in `DialPopover.test.tsx` |
| 6 live effect summary | 3, 4 | `DialPopover.test.tsx` |
| 7 overrides + jump-to-edit | 4 | `DialPopover.test.tsx` |
| 8 mid-run toast | 6 | `PolicyChangedToast.test.tsx` |
| 9 audited changes | 5 | `dial.e2e.ts` (event in stream) |
| 10 non-hideable badge | 7 | `EscalationBadge.test.tsx` |
| 11 truth readouts | 1, 8 | `heartbeat.test.ts` |
| 12 a11y/keyboard/announcements | 2, 6, 7 | announcement snapshots across suites |
| 13 motion/perf | 1, 2, D1 | budget assertions in `DialPopover/e2e` |

## Risks & Mitigations

- **D4's policy read model name/shape drift.** Mitigation: `PolicyCatalog`
  contract + facade (same pattern as D6-1's D1); fail-closed rendering
  (unknown classes hidden, summary degraded with an honest notice).
- **Popover framework + toast framework land in D5/D6-5 in parallel.**
  Mitigation: this story depends on the minimal contracts (snap-close, focus
  restore, toast queue) and lands them itself if absent (D7), with lockstep
  notes in both plans.
- **Badge deep-link needs D6-3's DecisionCard focus command.** Mitigation: the
  focus command (`inbox.focusFirstDecision`) is a shell-level command id this
  story registers a stub for; D6-3 fills the handler — the badge's contract
  test runs against the stub + the real one when it lands.
- **IPC latency heartbeat noise (GC pauses, machine sleep) flapping the
  readout.** Mitigation: rolling p95 + hysteresis on threshold crossing
  (2 consecutive samples) — the readout must be calm, not twitchy.
- **`POLICY.CHANGED` from mobile/CLI arriving before D7's transport exists.**
  Fine: the toast is projection-driven; more origins simply appear later with
  zero client change (D5's design).

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | status bar + dial primitives | 1.0 |
| 3–5 | catalog client + popover + write hook | 1.0 |
| 6–7 | toast + badge | 0.75 |
| 8–9 | heartbeat + shell wiring | 0.5 |
| 10 | test suites + e2e + P-04 note | 1.0 |
| **Total** | | **4.25** (story estimate: 4–6 days) |
