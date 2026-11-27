# Story D7-4: Expo Mobile Companion — Inbox, Workflows, Diffs & Cost

Status: drafted

## User Story

As an **on-the-go supervisor (away from my desk, often on one hand)**,
I want **an Expo React Native iOS/Android companion with the 5-tab app —
Inbox decision cards, Workflows live feed with syntax-highlighted diff review,
Issues backlog + workflow launcher, Cost & multi-account quota widgets, and
Settings/paired devices — all rendering instantly from local cache while
syncing over the E2EE transport**,
So that **I can triage decisions, watch workflows, review diffs, launch
pipelines, and monitor quota/cost from my phone with the same components,
mental model, and honesty contracts as the desktop — one-handed, offline-
tolerant, and accessible.**

## Priority

P0 — the mobile product itself: D7-1/D7-2/D7-3 built the security and
transport substrate for exactly this app; every mobile persona (PRODUCT-SPEC
§2) is served here. D7-5 (push/live activities/voice/queue) builds on its
shell.

## Scope

**In scope:**

- **`apps/mobile`** (Expo RN, iOS + Android): app shell, 5-tab bottom
  navigation, deep-link routes (`tamma://…`), local cache + reconciliation
  architecture, RN-safe theming (design tokens + Material You gate), and
  the honest connection header (`ConnectionStatusDot`).
- **Tab 1 Inbox**: DecisionCard list (the D6-3 RN twin), idempotent
  accept/revise with receipts/conflicts, escalate-later (SnoozeMenu twin),
  empty states, deep-link entry.
- **Tab 2 Workflows**: live feed (compact WorkflowCard twin + event-density
  sparkline), workflow detail (state, phase, provider chain, steer/stop),
  **diff review** (per-file +/- summary, expandable syntax-highlighted
  hunks — virtualized, 1 MiB-frame-respecting payloads), swipe between
  files.
- **Tab 3 Issues**: backlog list + search, issue detail with compact
  document lineage (DocumentCard/LifecycleRing twins), the workflow
  launcher (full pipeline / decompose only / ask orchestrator).
- **Tab 4 Cost**: quota widgets (QuotaBar/FailoverNotice/BudgetRing twins),
  multi-account grid, failover trail + ContextHandoff inspect, credit
  redemption (D6-4 twins).
- **Tab 5 Settings & Paired Devices**: device list + revoke, connection
  state + sync controls, autonomy dial (AutonomyDial twin — audited policy
  edit), notification toggles (state only; D7-5 wires behavior), relay
  privacy statement render, offline queue list (state rendering; D7-5 owns
  the queue engine).
- **Remote commands**: stop/steer/account-switch with confirmation sheets,
  idempotent receipts, honest conflict/failed states (MOBILE §6).
- **Share-sheet intake** (MOBILE §6.3): share text/URL/files → prompt draft
  targeting (workflow/issue/scratch) with explicit destination + delivery
  state.
- The pairing flow mounting (D7-1's module) + onboarding shell.
- **A11y**: 44 px targets, SR announcements via the shared engine's RN
  binding, externalized strings (the D6-6 contracts).

**Out of scope:**

- Push notifications, Live Activities/Live Updates, voice, the offline
  queue *engine* (D7-5 — this story renders queue states it publishes).
- Remote PTY terminal (D7-6).
- Tablets/adaptive layouts beyond responsive width (v1: phone-first).
- Desktop surfaces (D5/D6).

## Acceptance Criteria

1. **5-tab shell + deep links.** Bottom tab bar (badge-bearing) with the
   five tabs; every deep-link route (`tamma://inbox`, `…/decision/<id>`,
   `…/workflows`, `…/workflow/<id>`, `…/workflow/<id>/pr`, `…/issues`,
   `…/cost`, `…/settings`) lands on the exact object, cold or warm —
   pinned by a route test matrix.
2. **Instant-from-cache.** Every tab renders from the local cache in
   ≤ 300 ms while syncing in background; staleness is visible ("3m ago"
   + sync indicator), never hidden; reconciliation swaps state without
   scroll-position loss (stable keys).
3. **Inbox decision loop.** The DecisionCard twin renders the full anatomy
   (why-me, severities, diff link, actions); accept/revise carry
   `command_id` and render the daemon receipt or the honest conflict
   ("already decided by desktop at 14:02"); always-escalate variant is
   visually distinct and never bulk-actionable.
4. **Revise-with-notes on mobile.** The inline note composer works
   identically to desktop (required notes, finding prefill); submitted
   notes render later from the store on both platforms (the D6-3
   persistence test's mobile half).
5. **Workflows live feed.** Compact workflow cards stream `workflow.summary`
   deltas over the transport; state changes update in place; the live
   state pill changes only on state change (no perpetual animation);
   virtualization sustains 60 fps scrolling with 500 cards.
6. **Diff review.** Per-file +/- summaries render first; expanding a file
   shows syntax-highlighted hunks (virtualized, word-wrap off, horizontal
   scroll); payloads respect the 1 MiB frame ceiling via delta chunking
   (D7-2); commenting feeds the same revise-notes payload shape (D6-3);
   read-only banding in scrub/pinned contexts is honored.
7. **Issues + launcher.** Backlog list + search; issue detail renders the
   compact lineage; the launcher's three intents dispatch through the
   orchestrator channel with an explicit confirm step naming the target
   (issue + workflow kind) — auditable dispatches, no accidental
   pipeline starts.
8. **Cost & quota widgets.** The D6-4 twins render live usage windows,
   budget ring, failover trail, ContextHandoff inspect (paginated), and
   credit redemption with receipts; unknown states are hatched, never
   zero.
9. **Settings & devices.** Device list with live transport/last-seen +
   revoke (immediate feedback per D7-1); autonomy dial edit goes through
   the same policy command with receipt + `POLICY.CHANGED` audit;
   notification toggles persist state; the relay privacy statement
   renders from the versioned doc.
10. **Remote commands with friction.** Stop/steer/account-switch render
    confirmation sheets stating effects (worktree kept, resume supported;
   lease semantics not implied); execution is idempotent with receipts;
   failures show the daemon's reason verbatim.
11. **Share-sheet intake.** Sharing text/URL/files opens the intake sheet
    with explicit destination (workflow/issue/new scratch) and honest
    local queue state (D7-5's taxonomy); files upload via the blob path
    with size limits stated up front (no silent refusal after send).
12. **Offline tolerance.** With the transport offline, all tabs render
    cached state with the offline dot + staleness; mutations surface the
    queued-local state (rendered from D7-5's queue when it lands; until
    then, honestly disabled with reason — no optimistic lies).
13. **A11y & i18n.** 44 px targets pass the RN layout audit; SR
    announcements ride the shared engine (D6-6's coverage fixture
    extended with the mobile event families); all strings externalized;
    Material You passes the contrast gate or falls back with the
    Settings note.

## Dependencies

- **D7-1/D7-2** — pairing module + connection manager/transport (the app
  mounts and consumes).
- **D7-3** — relay path + hold states (integrated via the transport).
- **D6-3/D6-4** — the RN component twins (DecisionCard, DocumentCard,
  LifecycleRing, QuotaBar, FailoverNotice, BudgetRing, ProviderAccountChip,
  SnoozeMenu, WorkflowCard, StatePill).
- **D6-6** — the a11y/i18n contracts + RN audit runner.
- **D2/D3/D4** (via the wire contracts) — summaries, inbox rows, lineage
  reads, quota projections, policy command, orchestrator channel.
- **D7-5/D7-6** — later consumers of this shell.
- **Design corpus** — MOBILE-COMPANION-UX §3 (authoritative per-tab specs),
  §6 (commands/intake), §8; DESIGN-SYSTEM §2.2/§3.3 (RN tokens, Material
  You); DESIGN-STORIES J-09/J-10 (+ P-07 mobile frames), §6 gates.

## Estimated Effort

8–10 days

## Dev Notes

- **The app is a cache + projection renderer**: local store (Expo SQLite/
  MMKV) keyed by the seq cursor; every screen reads cache-first and
  reconciles on sync. No screen fetches over the wire directly — the
  sync layer owns the wire (this is what makes offline tolerance and
  instant tabs structural).
- Component twins come from `ui-shared` (D6-3/D6-4's harness) — this story
  *mounts*, not re-implements; any anatomy gap found here goes back as a
  twin fix (same-PR fixture update rule).
- Diff payloads: the daemon chunks diffs into bounded delta frames
  (≤ 256 KiB) with per-file cursors; the phone renders summary-first and
  fetches hunks on expand — never pull a whole workflow diff eagerly.
- The launcher's confirm step is deliberate friction (AC7): autonomous
  pipelines consume real quota; accidental starts are the mobile-specific
  failure mode the confirm sheet exists to prevent.
- Gesture vocabulary: swipe = between diff files / list actions revealed
  via long-press menu (not hidden swipes); pull-to-refresh = explicit sync
  (the "sync now" override, D7-2). Discoverability beats cleverness.
- Deep links must work cold (killed app) — the route matrix test runs
  both cold and warm.
- Expo config: keep native modules minimal (camera/QR, secure store,
  WebSocket, share, notifications-registry-only-until-D7-5); OTA updates
  constrained to JS (any native addition is a store release).

## Change Log

| Date | Version | Changes | Author |
| ---- | ------- | ------- | ------ |
| 2026-11-26 | 1.0.0 | Initial story creation | Design sub-agent |
