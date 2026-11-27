# TammaDesktop — Mobile Companion UX Design Specification

**Version:** 1.0.0
**Status:** Design Baseline (input to Epic D7 stories D7-4 / D7-5 / D7-6)
**Surfaces:** Expo React Native — iOS & Android (+ widgets, Live Activities / Live Updates, share sheet, push)
**Companion documents:**
- [DESKTOP-UI-UX-DESIGN.md](./DESKTOP-UI-UX-DESIGN.md) · [DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md)
- [../spec/PRODUCT-SPEC.md](../spec/PRODUCT-SPEC.md) §3.4 (capabilities), §5 (mobile NFRs)
- [../architecture/SYSTEM-DESIGN.md](../architecture/SYSTEM-DESIGN.md) §1 E2EE Remote Gateway, §6.3 (pairing security)

---

## 1. Design Philosophy

The mobile companion is a **remote control for a resident autonomous drivetrain**, not
a mobile port of the desktop. The user is away from the desk; the phone is a
decision appliance. Principles:

1. **Glance, decide, done.** One-handed, thumb-reachable, < 15 s from notification
   to completed decision. Deep links land *directly on the decision*, never on a
   home feed to hunt through.
2. **Honest over optimistic.** Connection state, delivery state, quota state —
   rendered from protocol truth (sequence cursor + command receipts), never from
   optimistic UI. "Queued on phone" is visibly different from "delivered to daemon".
3. **Zero-knowledge by construction.** Everything the relay carries is opaque
   ciphertext; push payloads are *triggers*, not content (§7). The phone never holds
   daemon secrets beyond its own device keypair; the daemon never trusts the phone
   beyond its approved device identity + DPoP proof.
4. **Offline is a first-class mode.** Subway/airplane usage (queueing prompts,
   reviewing recent diffs, reading cached lineage) is designed, not an error state.
5. **Destructive remote actions get friction.** Stop / account-switch / PTY takeover
   confirm locally, execute idempotently, and report the *daemon's* result — never a
   presumed success.

**NFR budgets (PRODUCT-SPEC §5):** reconnect after sleep/network switch < 2 s (LAN)
/ < 4 s (E2EE relay); all tabs render from local cache instantly (< 300 ms) while
syncing in background.

---

## 2. Pairing Flow (QR + 4-char SAS + Host Approval)

Owned by D7-1; UX contract here. Three phases, ~60 s total, resumable at each step.

### 2.1 Flow blueprint

```text
 DESKTOP (host)                                   MOBILE (companion)
┌───────────────────────┐                        ┌──────────────────────────┐
│ Settings → "Pair a    │                        │ Onboarding / Settings →  │
│ device"               │                        │ "Connect to workstation" │
│                       │  1. scan               │                          │
│   ┌─────────────┐     │◀──────── camera ───────│   [Scan QR]              │
│   │ QR (5-min,  │     │                        │                          │
│   │ single-use, │     │                        │ 2. phone generates       │
│   │ Ed25519 fp) │     │                        │    hardware-backed       │
│   └─────────────┘     │                        │    device keypair        │
│                       │  encrypted pairing     │                          │
│  "Confirm on phone:"  │◀───── request ─────────│ 3. phone shows SAS:      │
│                       │                        │    ┌────┐                │
│   [ 4 ][ 7 ][ K ][ 2 ]│   4. user compares &  │    │4K72│ your code      │
│    type or match      │      confirms both     │    └────┘                │
│                       │                        │                          │
│  Approval queue:      │  5. join request       │  waiting for host        │
│  "iPhone — 4K72"      │     lands in queue     │  approval…               │
│  [Approve] [Reject]   │                        │                          │
│                       │  6. approved → keys    │  ✅ paired; LAN/TS/relay  │
│   device appears in   │     pinned, DPoP on    │   indicator appears      │
│   Paired Devices      │                        │                          │
└───────────────────────┘                        └──────────────────────────┘
```

### 2.2 UX rules

- **QR token**: short-lived (5 min), single-use, embedding the daemon's static
  Ed25519/X25519 fingerprint. If it expires mid-flow, both sides say so plainly and
  offer regenerate — never a silent retry loop.
- **SAS (4 chars)**: derived from the pairing transcript; shown on *both* screens
  simultaneously; the desktop also offers numeric keypad entry for comparing across
  the room. Mismatch = explicit failure, full re-run.
- **Host approval is a queue, not a modal**: the approval card (device label, SAS,
  key fingerprint prefix) waits in Settings → Paired Devices; multiple pending
  requests stack. The daemon approves/rejects — the phone only learns the verdict.
- **Revocation** (Settings → Paired Devices → device → Revoke): one confirm
  (destructive, typed). Effect is immediate: active sockets closed, reconnects
  rejected, phone shows "this device was revoked — re-pair to continue" on next
  wake. Revocation emits `DEVICE.REVOKED` and is auditable.
- Pairing state is *not* remembered across app deletes: fresh install = fresh
  keypair = re-pair + re-approve.

---

## 3. Information Architecture — 5 Tabs

Bottom tab bar (thumb zone), 5 tabs, badge-bearing, persistent across navigation:

```text
┌─────────────────────────────────────────────────┐
│                                                 │
│              (tab content)                      │
│                                                 │
├─────────────────────────────────────────────────┤
│  ✉ Inbox   ⚡ Workflows   ◎ Issues   $ Cost   ⚙ Set │
│    ⚑2        ●live        12              ▁     │
└─────────────────────────────────────────────────┘
```

| Tab | Content | Badge | Deep-link prefix |
|---|---|---|---|
| **Inbox** | Decision Cards awaiting the user | decision count (red) | `tamma://inbox` |
| **Workflows** | live feed + diff review | live-running count (gray) | `tamma://workflows` |
| **Issues** | issue backlog + workflow launcher | none | `tamma://issues` |
| **Cost** | quota widgets, spend, failover history | none (glance) | `tamma://cost` |
| **Settings** | paired devices, connection, autonomy, relay | none | `tamma://settings` |

### 3.1 Tab 1 — Inbox (Decision Cards)

```text
┌─────────────────────────────────────────┐
│ Inbox                    ⌄ 2 pending     │
├─────────────────────────────────────────┤
│ ⚑ DECISION REQUIRED      12m · dial 82   │
│ ┌─────────────────────────────────────┐ │
│ │ Review r-44 — PR #12                │ │
│ │ "Fix flaky retry in CI"             │ │
│ │ ◑ in-review · 2 blocking findings   │ │
│ │ ▸ view diff summary (compact)       │ │
│ │                                     │ │
│ │ [ Accept ]  [ Revise w/ notes ]     │ │
│ │ [ Escalate to me later ]   ⓘ why me │ │
│ └─────────────────────────────────────┘ │
│ ┌─────────────────────────────────────┐ │
│ │ Approve force-push — always-        │ │
│ │ escalate class · autonomous branch  │ │
│ …virtualized…                           │
└─────────────────────────────────────────┘
```

- Cards are the same `DecisionCard` primitive as desktop (identical anatomy in
  compact form): subject document, why-it-escalated context (autonomy reason line:
  "dial 82: Design documents require human acceptance"), age, and the action set.
- **Actions**: Accept / Revise-with-notes (opens the inline note composer →
  bounded revise loop) / Escalate-later (snooze with reason, audited) / "why me"
  (routes to Chat with the decision as context).
- Always-escalate cards (force-push, prod deploy, destructive delete) render a
  distinct border + the action class name — unmistakable at a glance.
- Decisions execute through the idempotent command surface (`command_id`, receipt
  or honest `409`-style "already decided elsewhere" notice — first authorized
  completion wins, mirrors desktop & the Tamma SaaS Task View semantics).
- Empty state: "Nothing needs you — 2 workflows running, next review est. 18m"
  (honest, contextual, D6-5 contract).

### 3.2 Tab 2 — Workflows (Live Feed & Diff Review)

```text
┌─────────────────────────────────────────┐
│ Workflows            ● live   ⌄ filter   │
├─────────────────────────────────────────┤
│ ▸ #wf-8f2 Fix flaky retry in CI         │
│   running · review phase · 56%          │
│   claude_work → kimi_k3.1_pro  ⇄ 1      │
│   ▂▂▃▅▃ event density (last 5m)         │
├─────────────────────────────────────────┤
│   Review r-44 diff · 3 files            │
│   ┌───────────────────────────────┐     │
│   │ Retry.cs        +24 −8  ▊▊▊  │     │
│   │ RetryTests.cs   +61 −0  ▊▊▊▊ │     │
│   │ ci.yml          +6  −2  ▊    │     │
│   └───────────────────────────────┘     │
│   [+61/−10] syntax-highlighted hunks,   │
│   unified, swipe between files          │
├─────────────────────────────────────────┤
│ ▸ #wf-901 Draft release notes    ⏸  …   │
└─────────────────────────────────────────┘
```

- **Live feed**: workflow cards (compact `WorkflowCard`) with state pill, phase,
  progress, active provider chain, event-density sparkline; updates stream over the
  seq-cursor subscription; a "live" pill blinks *only on state change* (no perpetual
  animation).
- **Diff review**: the workflow's pending Review surfaces its diff summary —
  per-file +/- counts, then expandable syntax-highlighted hunks (web-view-free:
  RN-rendered, virtualized; the 1 MiB frame cap + delta framing from D7-2/D7-3
  keeps payloads bounded). Comment affordance feeds the same revise-with-notes loop
  as desktop (notes are content — persisted documents, not local annotations).
- **Steer/Stop** actions live on the workflow detail view (§6): never buried more
  than one screen deep from a notification.

### 3.3 Tab 3 — Issues

- Issue list (backlog for the active project), search, and the **launcher**: create
  or pick an issue → "Run full pipeline" / "Decompose only" / "Ask orchestrator" —
  conversational initiation is routed to the composer (Chat surface, same
  queue/steer semantics).
- Issue detail shows its document lineage (compact `DocumentCard` chain — the same
  lineage data as desktop's ⌘4 view, compact rendering).

### 3.4 Tab 4 — Cost & Quota Widgets

```text
┌─────────────────────────────────────────┐
│ Cost              this week  $ 12.40     │
│  ◔ budget ring: 62% of $20/wk           │
├─────────────────────────────────────────┤
│ claude_work     session ▇ 34%           │
│  ● weekly 71% · resets Tue 04:00        │
│ codex_pro       session ▁ 12%           │
│  ● weekly 9%  · resets Mon 00:00        │
│ kimi_k3.1_pro   session ▂ 22%           │
│  ● weekly 48% · resets Fri 00:00        │
├─────────────────────────────────────────┤
│ ⇄ failover today: claude_work → kimi    │
│   [ContextHandoff hs_9c1]  inspect ▸    │
└─────────────────────────────────────────┘
```

- `QuotaBar` widgets per account (session/weekly/monthly windows, `resetsAt`,
  honest "unknown" while probing), `BudgetRing` for spend caps, `FailoverNotice`
  trail with expandable `ContextHandoff` summaries.
- Banked reset-credit redemption appears here with an explicit redeem action
  (receipted, audited — same affordance as desktop, D6-4).

### 3.5 Tab 5 — Settings & Paired Devices

- **Paired devices**: this phone's own status + the host's device list (label,
  fingerprint prefix, last-seen, transport) with revoke actions.
- **Connection**: current transport (LAN / Tailscale / Relay / offline), seq cursor
  position, relay region, reconnect controls, "sync now".
- **Autonomy**: read + edit of the dial (70–100) with the same always-escalate tick
  semantics as desktop (D6-2) — policy edits from mobile are audited
  `POLICY.CHANGED` events like any other.
- **Notifications**: per-category toggles (decisions, escalations, quota, PR/CI),
  Live Activities/Live Updates toggle, quiet hours.
- **Offline queue**: the list of queued prompts with their delivery states (§5).
- **Security**: device key info, re-pair, revoke-self, relay privacy statement.

---

## 4. iOS Live Activities & Lock-Screen Widgets; Android Live Updates

### 4.1 iOS Live Activities (Dynamic Island + Lock Screen)

Three activity types (all data arrives E2EE via the sync channel or a generic push
trigger — never content in the APNs payload, §7):

| Activity | Lock Screen layout | Dynamic Island (compact → expanded) | Update cadence |
|---|---|---|---|
| **Workflow progress** | `#wf-8f2 Fix flaky retry · review ▸ 56%` + progress ring + active account chip | `◐ 56%` → phase, provider, ETA next gate | on phase/percent change (stale-rate limited) |
| **Decision pending** | `⚑ Review r-44 needs you — 2 blocking` + Accept/Revise actions (App Intent) | `⚑ 2 decisions` → subject + one-tap Accept | on arrival + on resolution (dismiss) |
| **Quota failover** | `⇄ claude_work exhausted → kimi_k3.1_pro` + resets time | `⇄` → chain + handoff id | on failover events |

Rules: activities end when resolved (decision made anywhere → the activity closes
on next sync, mirroring "first authorized completion wins"); deep-link from activity
lands on the exact decision/workflow; live-update pushes are rate-limited and
coalesce (the daemon batches — a burst of 30 events is *one* activity update).

### 4.2 iOS Home-Screen / Lock-Screen widgets

- **Decisions widget** (small/medium): pending count + top subject; tap → Inbox.
- **Workflows widget** (medium/large): 2–4 running workflow rows (state, phase);
  tap → workflow detail.
- **Quota widget** (small): the most-exhausted account's weekly bar + resets time.
- Widgets read the app's local cache (honest staleness: "3m ago"); refresh on app
  foreground or background sync, never speculative.

### 4.3 Android Live Updates & Widgets

- **Live Updates** (the Android 16+ API family, and a `Notification`-based fallback
  for older versions): same three types as iOS Live Activities — progress with a
  progress style, decision-pending with action buttons (Accept / Revise via
  notification actions), failover notice. Updates ride FCM push triggers (§7) or
  foreground sync; same coalescing rules.
- **Material You**: widget + app surfaces adopt the user's dynamic color scheme
  where it passes the design-system contrast gates (DESIGN-SYSTEM doc §3.3);
  otherwise fall back to the Tamma token palette.
- **App widgets** mirror the iOS widget set (decisions/workflows/quota) with
  ListView/collection widgets for workflow lists.

---

## 5. Voice Quick-Prompt & Offline Prompt Queue

### 5.1 Voice Quick-Prompt

```text
┌─────────────────────────────────┐
│  🎙 hold to talk                │
│   "pause wf-8f2 after the       │
│    current gate, then run the   │
│    release-notes draft"         │
│  [ ⏹ stop ]   [ ✏ edit ]  [ ➤ ] │
└─────────────────────────────────┘
```

- Hold-to-talk (mic FAB, also from the Workflows detail and Inbox "ask" affordances).
  Release → **on-device transcription** (Apple Speech / Android SpeechRecognizer
  on-device models; *default*, cloud dictation only behind an explicit opt-in — the
  voice text is a prompt, i.e., content, and zero-knowledge applies to it too).
- Transcription shows with **edit-before-send** as the default posture (voice is
  error-prone; steering commands doubly so). Send routes through the same composer
  pipeline: queue-vs-steer choice, attachment to the current workflow context,
  offline behavior below.
- Transcripts never persist server-side as audio; the text becomes a normal prompt
  (DCB-audited like every prompt).

### 5.2 Offline Prompt Queue — honest delivery states

The queue is a durable local store (idempotent, `command_id`-tagged); every item
shows one of exactly six states — this taxonomy is shared by the mobile UI and the
desktop's remote-command audit view, and is D7-5 AC material:

| State | Meaning (rendered) |
|---|---|
| `queued-local` | "On your phone — will send when connected" |
| `sending` | "Sending…" (transient, with transport shown) |
| `delivered` | "Delivered to workstation" (daemon receipt: command accepted) |
| `acked` | "Applied — receipt #…" (daemon executed; the receipt is the truth) |
| `failed` | "Failed: <daemon's reason>" (never generic — includes conflicts: "already decided by desktop at 14:02") |
| `superseded` | "Not sent — a newer prompt replaced it" (user replaced the queued item) |

- Queue view = Settings → Offline queue (§3.5) + inline chips wherever a queued item
  exists ("1 queued prompt ▸ review").
- On reconnect, items replay oldest-first, at-most-once, honoring the receipt/conflict
  contract (SYSTEM-DESIGN §5 idempotent commands). A decision resolved by another
  surface while an offline accept was queued → the queued item lands `failed` with
  the conflict reason — visible, honest, no double-apply.
- Queued items are editable/replaceable until `sending`; deletion is always offered
  (local-only action, no daemon involvement).

---

## 6. Remote Commands — Stop / Steer / Account-Switch; Share-Sheet; PTY Takeover

### 6.1 Remote Stop / Steer

- On any workflow detail: **Stop** (confirm sheet: "Stop #wf-8f2? Worktree is kept;
  resume is supported." — Stop is a mutating command, idempotent, receipted; it is
  *not* irreversible) and **Steer** (opens the prompt composer with queue-vs-steer
  semantics relative to the active turn — same contract as desktop §8.3).
- Destructive classes (force-push approvals, destructive deletes) route through
  Decision Cards (§3.1) — remote approval is the flow, never a bypass.

### 6.2 Remote Account-Switch

- Workflow detail → account chip → picker: eligible instances with live quota bars;
  "switch now" (explicit, receipted: `PROVIDER.INSTANCE.SWITCHED` with manual reason)
  vs. leaving the automatic chain to decide. Same affordance as the desktop
  provider-account switcher (D6-4) in compact form — one mental model.

### 6.3 Share-Sheet intake

- iOS/Android share sheet → "Tamma": shares text, URLs, or files into the queue as a
  **prompt draft** addressed to: a chosen running workflow (as steering context), a
  chosen issue, or a new scratch workflow ("ask about this"). The intake sheet shows
  exactly where the item will land and its current delivery state; nothing is sent
  until confirmed.
- Shared files go to the daemon's blob store on send (bounded by the 1 MiB frame
  cap; larger files chunk or refuse honestly).

### 6.4 Remote PTY takeover (D7-6)

```text
┌─────────────────────────────────┐
│ Terminal · #wf-8f2               │
│ writer: claude_work (amber)      │
│ ┌─────────────────────────────┐ │
│ │ $ cargo test -p retry       │ │
│ │ …tail (read-only, live)…    │ │
│ └─────────────────────────────┘ │
│ [ Request writer lease ]         │
└─────────────────────────────────┘
```

- Default is **read-only tail** (the 8 MiB ring buffer, chunked sync) — always
  available, safe, glanceable.
- **Takeover** requests the single-writer lease: confirm sheet explains the effect
  (the provider agent's writes pause at its next write boundary; lease is released
  on disconnect or explicit release; takeover is audited `PTY.LEASE.TAKEOVER`).
  While the lease is held, the desktop Terminal tab shows "held by iPhone" (amber).
- The mobile terminal is a compact xterm surface (readable at phone width; landscape
  supported); it is an *emergency lever*, not a daily driver — the UI says so in the
  empty state.

---

## 7. Push Notification Templates & Deep Links (APNs / FCM)

**Content-free triggers.** Push payloads carry *no* user content: a generic
trigger (`{ "t": "w" | "d" | "q" | "c", "id": <opaque>, "s": <seq-hint> }` —
workflow/decision/quota/CI + opaque id). The app wakes, syncs over its E2EE channel,
derives content *locally*, and renders the local notification / Live Activity
update. The relay and the push providers learn nothing but timing (the
zero-knowledge guarantee, SYSTEM-DESIGN §6.3; audited by packet inspection in the
D7-3 test plan). If the E2EE channel can't sync, the notification honestly says
"workstation needs you — reconnect to see details".

Templates (local rendering after sync):

| Category | Title (local) | Body | Actions | Deep link |
|---|---|---|---|---|
| decision | `⚑ Decision needed: <subject>` | `<doc type> for <issue title> — <why-line>` | Accept / Revise (Android direct; iOS in-app after unlock) | `tamma://decision/<id>` |
| escalation | `⚠ <workflow> escalated` | `<typed outcome> — needs human judgment` | Open | `tamma://workflow/<id>` |
| quota failover | `⇄ Account switched` | `<a> → <b> — <resets note>` | Inspect | `tamma://cost?failover=<id>` |
| PR/CI | `✓ PR #12 checks green` / `✗ failed: <check>` | summary line | Open PR / Tail logs | `tamma://workflow/<id>/pr` |
| workflow done | `✓ <workflow> settled` | outcome + stats | Open summary | `tamma://workflow/<id>` |

Rules: per-category user toggles + quiet hours (Settings §3.5); notifications
coalesce (one per workflow per state-change class); tapping *always* deep-links to
the exact object (never the tab root); badge count = pending decisions only;
critical alerts (always-escalate approvals) can opt into time-sensitive
presentation on iOS / high-priority FCM — still content-free triggers.

---

## 8. Connection & Transport UX

The `ConnectionStatusDot` + transport label persist in the app header (and Settings):

| State | Dot | Behavior |
|---|---|---|
| LAN direct (mDNS) | green | sub-10 ms; label "workstation (LAN)" |
| Tailscale | green | label "workstation (Tailscale)" |
| E2EE relay | blue | label "workstation (relay)" — honest about the path |
| reconnecting | amber pulsing | backoff; "last synced 14:02" timestamp shown |
| offline | gray | queue visible; "N queued" chip |
| revoked / pairing invalid | red | explainer + re-pair CTA |

Route switching (LAN↔Tailscale↔Relay) is **transparent with a toast**: "switched to
relay — LAN lost" (audited `TRANSPORT.SWITCHED`). Reconnect after sleep/network
switch: < 2 s LAN / < 4 s relay (PRODUCT-SPEC §5), with seq-cursor resume (no full
re-sync; a gap > 128 events pulls a compact projected snapshot — SYSTEM-DESIGN §5).
Every surface renders from local cache immediately and reconciles when sync lands —
never a blocking spinner on tab open (§1 NFR).

---

## 9. Cross-References

| Topic | Story |
|---|---|
| QR + DPoP pairing, SAS, approval, revocation (protocol) | D7-1 |
| LAN/Tailscale/Noise transport, route switching, cursor resume | D7-2 |
| Cloudflare relay, offline holding, push triggers | D7-3 |
| Expo app shell, 5 tabs, inbox/workflows/diffs/cost | D7-4 |
| Push, Live Activities/Live Updates, voice, offline queue | D7-5 |
| Remote PTY lease & takeover, E2EE backup | D7-6 |
| Decision-card & account-switcher UX parity (desktop twins) | D6-3 / D6-4 |
| A11y (44 px targets, SR announcements), i18n | D6-6 |
