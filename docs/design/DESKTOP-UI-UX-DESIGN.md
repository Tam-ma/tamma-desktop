# TammaDesktop — Desktop UI/UX Design Specification

**Version:** 1.0.0
**Status:** Design Baseline (input to Epic D5 shell + Epic D6 UX polish)
**Surfaces:** Desktop Mode (Tauri 2 — macOS / Windows / Linux)
**Companion documents:**
- [DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md) — tokens, primitives, a11y engine
- [MOBILE-COMPANION-UX-DESIGN.md](./MOBILE-COMPANION-UX-DESIGN.md) — the mobile counterpart
- [DESIGN-STORIES.md](./DESIGN-STORIES.md) — journey index and UX acceptance criteria
- [../spec/PRODUCT-SPEC.md](../spec/PRODUCT-SPEC.md) · [../architecture/SYSTEM-DESIGN.md](../architecture/SYSTEM-DESIGN.md)

---

## 1. Design Philosophy

TammaDesktop's desktop surface is a **control plane**, not a chat toy. It is the window
onto a resident autonomous drivetrain: the user supervises, decides, and steers — the
daemon (`tammad`) does the working. Five principles govern every screen:

1. **State is always honest.** Every surface renders the daemon's actual DCB-projected
   state — never an optimistic guess. A workflow that is suspended *looks* suspended;
   a queued mobile prompt that has not been delivered *looks* undelivered (see the
   mobile spec). No spinner lies; no badge pretends.
2. **Everything is reversible or clearly destructive.** Inbox actions (pin/snooze/
   settle/archive) all have inverses surfaced in-place. Irreversible actions
   (`force-push`, destructive delete, prod deploy) are the always-escalate class — they
   can never be silently dispatched, at any dial setting.
3. **The user is in charge of attention.** Unread watermarks, snooze, pin, and the
   decision badge exist so autonomy escalations pull the user in *only* when policy
   says a human must decide. The Autonomy Dial (70–100) is always visible and always
   one interaction away.
4. **Latency is a feature.** Local IPC event-to-render ≤ 50 ms (p95), palette open
   < 50 ms, workflow switch < 100 ms, 60 fps floor with 120 Hz-capable motion (see
   §14). Any interaction budget breach is a bug, not a tuning note.
5. **Keyboard-first, pointer-equal.** Every region is reachable via `F6` cycling,
   every action via the Command Palette. The mouse is a convenience, never a
   requirement.

**Grade target:** T3 Code + Claude Code + Codex-grade control-plane UX, running in a
Tauri 2 system WebView at ≤ 180 MiB full-tree idle RSS (PRODUCT-SPEC §5 budgets).

---

## 2. Global Layout Blueprint (Locked 4-Zone Architecture — Tauri 2 + Svelte 5)

One persistent native window shell built on **Tauri 2 + Svelte 5 (Runes)** (`bits-ui` v1+, `shadcn-svelte` v1+, `paneforge` v1+, `@tanstack/svelte-virtual`, Tailwind v4, `tauri-specta`), structured into **four focus-first collapsible zones**. Region boundaries are keyboard-focus landmarks (`F6` regions, §13).

```text
┌──────────────────────────────────────────────────────────────────────────────────────────┐
│ [◦◦◦] TammaDesktop  ⎇ main · PR #14 ✓       [Dial 75] [Claude Max ████░]  ◧  ⬓  ◨  ⌘\  │
├─────────────────┬───────────────────────────────────────────────────┬────────────────────┤
│ LEFT NAV (§3)   │                 MAIN CENTER CANVAS                │ RIGHT PANE (§9)    │
│ (⌘B hides 100%) │                                                   │ (⌘⇧B collapsible)  │
│                 │   Project's Single Main Orchestrator (`orc`)      │                    │
│ ◌ Scratch       │   Thread (Chat default; + Timeline / DAG / Docs)  │ Lawh │ Browser │   │
│                 │   • Task/Session Dividers + ⌘K Jump               │ Sim  │ Diff        │
│ ACTIVE PROJECTS │   • Distinct Silent Direct-Steer Cards            │                    │
│ ● TammaDesktop  │     (↳ Direct → @astra · no orc turn)             │ [✓ Auto-open]      │
│ ● Tamma SaaS    │                                                   │ [Open Externally ↗]│
│ ● Lawh          │ ───────────────────────────────────────────────── │                    │
│                 │  Main `orc` Composer (+ Attach · @ · / · Voice)   │ Interactive Lawh   │
│ ▸ COMPLETED (N) │ ═════════════════════════════════════════════════ │ decisions, wry     │
│  (manual flag)  │  BOTTOM SUB-THREAD DOCK (§3.2 · ⌘J collapsible)   │ browser, 60fps     │
│                 │  [● @astra][● @kimi][● @claude][Done (2)▾] ⫿ ⤢ ⌄  │ iOS/Android sim,   │
│ ─────────────── │  Direct user↔sub-thread chat & steer composer     │ turn diffs & PRs   │
│ ⚙ Settings · ⚡  │  (silently mirrored to `orc` context above!)      │                    │
└─────────────────┴───────────────────────────────────────────────────┴────────────────────┘
```

### Locked Region & Interaction Contract

| Region | Default Size | Collapsible Behavior | Keybinding |
|---|---|---|---|
| **Left Navigation Sidebar** | 220 px (resizable) | **Hides completely (`0 px`)** — zero permanent icon rail left behind | `⌘B` |
| **Center Main `orc` Thread** | flex (min 460 px) | Never hidden; Zen Focus expands it to 100% width & height | `⌘\` (Zen Focus) |
| **Bottom Sub-Thread Dock** | 210 px (drag-resizable) | Collapses to a **1-line live status strip** (`Sub-threads · 2 running · 1 waiting`); supports **2-up split** & **maximize** | `⌘J` |
| **Right Preview / Lawh Pane** | 360 px (resizable) | Collapses completely (`0 px`). **Auto-opens** (toggleable) on new Lawh Decision, Browser preview, or Simulator boot; every tab has **`Open Externally ↗`** | `⌘⇧B` |

### Svelte 5 + Tauri 2 Anti-Leak Rendering Rules
1. **Single Multiplexed IPC Store:** One app-level singleton Svelte 5 rune store owns the Tauri event subscription (`tammad` stream) with **16 ms / 30fps batching** — components never register standalone `listen()` calls.
2. **Mandatory Virtualization:** Main `orc` threads, sub-thread logs, and diffs render through `@tanstack/svelte-virtual` + keyed `{#each items as item (item.id)}` (~40–60 mounted DOM rows max) to eliminate `WKWebView` idle RAM creep.
3. **No Heavy Transitions on Streaming Rows:** Svelte `transition:` directives are used for drawers/modals/panels only, never on high-frequency streaming list items.

---

## 3. Left Navigation Sidebar & Bottom Sub-Thread Dock

### 3.1 Left Navigation Sidebar (1 Main `orc` Thread per Project)

Collapsing (`⌘B`) hides the entire Left Nav cleanly so 100% horizontal room goes to the thread. Contents top to bottom:

- **Scratch:** Optional quick project-less `orc` thread (promotable to a real Git project, §4.2).
- **Active Projects (strictly 1 continuous main `orc` thread per repo):** Each project row shows its live status dot (`running` / `waiting on decision` / `idle`), active sub-thread count badge, and current task subtitle. Long-running project history stays navigable via automatic **Task / Session Dividers** and `⌘K` task jump rather than thread-sprawl.
- **Completed Projects (Manually Flagged):** Collapsible `Completed (N)` section below Active Projects for repositories/initiatives the user explicitly flags as completed (never auto-hidden; 1-click re-activate back to Active Projects).
- **T3 Code-Style Bottom Utility Bar:** Compact pinned footer inside the Left Nav providing 1-click access to **Settings (`Config Studio`)**, **Usage / Quotas** (also reachable via the top-bar live Quota pill when nav is collapsed), **Tasks (Linear/GitHub/Jira)**, and **Reading Room Inbox**. Hides completely when the Left Nav is collapsed.

### 3.2 Bottom Collapsible Sub-Thread Dock (Direct Steering + Silent `orc` Mirroring)

Instead of burying sub-agents in a deep sidebar tree, active sub-threads live in a **collapsible tabbed bottom dock** directly beneath the main `orc` composer:

- **Tabs:** One tab per active/needs-attention sub-thread (`● @astra`, `● @kimi`, `● @claude`) with live status dots (`running`, `waiting on you`, `error`). Completed sub-threads automatically move into a **`Done (N) ▾`** pill on the right of the tab bar so active tabs never clutter.
- **Direct Interaction (T3 Code Parity):** Users can read live output and message/steer any sub-thread directly inside its tab.
- **Silent Mirroring onto Main `orc` Thread (Owner Locked):** Every direct user↔sub-thread exchange is **silently injected into `orc`'s context** (no `orc` turn runs for the steer itself unless the user explicitly mentions `@orc` or the sub-thread completes/escalates; it is **not free**: the sub-agent spends tokens acting on it and the mirrored text makes `orc`'s next turn larger) and displayed inline in the main `orc` chat in a **visually distinct collapsible intervention card** (accent left border, `↳ Direct → @astra · Sent directly, no orc turn`; a token count appears only when orc actually spent tokens, collapsed to 1–2 lines by default, click to expand full sub-exchange).
- **Power Controls:** Drag-resize height, **2-up Split (`⫿`)** to monitor two sub-threads side-by-side, **Maximize (`⤢`)** to swap into full center view, and **Collapse (`⌄` / `⌘J`)** into a 1-line live status bar.

---

## 4. Multi-Project Switcher + Scratch Promotion

### 4.1 Switcher

Invoked from the rail's project header (click or `⌘P` in palette mode "switch
project"). A single dropdown panel over the rail:

```text
┌───────────────────────────────────────────┐
│  PROJECTS                    ⌘P  + Add…   │
├───────────────────────────────────────────┤
│  ● tam-ma        ~/Code/Tam-ma    3 wf ▸  │
│  ● tamma-desktop ~/Code/TammaDesk 1 wf ▸  │
│  ◌ scratch-7f2a  (no repo)        0 wf    │
├───────────────────────────────────────────┤
│  ◈ Add local repository…                  │
│  ◈ New scratch workspace…                 │
└───────────────────────────────────────────┘
  ● = healthy worktree   ◌ = project-less scratch
```

Each row: project name, path, active-workflow count, health chip (healthy = default
branch clean + daemon worktree registry OK; amber = dirty/uncommitted user changes in
the checkout; red = path missing or not a git repo — never auto-removed, always
re-linkable).

### 4.2 Scratch Promotion

Scratch workspaces (PRODUCT-SPEC §3.3, `~/.tamma/scratch/<workflow-id>/`) are
first-class: a scratch can hold real work without a backing repo. Promotion turns a
scratch into a full project in one guided flow:

1. User picks **Promote to project** from the scratch row or the workflow's context
   menu.
2. Dialog: target parent directory + repo name; options *git init + first commit* or
   *push to existing remote*.
3. The daemon moves (never copies) the workspace, registers the project, emits
   `PROJECT.SCRATCH.PROMOTED`, and re-tags the originating workflow's DCB events'
   projection (the immutable events are untouched; the projection learns `projectId`).
4. Failure is honest and non-destructive: any error leaves the scratch exactly where
   it was, dialog shows the daemon's error verbatim.

The affordance appears wherever the scratch context appears (switcher, workflow
header, empty state of the Issues list). Promotion is reversible for 24 h via the
Inbox action history (§5.6 contract) — the daemon retains a tombstone mapping until
the retention window closes.

---

## 5. Workflow Inbox

The Inbox is the **attention management surface**: every workflow the user can act
on, ranked by need-for-decision, never a raw event firehose (that is the Timeline,
§7.2). Subscribed to `workflow.summary` deltas only (SYSTEM-DESIGN §5 partitioning).

### 5.1 Card anatomy

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ ⏸ suspended        #wf-8f2  Fix flaky retry in CI          ⏱ 12m  ⚑ 1   │
│ ██████████░░░░░░ 56%  phase: review  ·  claude_work → kimi_k3.1_pro       │
│                                                                              │
│ 📄 Review (unified) for PR #12 is ready — blocking: 2 findings   [Decide]  │
│    issue #57 · repo tam-ma · last event 40s ago                             │
│                                                                              │
│ 📌 pin   ⏰ snooze   ✓ settle   🗄 archive           ▤ open timeline       │
└──────────────────────────────────────────────────────────────────────────┘
   ⏸ state pill · progress · phase · provider chain · decision badge ⚑
```

Field contract (all projection-driven, no client-side inference):

| Field | Source | Notes |
|---|---|---|
| State pill | `WorkflowCard` state | running / suspended / waiting-input / escalated / done / error (§5.2) |
| Progress bar | phase machine position | phase label from the lifecycle, never a fake percent |
| Provider chain | active instance + failover trail | compact `a → b` form; hover = full chain + why (§10.3) |
| Decision badge ⚑ | pending `tasks_inbox` items | count of decisions addressed to the user; red; non-dismissable |
| Age / last event | projection timestamps | "12m" relative; tooltip absolute |
| Primary action | highest-priority pending decision | `[Decide]` deep-links the Decision Card (D6-3) |

### 5.2 Reversible states (the action contract)

Every Inbox action is reversible, audited, and optimistic-UI-free — the card only
changes when the daemon's projection confirms (the event round-trip is ≤ 50 ms, so
this is invisible in practice):

| Action | Effect (event) | Inverse (event) | Where surfaced |
|---|---|---|---|
| **Pin** | `INBOX.ITEM.PINNED` — card sorts to top, persists across sessions | Unpin (`INBOX.ITEM.UNPINNED`) | card footer, always |
| **Snooze** | `INBOX.ITEM.SNOOZED` (until: 1h / 4h / tomorrow / custom) — card leaves the default view, reappears with a "snoozed" chip | Unsnooze (`INBOX.ITEM.UNSNOOZED`) — immediate, also automatic at wake | SnoozeMenu primitive (D6-5) |
| **Settle** | `WORKFLOW.SETTLED` — marks the workflow done-and-consumed: worktree pruned, card collapses into the Settled view | Unsettle (`WORKFLOW.UNSETTLED`) — restores card + worktree registration | card footer + palette; guarded when worktree prune has already run (honest error, inverse still offered with re-registration cost shown) |
| **Archive** | `INBOX.ITEM.ARCHIVED` — moves to Archive view (searchable, never deleted; DCB events are immutable anyway) | Unarchive (`INBOX.ITEM.UNARCHIVED`) | card footer + Archive view |

Rules:

- **Pinned + snoozed are mutually exclusive** — snoozing a pinned card asks which
  wins; the conflict is resolved by the user, never silently.
- **A card with a pending decision badge can be snoozed but never archived or
  settled** — the actions disable with the reason ("1 decision pending") and the
  badge migrates to the Inbox rail icon so it is impossible to lose.
- **Undo affordance:** every action shows an inline "Undo" chip for 8 s, then the
  inverse remains available in the card's overflow menu and the action history
  (DCB-auditable). This exact contract is D6-5 AC material.
- Settle is a *user-side* close-the-loop action; it does not stop a running workflow
  (that is Stop, which routes through the autonomy gate and is confirmed as a
  mutating command with `command_id`).

### 5.3 Sorting & views

Default view: **Needs attention** (decision badge first, then suspended >
waiting-input > running > escalated; pinned always first; snoozed hidden with a
collapsed "3 snoozed, next wake in 2h" strip). Secondary views: **All active**,
**Settled** (last 7 days), **Archive** (searchable). Sort is stable and predictable;
no algorithmic re-ranking under the user's cursor — cards never jump while hovered.

### 5.4 Unread watermark

Per-card unread marker set by any event the projection marks as
`user-relevant` (decision requested, escalation, failover happened, phase change to
error). Marked read when the card's workflow is opened (canvas focus) or the user
presses `⌥↓`/`⌥↑` over the list. The rail badge = count of unread cards + separate
decision count; both max out at "99+" and never animate (§14.5).

### 5.5 Density modes

Comfortable (default, 96 px cards) / compact (64 px, hides preview lines) — persisted
per view, never global. Cards are virtualized; 1 000 workflows render at 60 fps
(§14.2).

### 5.6 Action history

Overflow menu → "Action history" opens a side panel listing the card's
`INBOX.*`/`WORKFLOW.SETTLED` events (actor, timestamp, until-when for snooze) with the
inverse action inline where one exists. This is the visible half of the
reversibility guarantee — the audit trail is the DCB stream itself.

---

## 6. Canvas Modes — overview & switching

Four modes, per-workflow (the mode follows the workflow, not the window):

| Mode | Shortcut | Purpose | Default for |
|---|---|---|---|
| Chat | `⌘1` | talk to the resident orchestrator (front door) | workflows with no structured view yet |
| Timeline + DCB Time-Travel Scrubber | `⌘2` | the event truth — full audit + replay | debugging, "what happened" |
| Decomposition DAG | `⌘3` | task graph & execution state of the decomposition | any workflow with a `Decomposition` document |
| Documents Lineage | `⌘4` | typed-document chain: Issue → Findings → … → Review | review/acceptance work |

Mode switch is < 100 ms including per-mode state restore (scroll + selection). The
mode strip sits at the canvas top edge (segmented control + same shortcuts). Each
mode below is specified with its blueprint, states, and interactions.

---

## 7. Canvas Modes — specifications

### 7.1 Chat

```text
┌──────────────────────────────────────────────────────────────┐
│ ⌘1 Chat          #wf-8f2 · issue #57          context: plan  │
├──────────────────────────────────────────────────────────────┤
│                                                              │
│  you  14:02  the review found 2 blocking issues — what's     │
│              the cheapest fix path?                          │
│                                                              │
│  tam  14:02  Findings doc f-31 cites the retry loop at       │
│              `Retry.cs:88` … proposal: [Decomposition d-12]  │
│              ▸ 2 tasks · est 3h  [open DAG]  [accept & run]  │
│                                                              │
│  tam  14:04  ⚠ approval needed: force-push to repair branch  │
│              (always-escalate)            [Decide] [Details] │
│                                                              │
├──────────────────────────────────────────────────────────────┤
│  composer (§8)                                               │
└──────────────────────────────────────────────────────────────┘
```

- Messages are a projection of the daemon's chat stream — reloadable, resumable.
- Agent messages can embed **live document cards** (`DocumentCard` primitive): a
  decomposition renders as a compact DAG summary with actions; a Review renders with
  severity chips. These are the same components as the structured modes — chat is a
  rendering surface, not a separate information architecture.
- Escalation turns (approval needed) render as **Decision Cards inline** with the
  same componentry as the Inbox — identical anatomy, identical actions, no second
  decision UI to learn.
- Streaming tokens append with zero layout shift (§14.4); the composer stays
  interactive while streaming (queue-vs-steer, §8.3).

### 7.2 Timeline + DCB Time-Travel Scrubber

The event truth for the workflow: every DCB event (`seq`, type, tags, data summary)
as a dense, virtualized stream — plus the scrubber, the time-travel surface.

```text
┌──────────────────────────────────────────────────────────────────────┐
│ ⌘2 Timeline   #wf-8f2                                    replay ▸     │
├──────────────────────────────────────────────────────────────────────┤
│ density ribbon ▄▂▅█▃▁▂▅▁▁▄▄█▅  (event count per bucket, errors red)  │
│ ●──────┬──────────┬──────────────┬──────────────┬────────────● scrub │
│ seq 4,001        4,212          4,355 (now)                       │
├──────────────────────────────────────────────────────────────────────┤
│ 14:02:11  PROVIDER.FAILOVER.STARTED  claude_work → kimi_k3.1_pro    │
│           quota: weekly 97% · handoff hs_9c1 [inspect ContextHandoff]│
│ 14:02:09  DOCUMENT.REVIEW.COMPLETED   Review r-44 · blocking: 2     │
│ 14:01:58  WORKFLOW.PHASE.ENTERED      review                          │
│ 14:01:02  DOCUMENT.VALIDATED          Decomposition d-12 ok           │
│ …virtualized…                                                          │
├──────────────────────────────────────────────────────────────────────┤
│ scrubbing: state as of seq 4,212 — projections/inspectors pinned to   │
│ this cursor (read-only)                    [Resume live] [Fork view]  │
└──────────────────────────────────────────────────────────────────────┘
```

**Scrubber contract (D5 builds the shell, D6 polishes; this spec is authoritative):**

- The track spans the workflow's full `seq` range; the **density ribbon** above it
  shows event volume per bucket (with error/failover buckets red) so hot spots are
  findable by eye.
- Dragging (or `←`/`→` fine, `⌥←`/`⌥→` jump-to-bucket) sets the **inspect cursor**.
  The event stream below, and *every open Inspector tab* (Diff, PTY tail, Cost,
  DCB Events), re-renders to the state **as of that `seq`** — read-only, clearly
  banded (top strip: "state as of seq N — read-only").
- **Resume live** returns to the live cursor; **Fork view** opens a second canvas
  window pinned to the historical cursor (live window keeps streaming) — comparison
  without losing the live feed.
- Scrubbing never mutates: it is a pure projection query (`replay as-of seq` over
  the SQLite store, SYSTEM-DESIGN ADR-D2 replay engine). The replay itself is
  daemon-side; the UI only requests a cursor window (≤ 128 events/frame, the
  PRODUCT-SPEC replay bound).
- Keyboard: `⌘2` then `s` focuses the scrubber; `Home`/`End` jump to first/last
  event; `Enter` on an event opens its full payload in the DCB Events inspector
  tab.

### 7.3 Decomposition DAG Board

Renders the workflow's `Decomposition` document (typed, validated: no dangling
dependsOn — PRODUCT-SPEC §3.1) as an interactive task graph.

```text
┌─────────────────────────────────────────────────────────────────────┐
│ ⌘3 DAG   d-12 · 7 tasks · est 11h · critical path 6h      filter ▾  │
├─────────────────────────────────────────────────────────────────────┤
│                     ┌──────────┐        ┌──────────┐                 │
│   issue #57 ───────▶│ t1 setup │───────▶│ t3 impl  │ done ✓          │
│                     └──────────┘   ┌───▶│ retry    │────────┐        │
│                                    │    └──────────┘        ▼        │
│                     ┌──────────┐   │    ┌──────────┐   ┌──────────┐  │
│                     │ t2 tests │───┘───▶│ t4 gate  │──▶│ t5 PR    │  │
│                     └──────────┘  done  └──────────┘   pending     │
│  ● done  ◐ running (claude_work)  ○ pending  ⚠ blocked-by-review    │
├─────────────────────────────────────────────────────────────────────┤
│ selected: t3 impl retry — 2h est · worktree wt-8f2 · [Diff] [Term]  │
└─────────────────────────────────────────────────────────────────────┘
```

- Node = task (id, size estimate, state). Edge = `dependsOn`. States: pending /
  running (with active provider-account chip) / done / failed / blocked (waiting on
  a review decision). Critical path is visually emphasized (thicker edges).
- Pan/zoom canvas (pointer) with an auto-fit; full keyboard DAG navigation
  (arrow keys move along edges, `Enter` selects, `Space` opens the task's Inspector
  context).
- Selecting a node scopes the Inspector: Diff shows the task's turn diffs, Terminal
  attaches its worktree PTY, Cost shows its spend. This scoping — not new components
  — is what makes the DAG a *board*.
- Draggable reordering is **read-only against the document**: re-parenting a task
  proposes a *revision* to the Decomposition (inline revise-with-notes flow, D6-3)
  rather than silently editing a validated artifact. The DAG is a view of a typed
  document, not a free-form whiteboard.

### 7.4 Documents Lineage

The typed-document chain for an issue, rendered as a lineage graph with per-document
lifecycle rings (D6-3 builds this view; this spec is the blueprint):

```text
┌──────────────────────────────────────────────────────────────────────┐
│ ⌘4 Lineage   issue #57                                    search ⌘F  │
├──────────────────────────────────────────────────────────────────────┤
│  issue#57                                                             │
│    ├─▶ Findings f-31      ◐ lifecycle: accepted                      │
│    │     └─▶ Decomposition d-12   ◑ lifecycle: in-review             │
│    │           ├─▶ Plan p-9        ○ produced                        │
│    │           └─▶ Review r-44     ⚠ blocking: 2 → REVISE            │
│    └─▶ Clarification c-3   ✓ resolved                                │
├──────────────────────────────────────────────────────────────────────┤
│ selected: Review r-44 — 2 blocking findings                          │
│ [ lifecycle ring ]  produce → validate → review → revise → accept     │
│ [Accept] [Revise with notes…] [Ask orchestrator]   lineage export ⌘E │
└──────────────────────────────────────────────────────────────────────┘
```

- Nodes are `DocumentCard`s: type icon, id, lifecycle ring state, issue-anchored.
- Edges are the document-store lineage (each instance carries `issueId` + producer
  references) — rendered left-to-right by generation, collapsible per branch.
- The selected document's detail pane shows its validated schema summary, the
  lifecycle ring with the current phase, and the action set (D6-3 ACs): accept,
  revise-with-notes (inline composer feeding the bounded revise loop), ask the
  orchestrator (routes to Chat with the document as context).
- **Lineage export** (`⌘E`) writes the full chain as markdown (documents + ring
  states + links) — the "explain this issue to a human" artifact.

---

## 8. Rich Composer

The single input surface for Chat and steering. Always at the canvas bottom in Chat
mode; available in other modes via `/` (slash) or focusing the composer region.

### 8.1 Anatomy

```text
┌────────────────────────────────────────────────────────────────────┐
│ [ attachments strip: 📎 retry-log.txt ×  🖼 shot.png ×  ]           │
│ ┌──────────────────────────────────────────────────────────────┐   │
│ │ ask, steer, or command…  ⌘↵ send · ↵ newline · / for slash   │   │
│ └──────────────────────────────────────────────────────────────┘   │
│ ▾ claude_work ▾ architect ▾ dial 82 ▾ worktree wt-8f2 │ ⌘K │ ➤    │
│    account       role      autonomy  workspace    palette  send    │
└────────────────────────────────────────────────────────────────────┘
```

### 8.2 The context bar (the four dropdowns)

| Control | Contents | Persistence |
|---|---|---|
| **Account** (`ProviderAccountChip`) | eligible provider instances: name, accent dot, live quota (`QuotaBar` popover: session/weekly), "auto — chain follows role" default | per-conversation default `auto`; explicit pick sticks for the conversation |
| **Role** | agent role for the next turn (architect / implementer / reviewer / triage / tech-writer) — maps to the role/action taxonomy | per-conversation |
| **Autonomy** (`AutonomyDial` compact) | current dial 70–100 + per-document-type override indicator; opens the full dial popover (D6-2) | daemon-level policy (never silently per-conversation) |
| **Worktree** | workspaces for this project: daemon-registered worktrees + scratch + "new worktree…" | per-conversation, defaults to the workflow's worktree |

Changing account/role/worktree mid-conversation emits a visible system chip in the
transcript ("switched to kimi_k3.1_pro — reason: manual") so the turn's context is
never ambiguous in hindsight.

### 8.3 Queue vs Steer

- If a turn is streaming, the composer stays active. Sending while streaming shows a
  two-button affordance: **Queue** (runs after the current turn completes —
  serialized) or **Steer** (delivered mid-turn as a steering message). Never both;
  never silently one-or-the-other. The choice is a user decision (mirrors the CLI's
  `/queue` vs steering semantics).
- **Draft stash**: switching workflows/projects with text in the composer stashes the
  draft per-workflow (survives restart; the stash list surfaces in the composer's
  overflow menu). Nothing typed is ever lost silently.

### 8.4 Attachments & paste-to-file

- Files via drag-drop, clipboard paste, or 📎. Paste of large text (> 4 KiB) or image
  bytes prompts **paste-to-file**: save as a blob (content-addressed, the daemon's
  blob store) and attach — the transcript references it, never inlines megabytes.
- Attachment chips preview (size, first line) and are removable until send. Send is
  disabled with an honest reason while an attachment is still uploading (never a
  silent partial send).

### 8.5 Slash commands, skills, MCP

- `/` opens the inline command menu: workflow commands (`/stop`, `/pause`,
  `/resume`, `/skip`), navigation (`/timeline`, `/dag`, `/lineage`), account
  (`/account`, `/failover-log`), and the user's installed **skills**.
- The MCP manager and skills registry live in Settings; the composer's slash menu is
  their discovery surface. Every slash command is also a palette command (§11) and a
  CLI slash command — one command registry, three front doors.

---

## 9. Tabbed Right Inspector

One inspector column, seven tabs, per-workflow (and per-task scoping in DAG mode).
Tabs open lazily — a tab subscribes only while active (SYSTEM-DESIGN §5
partitioning); switching tabs is instant (< 16 ms render of cached frame + fresh
subscribe).

| Tab | Shortcut | Content | Notes |
|---|---|---|---|
| **Diff** | `⌘D` | turn-scoped + document diffs | §9.1 |
| **Terminal** | `⌘T` | PTY/ConPTY for the workflow's worktree | §9.2, single-writer lease (D7-6) |
| **Preview** | `⌘V` | app preview with port discovery | §9.3 |
| **Device** | `⌘I` | iOS Simulator / Android emulator panel | §9.4 |
| **PR / CI** | `⌘G` | PR state, checks, review guides, merge gate | §9.5 |
| **Cost & Quotas** | `⌘C` | spend by workflow/account, quota bars, budget ring | §9.6 |
| **DCB Events** | `⌘E` | raw event browser (filtered) | §9.7 |

### 9.1 Diff

- **File tree** (`DiffFileTree`) left, **annotatable diff** (`AnnotatableDiff`) right.
  Turn-scoped by default (this turn's diff), with a scope selector: turn / task /
  workflow-total / vs-base.
- Virtualized, web-worker-highlighted: 5 000-line diffs at 0 dropped frames
  (PRODUCT-SPEC §5). Word-level intra-line highlighting for prose-heavy changes.
- **Inline comments**: click a line → comment box → saved as review notes; submitted
  as a Review document revision (the D6-3 revise-with-notes loop) or as PR comments
  when scoped to a PR. Comments are content, not chrome — they persist in the
  document store, never in UI state.
- Honors the Timeline scrubber: in scrub mode the Diff renders the diff *as of seq N*
  (read-only, banded).

### 9.2 Terminal

- xterm.js (canvas/WebGL fallback pinned per ADR-D1) bound to the worktree's PTY via
  the daemon's frame stream; 8 MiB ring buffer scrollback (blob-backed beyond).
- **Writer lease indicator**: "you hold the writer lease" (green) / "held by
  provider claude_work" (amber, read-only tail) / "take over" (D7-6 lease takeover
  flow, also available here).
- The CLI's `tamma` TUI can **attach to the same PTY** — the desktop terminal and a
  terminal-attached CLI session see the same stream; the lease arbitrates writes.

### 9.3 Preview

- Dev-server port discovery (the daemon's port registry); preview URLs render in a
  sandboxed webview frame inside the tab. Device-preview presets (phone/tablet
  widths) and an "open in browser" escape hatch.
- If no server is running: honest empty state with the daemon's last-known server
  status + one-click start of the project's preview script.

### 9.4 Device

- iOS Simulator / Android emulator control: device picker, boot state, app install /
  launch, screenshot, log tail. Present on macOS hosts fully; on Windows/Linux
  honest capability reporting (no fake panels).
- Mirrors the mobile companion's screenshot/deep-link abilities for local dev
  loops.

### 9.5 PR / CI

- PR summary (state, checks matrix, reviews, review-guide status), workflow's merge
  gate state, and the same idempotent decision actions as everywhere else
  (merge requires the always-escalate confirmation when the dial class says so).
- Failing checks offer "tail logs" (CI log tail, blob-capped) and "re-run".

### 9.6 Cost & Quotas

- **BudgetRing** (project budget consumption), per-workflow spend sparkline,
  per-account `QuotaBar`s (session/weekly/monthly windows with `resetsAt`),
  failover history trail with `ContextHandoff` summaries (expandable: what the
  outgoing account was doing, what the incoming account received).
- **Banked reset-credit redemption** (PRODUCT-SPEC §3.2) appears here and in the
  account switcher (D6-4): an explicit "redeem" affordance when credits exist —
  never automatic, always receipted (`QUOTA.CREDIT.REDEEMED`).

### 9.7 DCB Events

- Raw, filterable event browser for the current scope (type prefix, tag, seq range).
  The power-user twin of the Timeline: same data, denser, no scrubber.
- Rows expand to full JSON payloads (secret-scrubbed by the daemon before IPC —
  secrets never leave the keychain, SYSTEM-DESIGN §6.1). "Copy as event JSON"
  supports bug reporting.

---

## 10. Persistent Status Bar

28 px, bottom-pinned, **non-hideable** (the daemon's health and the autonomy policy
are ambient truths, not optional chrome). Left → right:

```text
┌─────────────────────────────────────────────────────────────────────────────────┐
│ dial ▁▂▃ 82 ▏always-escalate: on ▏⚑2  │ ⬤ claude_work █ 34% │ wkly ▇ 71% · 5h   │
│ ⇄ failover: 1 today (hover)  │ ● daemon ok 37MB  │ LAN ▂ / relay –  │ ⏱ 12ms IPC │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### 10.1 Autonomy Dial (70–100)

- Compact control: numeric value + mini-gauge; click (or `⌘L`) opens the dial
  popover — a horizontal slider **70–100** with:
  - **Tick marks for the always-escalate policy classes** (force-push, prod deploy,
    destructive delete, breaking changes, secret read…) — each tick is a labeled
    notch at the *level from which the class is allowed*, so the user sees exactly
    what raising the dial buys. Classes below their notch are always-escalate no
    matter the level (the Epic 43 floor cannot be lowered by the UI — D6-2).
  - The live effect summary ("at 82: reviews auto-accepted, deploys escalate").
  - Per-document-type overrides list with jump-to-edit.
- Dial changes are **daemon policy changes**: every change emits `POLICY.CHANGED`
  (audited: old value, new value, actor, surface), and any running workflow picks it
  up on its next policy read (never cached — PRODUCT-SPEC §3.1).
- **Mid-run `POLICY.CHANGED` toast**: when the dial (or an override, or an
  acceptance-rule edit) changes while ≥ 1 workflow is mid-run, a toast states the
  change and which running workflows will re-read policy at their next gate. The
  toast is dismissable; the state is permanent in the audit trail.
- Keyboard: the popover's slider is fully arrow-key operable; value is announced
  live (polite) to screen readers (§ a11y in the design-system doc).

### 10.2 Quota & failover indicator

- Active account chip + session bar; weekly window bar beside it. Bars are
  `QuotaBar` primitives with honest states (unknown while probing — hatched, never
  fake-zero).
- When failover has occurred (today, or since the workflow started): a **⇄
  indicator** with count; hover/expand shows the failover trail: which account
  exhausted, when it resets, which account took over, and the `ContextHandoff`
  summary link (D6-4).
- Approaching-exhaustion (≥ 90 % of any window) turns the bar amber with a
  tooltip naming the next chain account — the user can pre-empt; the daemon will
  fail over on its own otherwise (PRODUCT-SPEC §3.2).

### 10.3 Transport & daemon health

- `ConnectionStatusDot` + transport label (local IPC always; `LAN ▂ / relay –`
  shows the remote path state — relevant when the mobile companion is paired).
- Resource monitor: daemon RSS + webview RSS (the `tammad` telemetry surface,
  SYSTEM-DESIGN §7). Amber at ≥ 80 % of budget ceilings.
- IPC latency heartbeat (p95 rolling) — the 12 ms readout above; amber past 50 ms
  (the budget), red past 150 ms with a diagnostics action.

### 10.4 Escalation badge (non-hideable)

The ⚑ decision count mirrors the Inbox decision badge. **It cannot be hidden,
snoozed, or themed away** — only resolving (or explicitly declining) decisions
clears it. Clicking it focuses the Inbox with the first pending Decision Card. When
the window is unfocused, the tray icon and a native OS notification surface the same
state (OS notifications are user-configurable; the badge is not).

---

## 11. ⌘K Command Palette

The universal action surface. Opens in < 50 ms; fuzzy over a static command registry
plus dynamic items (workflows, projects, issues, documents, accounts).

```text
┌──────────────────────────────────────────────────┐
│ ⌘K  fix fl…                                      │
├──────────────────────────────────────────────────┤
│ ▸ workflow  #wf-8f2 "Fix flaky retry in CI"      │
│   issue     #57 Fix flaky retry in CI            │
│   command   Open in terminal (attach TUI)        │
│   command   Set autonomy dial…                   │
│   account   claude_work — switch & pin this wf   │
│   doc       Decomposition d-12                   │
├──────────────────────────────────────────────────┤
│ ↑↓ select · ↵ run · ⌘↵ run in new window        │
│ ⌥ run reveals in surface · ? shows all scopes   │
└──────────────────────────────────────────────────┘
```

- **Scopes**: palette scope follows the active project by default; `> ` prefix
  switches to command-only mode; `# ` issues; `wf ` workflows; `@ ` accounts;
  `? ` help. All scope prefixes are discoverable via `?`.
- **Rebindable**: every command has a stable id (`command.workflows.settle`,
  `command.dial.open`…); the keybinding editor (Settings) lists them all. Conflicts
  resolve user-wins with a warning.
- Commands include the full reversible-action set, navigation, mode switches, dial,
  account switching, promote-scratch, open-in-terminal (CLI↔Desktop handoff),
  theme switching, and dev diagnostics.
- Empty state teaches: "type to search commands, workflows, issues…". The palette is
  also the discoverability surface for every feature — if it isn't in the registry,
  it doesn't exist (design rule).

---

## 12. First-Run & Onboarding

D6-1 owns the flow; the shell contract here:

- **Welcome window** (separate from the main shell) runs local discovery: repos,
  subscription CLIs (`claude`, `codex`, `antigravity`, `kimi`, `glm`, `opencode`,
  `cursor`, `gemini`), account health, and walks: account accent pick → scratch
  project → initial Autonomy Dial (default 70) → theme. Skippable at every step;
  re-runnable from palette (`command.welcome.rerun`).
- The main shell opens only after the daemon reports ready; if discovery is still
  running the Inbox shows the honest "daemon starting / discovery in progress"
  empty state, not a blank screen.

---

## 13. Keyboard Navigation & F6 Focus Regions

**Five top-level focus regions**, cycled with `F6` (shift to reverse), mirroring the
layout: `nav-rail` → `canvas` → `inspector` → `composer` → `status-bar` → (wrap).
Region boundaries are announced to screen readers ("Navigation Rail region"). Within
a region, `Tab`/arrows follow the region's internal order; `Esc` pops focus up one
level to the region root.

| Action | Keys |
|---|---|
| Cycle focus regions | `F6` / `⇧F6` |
| Canvas mode switch | `⌘1` `⌘2` `⌘3` `⌘4` |
| Palette | `⌘K` |
| Toggle inspector / rail | `⌘\` / `⌘B` |
| Inbox next/prev unread | `⌥↓` / `⌥↑` |
| Focus scrubber (Timeline) | `s` (in mode) |
| Send composer (queue/steer choice) | `⌘↵` / `⌘⇧↵` (steer) |
| Undo last inbox action | `⌘Z` (when the 8 s chip is live; then via overflow) |
| Open decision card (first pending) | `⌘⏎` on Inbox, or click ⚑ |

Platform note: Linux/Windows swap `⌘`→`Ctrl` (rebindable, §11). Every binding is
rebindable; defaults are chosen to never collide with OS screen-reader keys, and the
rebind editor refuses bindings that shadow the F6/Tab/Esc contract (with an
override-anyway escape hatch behind a confirmation).

**Keyboard parity rule:** any action reachable by pointer is reachable by keyboard,
and focus is *visible* at all times (the design-system focus ring spec).

---

## 14. Motion, Streaming & Performance Budgets

### 14.1 Budgets (CI-enforced, PRODUCT-SPEC §5)

| Interaction | Budget | Enforcement |
|---|---|---|
| Palette open | < 50 ms | frame-budget audit |
| Workflow/project switch | < 100 ms | frame-budget audit |
| Daemon event → render | ≤ 50 ms p95 | IPC benchmark |
| Cold open → project list | ≤ 1.0 s p95 | 3-OS smoke suite |
| Streaming & diff scroll | 60 fps floor, 120 Hz capable, 0 dropped frames @ 5k-line diff | Web worker + virtualization + CI perf gate |
| Initial page replay | ≤ 128 events | protocol bound (SYSTEM-DESIGN §5) |

### 14.2 Virtualization

Every unbounded list (Inbox, Timeline, DAG nodes, file tree, event browser) is
virtualized with stable row heights (compact modes included). 1 000-row scroll is a
frame-budget test, not an aspiration.

### 14.3 Streaming

Agent/PTY/diff streams render via a dedicated fast path: append-only rendering
(never re-diffing the whole transcript), chunk-batched at animation-frame
granularity, dropped-frame counting surfaced in diagnostics. The UI never blocks
paint on IPC parsing (worker-side decode).

### 14.4 Zero layout shift

Streaming text appends without reflow (pre-measured min-heights, no autoscroll
fights: autoscroll follows the stream only when the user is already at the bottom —
scrolling up is sacred, a "jump to live" pill appears).

### 14.5 Motion language

- Durations: micro 80 ms, standard 160 ms, large 320 ms. Easing:
  `cubic-bezier(0.2, 0, 0, 1)` (decelerate). 120 Hz-capable = motion is
  transform/opacity only, compositor-only, never layout-driven.
- **Snap defaults**: panels (inspector, popovers, dial popover) animate open in
  160 ms and *snap closed* (0 ms) — closing is never in the user's way. Full
  `prefers-reduced-motion` support: all motion collapses to opacity fades ≤ 80 ms
  or nothing (design-system §a11y).
- Badges/counts never animate; escalations use color + iconography, not motion.
- No motion on streaming content (tokens don't fade in; they appear).

---

## 15. Theming & Density

Dual light/dark themes from the token system; **VS Code / OpenVSX theme import**
(the importer lives in `packages/design-tokens`, specified in the design-system doc)
applies to the shell with a verification pass — imported themes that fail contrast
or state-semantic checks are flagged with the failing tokens listed, and the
fallback stays one toggle away (never a silent bad theme). Density: comfortable /
compact per view (§5.5). Font size follows OS scaling; the layout reflows
gracefully down to 1024 × 640 (minimum supported window).

---

## 16. Error, Empty & Degraded States (contract)

Every surface specifies its honest states (D6-5 makes these ACs):

- **Daemon down**: global banner ("daemon stopped — start / diagnose"), all live
  regions freeze on last frame with a timestamp; commands queue is *not* offered —
  nothing silently pretends.
- **Empty Inbox**: "Nothing needs you. 3 workflows running, next review est. 18m" —
  contextual, never a bare illustration.
- **Projection lag**: if the daemon's cursor stalls (> 2 s), a subtle "syncing…"
  state on the region's header — not a spinner over the content.
- **Unknown quota** (prober can't read): hatched bar + "unknown" — never zero,
  never full.

---

## 17. Cross-References

| Topic | Story |
|---|---|
| Welcome & local discovery | D6-1 |
| Autonomy Dial status bar & mid-run policy UX | D6-2 |
| Decision Cards & Lineage inspector | D6-3 |
| Account switcher & quota failover UX | D6-4 |
| Reversible actions, empty states, F6, streaming/motion | D6-5 |
| A11y, screen-reader verbosity, i18n | D6-6 |
| Desktop shell, 4-mode canvas, inspector tabs, palette (construction) | D5 |
| Mobile counterparts (pairing, tabs, push, offline queue, PTY takeover) | D7 |

Component primitives referenced here are specified in
[DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md).
