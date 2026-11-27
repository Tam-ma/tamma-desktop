# Implementation Plan — Story D7-4: Expo Mobile Companion — Inbox, Workflows, Diffs & Cost

## Scope & Deliverable

When this story is done, `apps/mobile` is the 5-tab companion: the Expo app
shell (tab bar, deep-link router, RN theming with the Material You gate,
connection header), the **cache-first sync architecture** (local store keyed
by seq cursor; screens never touch the wire), and the five tabs — **Inbox**
(DecisionCard twin + idempotent accept/revise + escalate-later), **Workflows**
(live feed + detail + steer/stop + syntax-highlighted diff review with chunked
payloads), **Issues** (backlog + compact lineage + the launcher with confirm),
**Cost** (quota/budget/failover/credit twins), **Settings** (devices/revoke,
dial edit, toggles, privacy statement, queue list). Share-sheet intake and
the remote-command confirmation sheets land here; D7-1's pairing module
mounts; D7-5/D7-6 consume the shell.

## Pre-Reading

- `docs/stories/epic-D7/story-D7-4/D7-4-expo-mobile-companion-inbox-workflows-diffs-and-cost.md`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md` §3 (per-tab blueprints —
  authoritative), §6 (commands, intake), §8 (connection)
- `docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md` §2.2 (RN tokens), §3.3
  (Material You), §4 twins, §6 (a11y)
- `docs/design/DESIGN-STORIES.md` J-09/J-10, §6 gates
- `docs/architecture/SYSTEM-DESIGN.md` §3 (apps/mobile layout), §5
  (subscription partitioning, frame bounds)
- `docs/spec/PRODUCT-SPEC.md` §3.4, §5
- Sibling plans: D7-1 (pairing module), D7-2 (connection manager +
  transports), D7-3 (relay + holds), D6-3/D6-4 (twins + harness), D6-6 (RN
  audit + announcements), D7-5/D7-6 (consumers)

## Design Decisions

- **D1 — Cache-first sync layer, screens never fetch.**
  `apps/mobile/src/sync/` owns the wire: subscriptions per projection
  (inbox rows, workflow summaries, quota windows, lineage reads) land in
  the local store (Expo SQLite + MMKV for hot values), screens subscribe
  to the store. Offline = the store + staleness; sync = cursor resume
  (D7-2). This single decision delivers AC2/AC12 structurally.
- **D2 — Diff chunking contract.** `diff.summary(workflowId)` → per-file
  stats; `diff.hunks(fileId, cursor)` → bounded hunks (≤ 256 KiB frames,
  cursor-paged). Summary-first render, hunks on expand (AC6). The
  contract lands in `packages/contracts` (daemon side is D2's diff
  projection + D7-2's frame layer — lockstepped seam, fake implementation
  until the daemon plan lands it).
- **D3 — Command layer with receipts.** `useRemoteCommand` wraps every
  mutation (`decision.respond`, `workflow.stop`, `workflow.steer`,
  `provider.instance.switch`, `policy.dial.set`, `workflow.launch`):
  `commandId` discipline (D7-1/D7-2), receipt/conflict/queued states,
  confirmation-sheet integration for the friction set (AC10). One wrapper,
  every screen — same as the desktop's dispatch-wrapper pattern.
- **D4 — Twin gaps flow back, not around.** Any anatomy/state gap in the
  `ui-shared` twins discovered while building screens is fixed in the twin
  + fixture in the same PR (the D6-3/D6-4 governance rule) — no local
  forks in `apps/mobile`.
- **D5 — Router with cold deep links.** Expo Router (file-based) with the
  `tamma://` scheme; the route matrix test drives cold (killed) and warm
  entry for every MOBILE §3 route. Notification/banner entry points
  (D7-5) will use the same routes — they're first-class, not an
  afterthought.
- **D6 — Offline mutations render the queue taxonomy.** Until D7-5's queue
  engine lands, mutations attempted offline render an honest "queued on
  phone" state via the same queue *interface* this story defines
  (`PromptQueueApi`) with a local-only implementation (persist, replay
  naive, dedupe by commandId) — D7-5 replaces the engine, the interface
  and states survive (the six-state taxonomy is the contract).
- **D7 — Announcements via the shared engine.** The RN binding of D6-6's
  announcer (AccessibilityInfo announceForAccessibility wrapper) consumes
  the same coverage fixture; this story extends the fixture with mobile
  event families (route changes, sync states, command receipts) —
  lockstep note in D6-6's plan (its canary test expects the extension).

## Implementation Steps

1. **CREATE `apps/mobile/` scaffold** — Expo (managed workflow + config
   plugins for the camera/QR + secure store), Expo Router structure,
   theme provider (RN tokens + Material You gate + fallback note), the
   connection header (`ConnectionStatusDot` twin + last-synced).
2. **CREATE `apps/mobile/src/sync/`** — the cache-first layer (D1): local
   store schema (projections keyed by seq), subscription manager (rides
   D7-2's `Connection`), reconciliation swap logic with stable keys,
   staleness clock, "sync now" override.
3. **CREATE `packages/contracts/src/rpc/mobile-reads.ts`** — the read
   contracts (inbox rows, workflow summaries, issue backlog + lineage
   compact, quota windows, diff summary/hunks — D2) + the
   `PromptQueueApi` interface (D6).
4. **CREATE `apps/mobile/src/commands/useRemoteCommand.ts`** (D3) + the
   confirmation-sheet component (friction set with effect copy).
5. **CREATE the five tabs** (`apps/mobile/src/tabs/…`): Inbox (DecisionCard
   list + detail + revise composer), Workflows (feed + detail + diff
   review screens), Issues (list + detail + launcher), Cost (widgets grid
   + handoff inspect + credits), Settings (devices + dial + toggles +
   privacy + queue list) — mounting the `ui-shared` twins throughout.
6. **CREATE `apps/mobile/src/intake/ShareIntake.tsx`** — share-sheet module
   (destination picker + queue-state render + blob upload path with
   up-front size limits).
7. **MOUNT `features/pairing`** (D7-1) as the onboarding entry + Settings
   device management; wire device revoke + the revoked-state explainer.
8. **CREATE the navigation/announcements wiring** — route matrix
   registration, back-stack contracts (AC12's exact-return in J-03 mobile
   half), SR announcements on route + sync + command events (D7).
9. **CREATE tests** (below) + the P-07 mobile-frame walkthrough note
   (`story-D7-4/design-review.md`).

## Data & Schemas

- **Phone-local (Expo SQLite/MMKV):** projection caches (inbox rows,
  workflow summaries, issue/lineage compact, quota windows, diff
  summaries), the queue table (`PromptQueueApi`: `{commandId, kind,
  payload, state, createdAt, updatedAt, lastError?}` — the six states),
  staleness stamps, theme + settings. Device keys + host pin stay in
  SecureStore (D7-1).
- **Wire:** step 3's read contracts + the existing D2/D6-3/D6-4 command
  contracts; frames bounded per D7-2.
- **Daemon:** the diff chunking seam (D2) — lockstepped; fakes until
  landed.

## Events

- **Consumed (via the sync layer):** the full projection families the tabs
  render — `TASK.*`/`APPROVAL.*`, `WORKFLOW.*` summaries, `DOCUMENT.*`
  (lineage compact), `PROVIDER.USAGE.*`/`PROVIDER.FAILOVER.*`/
  `QUOTA.CREDIT.*`, `DEVICE.*`, `TRANSPORT.*`, `POLICY.CHANGED`.
- **Caused (via commands):** the same event families the desktop causes —
  decisions, stops/steers, switches, dial edits, launches (all receipted,
  `surface: 'mobile'` tag where supported).
- **Emitted client-side:** none (the queue is local state until D7-5's
  engine publishes it).

## TDD Test Plan

Jest + React Native Testing Library for screens; the RN audit harness
(D6-6) for targets; Detox (or Maestro) for the deep-link + e2e flows.

- **`route.matrix.test.ts`** — every deep-link route × cold/warm lands on
  the exact object; back-stack returns to origin. **AC1.**
- **`sync.cache-first.test.ts`** — tabs render ≤ 300 ms from a seeded
  cache (measured, fake transport); staleness clock renders "3m ago";
  reconciliation swaps state preserving scroll (stable keys, virtualized
  list positions). **AC2.**
- **`InboxTab.test.tsx`** — decision anatomy fields; accept → receipt
  render; conflict notice (fixture) "already decided by desktop at
  14:02"; always-escalate distinct + not bulk-actionable; escalate-later
  snooze states; empty state contextual. **AC3.**
- **`ReviseComposer.mobile.test.tsx`** — required notes, finding prefill,
  payload shape identical to D6-3's fixture; submitted notes re-render
  from the store (persistence mobile half). **AC4.**
- **`WorkflowsTab.test.tsx`** — summary-delta in-place updates; live pill
  changes only on state change; 500-card virtualization scroll at 60 fps
  (harness measurement). **AC5.**
- **`DiffReview.test.tsx`** — summary-first; expand → chunked hunks
  (fake transport asserts ≤ 256 KiB requests + cursor use);
  syntax-highlight smoke; comment → revise payload shape; read-only
  banding honored. **AC6.**
- **`IssuesLauncher.test.tsx`** — backlog + search; lineage compact;
  launcher confirm names issue + kind; dispatch carries commandId;
  no-dispatch-on-cancel. **AC7.**
- **`CostTab.test.tsx`** — widget twins' states (live/unknown/exhausted);
  failover trail + ContextHandoff paginated inspect; redemption receipt;
  hatched-unknown assertions. **AC8.**
- **`SettingsTab.test.tsx`** — device list live state + revoke feedback;
  dial edit → policy command + receipt; toggles persist; privacy
  statement renders from the versioned doc fixture; queue list renders
  states. **AC9.**
- **`RemoteCommands.test.tsx`** — stop/steer/switch confirmation sheets'
  effect copy; idempotent replay returns original receipt; failure
  renders the daemon's reason verbatim. **AC10.**
- **`ShareIntake.test.tsx`** — destination picker explicit; queue state
  rendered; oversize file refused up-front with the limit stated.
  **AC11.**
- **`OfflineTolerance.test.tsx`** — transport offline: tabs render cached
  + offline dot; mutation → queued-local state (the local queue impl);
  nothing optimistic. **AC12.**
- **`mobile.a11y.test.tsx`** — RN layout audit (44 px) green across tabs;
  announcement coverage (extended fixture) at three verbosity levels;
  strings lint green. **AC13.**
- **`companion.e2e.ts` (Detox/Maestro)** — paired (harness) phone:
  notification-less happy loop — inbox → accept → receipt; workflows →
  diff expand → comment; launcher → confirm; offline toggle → queued
  state; deep links cold. **J-09/J-10 e2e gate.**

## Definition of Done (DoD)

| AC | Satisfied by step(s) | Verified by |
|---|---|---|
| 1 5-tab shell + deep links | 1, 5, 8 | `route.matrix.test.ts` |
| 2 instant-from-cache + reconciliation | 2 | `sync.cache-first.test.ts` |
| 3 inbox decision loop | 5 | `InboxTab.test.tsx` |
| 4 mobile revise-with-notes | 5 | `ReviseComposer.mobile.test.tsx` |
| 5 workflows live feed | 5 | `WorkflowsTab.test.tsx` |
| 6 diff review | 5, 3 | `DiffReview.test.tsx` |
| 7 issues + launcher | 5 | `IssuesLauncher.test.tsx` |
| 8 cost & quota widgets | 5 | `CostTab.test.tsx` |
| 9 settings & devices | 5, 7 | `SettingsTab.test.tsx` |
| 10 remote commands with friction | 4 | `RemoteCommands.test.tsx` |
| 11 share-sheet intake | 6 | `ShareIntake.test.tsx` |
| 12 offline tolerance | 2, 3 | `OfflineTolerance.test.tsx` |
| 13 a11y & i18n | 1, 8 | `mobile.a11y.test.tsx`, strings lint |

## Risks & Mitigations

- **Diff chunking seam waits on D2.** Mitigation: fake transport with the
  contract shape (D2) — screens and tests are real, only the daemon side
  is stubbed until D2's plan lands it (lockstep MODIFY noted there).
- **Twin gaps discovered mid-build.** Mitigation: the flow-back rule (D4)
  + the contract harness keeps drift caught in CI, not in review.
- **Expo managed-workflow native constraints (share/camera/OTA).** 
  Mitigation: minimal native set (Pre-Reading list); native additions are
  store releases — the plan keeps the JS-only OTA lane clean.
- **Performance on low-end Android (virtualization + highlighting).**
  Mitigation: summary-first diff (D2's laziness), highlight in a worker/
  memoized pass, 60 fps harness measurement is a gate not a wish; worst
  case degrade = plain (unhighlighted) hunks with a notice — honest
  degradation beats jank.
- **Queue interface vs D7-5's engine mismatch.** Mitigation: the
  six-state taxonomy + `commandId` are pinned in both plans (D6); D7-5
  replaces the local-only implementation behind the same interface.

## Effort Breakdown

| Step(s) | Work | Days |
|---|---|---|
| 1–2 | scaffold + cache-first sync layer | 1.5 |
| 3–4 | read contracts + command layer + sheets | 1.0 |
| 5 | five tabs (screens + twins mounting) | 2.5 |
| 6–7 | share intake + pairing mount | 1.0 |
| 8–9 | routing/announcements + suites + e2e + P-07 note | 2.0 |
| **Total** | | **8.0** (story estimate: 8–10 days) |
