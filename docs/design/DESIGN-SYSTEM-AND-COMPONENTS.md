# TammaDesktop — Design System & Component Specifications

**Version:** 1.0.0
**Status:** Design Baseline (input to `packages/design-tokens` — D5 shell, D6/D7 UX stories)
**Surfaces:** Desktop web (Tauri 2 WebView — CSS custom properties) + Mobile (Expo React Native theme tokens)
**Companion documents:** [DESKTOP-UI-UX-DESIGN.md](./DESKTOP-UI-UX-DESIGN.md) · [MOBILE-COMPANION-UX-DESIGN.md](./MOBILE-COMPANION-UX-DESIGN.md) · [DESIGN-STORIES.md](./DESIGN-STORIES.md)

---

## 1. Principles

1. **Token-first, one source.** No component hard-codes a color, size, duration, or
   string. Every visual constant is a token defined once in
   `packages/design-tokens` and emitted for both surfaces: **CSS custom properties**
   (desktop) and a **React Native theme object** (mobile). The generated files are
   build artifacts — editing them by hand fails CI.
2. **Dual-surface parity.** A component exists on both surfaces or it explicitly
   states its single surface. Same anatomy, same states, same a11y contract; only
   density and input modality differ.
3. **Semantic over primitive.** Components consume semantic tokens
   (`--state-running`, `--border`), never raw palette values. Theme importers and
   Material You only have to satisfy the semantic layer.
4. **Honest states are states.** "Unknown", "syncing", "offline" are first-class
   component states with defined visuals — not omitted or approximated.
5. **Accessibility is a component contract**, not a retrofit: every primitive ships
   with its screen-reader contract (name, role, announcements) in its spec.

---

## 2. Tokens — the source of truth

`packages/design-tokens/src/tokens.ts` is the single definition; generators emit
`tokens.css` (desktop) and `tokens.rn.ts` (mobile). Shape:

```ts
export const tokens = {
  color: {
    /* primitives */  ink950: '#0b0d10', … snow50: '#fafbfc',
    /* semantic (light/dark pairs resolved by theme) */
    background: ..., foreground: ..., card: ..., popover: ..., muted: ...,
    secondary: ..., border: ..., ring: ..., primary: ..., primaryForeground: ...,
    accent: ..., destructive: ..., warning: ..., success: ..., info: ...,
    codeBackground: ..., chart1..6: ...,
    /* workflow-state semantics (the product's core vocabulary) */
    stateRunning: ..., stateSuspended: ..., stateWaitingInput: ...,
    stateEscalated: ..., stateDone: ..., stateError: ..., stateUnknown: ...,
    /* account accents (multi-account identity) */
    account1..8: ...,
  },
  space:  { 0: '0px', 1: '4px', 2: '8px', 3: '12px', 4: '16px', 6: '24px', 8: '32px', 12: '48px' },
  radius: { sm: '6px', md: '10px', lg: '14px', pill: '999px' },
  font:   { sans: '–system-ui-stack–', mono: '–ui-mono-stack–' },
  type:   { xs: 12, sm: 13, md: 14, lg: 16, xl: 20, xxl: 28, lhTight: 1.25, lhBody: 1.5 },
  motion: { micro: '80ms', standard: '160ms', large: '320ms',
            ease: 'cubic-bezier(0.2, 0, 0, 1)' },
  z:      { base: 0, sticky: 10, popover: 100, toast: 200, palette: 300 },
  touch:  { minTarget: '44px' },   /* mobile a11y floor */
} as const;
```

### 2.1 CSS emission (desktop)

```css
:root {                       /* dark = default (control-plane posture) */
  --background: var(--tmm-ink950);  --foreground: var(--tmm-snow50);
  --card: …;  --border: …;  --primary: …;  --ring: …;
  --state-running: …;  --state-escalated: …;  …
  --space-2: 8px;  --radius-md: 10px;  --font-mono: …;
}
:root[data-theme="light"] { … }     /* every semantic token re-resolved */
```

Rules: state colors must meet ≥ 3:1 against `--background` *with text on top of
their surface at ≥ 4.5:1* (D6-6 gates; the CI contrast checker validates both
themes plus any imported theme).

### 2.2 React Native emission (mobile)

```ts
export const tammaTheme = {
  colors: { background, foreground, card, border, primary, ring,
            stateRunning, stateSuspended, stateWaitingInput, stateEscalated,
            stateDone, stateError, stateUnknown, account1..8, … },
  spacing: { xs: 4, sm: 8, md: 12, lg: 16, xl: 24, xxl: 32 },
  radius: { sm: 6, md: 10, lg: 14, pill: 999 },
  type: { xs: 12, sm: 13, md: 14, lg: 16, xl: 20, xxl: 28 },
  motion: { micro: 80, standard: 160, large: 320 },   /* ms, reduced-motion aware */
} as const;
```

### 2.3 Typography

Two families only: **sans** (UI) and **mono** (code, diffs, terminal, seq ids,
event types). Scale: `xs 12` (metadata), `sm 13` (dense lists), `md 14` (body),
`lg 16` (composer input, emphasis), `xl 20` (page titles), `xxl 28` (welcome /
empty-state headlines). Line heights: 1.25 tight (titles/pills), 1.5 body. Mono is
never used for prose; sans is never used for code. Minimum rendered size 12 px;
OS text-scaling respected (layout reflows, truncation never ellipsizes meaning —
wrap or expand instead).

### 2.4 Spacing, radius, elevation

4 px base grid (`--space-*` above — no odd values anywhere). Radii: `sm` chips,
`md` cards/inputs, `lg` panels/dialogs, `pill` state pills. Elevation is border +
subtle shadow only (2 levels) — the system is flat; depth communicates popover vs
surface, nothing more. Focus ring: 2 px `--ring` offset 2 px, **always visible**
(never `outline: none`), thickness doubles on `:focus-visible` vs pointer focus.

---

## 3. Themes & Importers

### 3.1 Built-in dual themes

`tamma-dark` (default) and `tamma-light` — the token sets above, both CI-validated
against the contrast gates (§6). Follows OS `prefers-color-scheme` by default with
a manual override (Settings + palette command + quick toggle in the status bar's
theme chip).

### 3.2 VS Code / OpenVSX theme importer

Import path: Settings → Appearance → "Import VS Code theme (.json)" (OpenVSX
registry downloads produce the same file shape). The importer
(`packages/design-tokens/src/importers/vscode.ts`):

1. Maps token roles in priority order — theme `editor.background` → `--background`,
   `editor.foreground` → `--foreground`, `sideBar.background` → `--card`,
   `panel.border`/`editorWidget.border` → `--border`, `focusBorder` → `--ring`,
   `button.background` → `--primary`, `list.activeSelectionBackground` →
   `--secondary`, `editorError/Warning/info.background`+`foreground` →
   `--destructive/--warning/--info`, `terminal.background` →
   `--code-background`, `gitDecoration.added/…deleted/…modified` → diff add/del
   tokens, `chart.*` → `--chart-1..6`.
2. **State tokens are never guessed** from the VS Code palette: workflow-state
   colors keep the built-in Tamma values unless an explicit, contrast-passing
   override is provided. (A pretty theme that makes "escalated" and "done"
   indistinguishable is rejected.)
3. **Verification pass** (blocking): the imported theme runs the same contrast
   suite as the built-ins; failures are reported as a *token list* ("`--border`
   2.1:1 against `--background`"), the theme is applied only as a preview, and
   one click restores the previous theme. No silent bad themes (D6-6 AC).
4. Imported themes are stored as user theme files under `~/.tamma/themes/` and
   round-trip (export = same JSON).

### 3.3 Material You (Android)

On Android 12+, the mobile app can adopt the user's dynamic color
(`@android:style/Theme.Material3.DynamicColors`): the importer maps Material You
roles (primary/secondary/tertiary containers, surfaces, outline) onto the semantic
token set, then runs the mobile contrast gates. Failures (common with low-contrast
wallpaper palettes) fall back to `tamma-dark`/`tamma-light` with a Settings note —
honest, not silent. Account accent chips and workflow-state colors **never** adopt
Material You (their identity/semantics are product-fixed).

---

## 4. Component Primitives (v1 catalog)

Spec format per primitive: **Purpose · Props · Anatomy · States · A11y · Notes**.
All desktop primitives are React + Tailwind (token classes only) in
`apps/desktop/src/components/`; mobile twins in `apps/mobile/src/components/`.
Every primitive is unit-tested for states + a11y contract (D6-6 CI).

### 4.1 `WorkflowCard`

- **Purpose:** the unit of workflow attention — Inbox rows (desktop §5.1), Workflows
  tab rows (mobile §3.2).
- **Props:** `workflow: WorkflowSummary; density: 'comfortable'|'compact'; badges?;
  actions: InboxAction[]; onOpen(workflowId); primaryAction?: DecisionRef`.
- **Anatomy:** state pill · id+title · age/decision badge (header) → progress +
  phase · provider chain (body) → pending-decision preview line (optional) → action
  footer (pin/snooze/settle/archive + open).
- **States:** `running | suspended | waiting-input | escalated | done | error |
  snoozed` (+ pinned modifier). Virtualized container; 96/64 px densities.
- **A11y:** role `listitem` within `list`; label = "workflow <title>, <state>,
  <phase>, <decision-count> decisions pending"; state change announces politely.
- **Notes:** renders from `workflow.summary` deltas only (SYSTEM-DESIGN §5
  partitioning); progress is the lifecycle phase machine, never synthetic.

### 4.2 `StatePill`

- **Purpose:** the workflow/document state vocabulary, rendered consistently.
- **Props:** `state: WorkflowState | DocumentPhase; size: 'sm'|'md'; withIcon?`.
- **Anatomy:** pill shape, 6 px radius→pill, state token color + 12 px label +
  dot/icon.
- **States:** the seven state tokens + `unknown` (hatched fill — "unknown" is a
  first-class state).
- **A11y:** color is never the only signal — icon + text always present; the pill
  is a static `text` node (announcement comes from the parent card).

### 4.3 `AutonomyDial`

- **Purpose:** the 70–100 autonomy policy control (status bar compact, popover
  full, mobile Settings full) — D6-2 owns the UX story.
- **Props:** `value: 70..100; tickMarks: PolicyTick[]; overrides?: OverrideRow[];
  onChange(value)` (daemon-gated; emits `POLICY.CHANGED` via the command surface).
- **Anatomy (full):** slider 70–100 · labeled notches at each always-escalate
  class's allowed-from level · live effect summary line · per-doc-type override
  list. Compact: numeric + mini-gauge.
- **States:** idle · dragging (value announced live) · `policy-pending` (daemon
  round-trip, ≤ 50 ms — disabled visual only during round-trip, never optimistic
  value).
- **A11y:** role `slider` with `aria-valuemin=70 max=100`, arrow-key operable in 1
  (⇧: 5); live region announces "autonomy 84 — deployments escalate, reviews
  auto-accepted" (verbosity-aware, §6).
- **Notes:** the UI cannot render a tick below the Epic-43-style always-escalate
  floor — the daemon is the enforcer; the component hides nothing.

### 4.4 `DocumentCard`

- **Purpose:** a typed work document (Findings, Decomposition, Review, …) anywhere
  it appears: lineage view nodes, chat embeds, mobile lineage compact.
- **Props:** `doc: DocumentRef; phase: LifecyclePhase; summary: string; actions?;
  onOpen(docId)`.
- **Anatomy:** type icon + type label + id (mono) → one-line validated summary →
  `LifecycleRing` (right) → action row (open/accept/revise per context).
- **States:** phase-driven via the ring; `invalid` renders the ring red at
  `validate` + an error-count chip (never hides validator output).
- **A11y:** label = "document <type> <id>, <phase>, <summary>"; the ring is
  decorative with its state duplicated in the label.
- **Notes:** summaries are the document's own projection fields — never
  client-side truncated payloads.

### 4.5 `LifecycleRing`

- **Purpose:** the `produce → validate → review → revise → accept` lifecycle as a
  compact ring (document detail, lineage nodes, decision context) — D6-3.
- **Props:** `phase: 'produced'|'validating'|'validated'|'in-review'|'revising'|
  'accept'|'accepted'|'escalated'; size: 'sm'|'md'|'lg'; roundsUsed?: number;
  roundsMax?: number`.
- **Anatomy:** 5 arc segments + filled current arc; revise round counter chip
  (`2/3`) when > 0; escalated state renders a notch + escalation color.
- **States:** per phase; `escalated` is red-with-notch (typed-unhandleable
  outcome); `revising` shows the bounded-rounds meter.
- **A11y:** decorative (parent label carries phase text); if standalone, role
  `img` with `aria-label` "lifecycle: in review, round 2 of 3".

### 4.6 `DecisionCard`

- **Purpose:** the human-decision surface — Inbox primary content, chat inline
  escalations, mobile Inbox tab; always-escalate approvals render here (desktop
  §5.1/§7.1, mobile §3.1) — D6-3.
- **Props:** `decision: DecisionRef; subject: DocumentRef; context: AutonomyContext;
  actions: ('accept'|'revise'|'escalate-later'|'ask')[];
  onRespond(decisionId, response, notes?, commandId)`.
- **Anatomy:** `⚑ DECISION REQUIRED` + age + why-line (autonomy reason) → subject
  document + severity/finding chips → compact context (issue, repo, diff-summary
  link) → action buttons + notes composer (revise).
- **States:** `pending | submitting (receipt round-trip) | resolved-elsewhere
  (409-conflict, honest notice) | revoked`; always-escalate variant = destructive
  border + class label.
- **A11y:** heading level 3; actions are real buttons with distinct labels; the
  conflict notice is `role=alert`; never auto-focused away from the user's flow.
- **Notes:** responses are idempotent commands (`command_id`) — the component
  renders the *daemon's* receipt, never an optimistic "sent".

### 4.7 `ProviderAccountChip`

- **Purpose:** account identity everywhere — composer bar, status bar, quota
  widgets, mobile account picker — D6-4.
- **Props:** `account: ProviderInstanceSummary; showQuota?: 'none'|'session'|'full';
  interactive?: boolean; onPick?`.
- **Anatomy:** accent-color dot (account1..8) + display name + optional live quota
  bar + state icon (active/failed/exhausted).
- **States:** `active | in-use (by workflow wf-N) | exhausted | errored | unknown
  (probing — hatched)`; hover/tap = full `QuotaBar` popover + chain position.
- **A11y:** label = "account <name>, <state>, session <pct>, weekly <pct>";
  interactive form is a `menuitem` in the account picker menu.

### 4.8 `QuotaBar`

- **Purpose:** usage windows (session/weekly/monthly) — status bar, Cost tab,
  account popovers, mobile Cost tab.
- **Props:** `window: 'session'|'weekly'|'monthly'; usedPercent?: number (nullable);
  resetsAt?: ISO; threshold?: number (default 0.9)`.
- **Anatomy:** track + fill + threshold notch + `resetsAt` caption; nullable data
  renders a hatched fill labeled "unknown".
- **States:** `ok (< threshold) | approaching (≥ threshold, amber) | exhausted
  (full + destructive) | unknown (hatched)`. Never animates; never fake-zero.
- **A11y:** role `meter` with `aria-valuenow` (or `aria-valuetext="unknown"`), and
  the resets caption inside the label.

### 4.9 `FailoverNotice`

- **Purpose:** quota failover events — status bar hover panel, Cost tab trail,
  mobile Cost tab, toast form for mid-workflow failover — D6-4.
- **Props:** `failover: FailoverEventRef; variant: 'toast'|'banner'|'row';
  onInspect(handoffId)?`.
- **Anatomy:** `⇄ <from> → <to>` · reason (quota window exhausted / sustained
  errors) · resets note · [inspect ContextHandoff] link.
- **States:** `active (failover in progress, spinner + honest "handing off") |
  completed (link to handoff summary) | reverted (quota reset, chain restored)`.
- **A11y:** toast variant is `role=status` (polite); the ContextHandoff summary
  opens as a dialog with the full delta/checkpoint summary (mono, scrollable).

### 4.10 `BudgetRing`

- **Purpose:** spend-cap consumption — Cost & Quotas inspector tab, mobile Cost
  tab.
- **Props:** `spent: Money; cap: Money; period: 'day'|'week'|'month'`.
- **Anatomy:** SVG ring (conic) + center amount + period caption.
- **States:** `ok | approaching (≥ 90 %, amber) | exceeded (destructive — and the
  daemon gates new dispatches, the ring just reports it)`.
- **A11y:** role `img` + `aria-label` "budget 12 dollars 40 of 20 this week,
  62 percent"; center text is real text (contrast-safe).

### 4.11 `DiffFileTree`

- **Purpose:** file list for a diff scope — Diff inspector tab, mobile diff
  summary.
- **Props:** `files: DiffFileSummary[]; onOpen(file); filter?: string`.
- **Anatomy:** virtualized tree (collapsible dirs) · per-row: name (mono),
  `+adds −dels` chips, per-file mini-bar, status icon (added/modified/deleted/
  renamed).
- **States:** rows can be `pending-comment` (annotation marker) or
  `reviewed-flagged`; selection follows the open file.
- **A11y:** role `tree`/`treeitem`; label includes adds/dels; keyboard
  expand/collapse (←/→).

### 4.12 `AnnotatableDiff`

- **Purpose:** the diff renderer with inline review comments — Diff tab, mobile
  diff review.
- **Props:** `diff: DiffHunks; scope: 'turn'|'task'|'workflow'|'pr'; readOnly?`
  (scrub mode pins readOnly); onComment(range, note)`.
- **Anatomy:** gutter (line numbers + comment markers) + code (mono, web-worker
  syntax highlight, word-level intra-line) + hover/click line affordance → inline
  comment composer.
- **States:** `live | pinned-to-seq (read-only, banded header) | streaming
  (appending hunks)`; virtualized rows; 0 dropped frames @ 5k lines.
- **A11y:** diff regions are `role=region` labeled by file; line groups use
  `aria-describedby` for comments; comments are form fields with labels; SR users
  get a "hunk list" navigation mode (N/⌘N between hunks).
- **Notes:** comments persist through the document Review surface (D6-3), never
  component-local state.

### 4.13 `TerminalDrawer`

- **Purpose:** PTY surface — Inspector Terminal tab (embedded) and the mobile
  remote terminal (D7-6) — the drawer form is the expandable full-width variant.
- **Props:** `session: PtySessionRef; lease: LeaseState; onTakeover?; variant:
  'tab'|'drawer'|'mobile'`.
- **Anatomy:** header (writer-lease indicator + session label) + xterm surface
  (canvas/WebGL pinned, ADR-D1) + footer (scrollback position, ring-buffer cap
  notice).
- **States:** `read-only-tail (amber header: writer = <who>) | you-hold-lease
  (green) | takeover-pending | detached (reconnecting…, last-frame timestamped)`.
- **A11y:** xterm's screen-reader buffer mode enabled; a "recent output" SR digest
  action (verbosity-aware); all controls labeled.
- **Notes:** 8 MiB scrollback cap with blob overflow — the cap is visible, not
  silent.

### 4.14 `PreviewPanel`

- **Purpose:** app preview — Inspector Preview tab.
- **Props:** `server: DiscoveredServer | null; preset?: device widths; onOpenExternal`.
- **Anatomy:** URL bar (discovered port + path) + sandboxed webview + preset
  width controls + refresh.
- **States:** `running | starting (honest "dev server booting — 2.1s") | stopped
  (empty state + start action) | error (daemon's last-known reason)`.
- **A11y:** the frame is labeled; external-open carries the URL in its accessible
  name; no keyboard trap inside the preview (Esc always exits).

### 4.15 `TimelineStream`

- **Purpose:** the DCB event stream list — Timeline canvas mode (with scrubber) and
  DCB Events inspector tab (filter-only variant).
- **Props:** `events: TimelineEvent[]; cursor: SeqCursor; mode: 'timeline'|'browser';
  onOpenEvent(event)`.
- **Anatomy:** density ribbon (bucketed counts, error/failover buckets red) +
  virtualized rows: timestamp (mono) + event type (mono, colored by family) +
  one-line data summary.
- **States:** `live (auto-follow) | paused (user scrolled up — "jump to live"
  pill) | pinned-to-seq (read-only band) | syncing (cursor-gap resync)`.
- **A11y:** rows are `log` items announced per the verbosity setting (§6);
  event type + summary always in the row label.
- **Notes:** ≤ 128 events per initial page (PRODUCT-SPEC replay bound); windowed
  fetch on scroll.

### 4.16 `EventScrubber`

- **Purpose:** the DCB time-travel cursor (desktop §7.2).
- **Props:** `range: [firstSeq, lastSeq]; cursor: number; density: Bucket[]; onScrub
  (seq); onFork?; onResumeLive()`.
- **Anatomy:** track + density ribbon overlay + cursor thumb + seq labels +
  read-band header ("state as of seq N — read-only") + [Resume live] [Fork view].
- **States:** `live (thumb at right, live badge) | scrubbing | pinned`.
- **A11y:** role `slider` (min=firstSeq, max=lastSeq, now=cursor), arrows step
  event/bucket (`⌥`), value announced; "Resume live" is an adjacent button.

### 4.17 `DagBoard`

- **Purpose:** decomposition task graph — Canvas ⌘3.
- **Props:** `dag: DecompositionGraph; criticalPath?: string[]; selectedTask?;
  onSelect(taskId)`.
- **Anatomy:** pan/zoom canvas (auto-fit) · nodes: id + title + size est + state
  icon + running-account chip · edges: `dependsOn` (critical path emphasized) ·
  legend · selected-node footer (jump-to Diff/Terminal).
- **States:** node states `pending|running|done|failed|blocked`; `read-only` (the
  graph is a view of a validated document); `propose-revision` (drag re-parent
  proposes a revision — never silent edits).
- **A11y:** full keyboard navigation (arrows along edges, Enter select); a
  table-mode toggle presents the DAG as an accessible task list for SR users
  (identical data, linear order = topological).
- **Notes:** rendering budget: 500 nodes / 1 000 edges at 60 fps.

### 4.18 `Composer`

- **Purpose:** the rich input surface (desktop §8; mobile shares semantics in
  compact form — prompt composer in Chat/steer contexts).
- **Props:** `context: ComposerContext (account, role, autonomy, worktree);
  attachments; mode: 'chat'|'steer'; onSend({text, attachments, choice:
  'queue'|'steer', commandId?})`.
- **Anatomy:** attachment strip → textarea (auto-grow, 56 px min/40 % max) →
  context bar (4 dropdowns) → send. Slash menu on `/`; paste-to-file on large
  paste.
- **States:** `idle | streaming (queue-vs-steer choice surfaced) | sending |
  attachment-uploading (send disabled with reason) | offline (mobile: queues with
  honest state chip)`.
- **A11y:** label "message composer"; queue-vs-steer is a radio group announced
  before send; draft stash announced ("draft saved") politely.

### 4.19 `CommandPalette`

- **Purpose:** ⌘K universal action surface (desktop §11).
- **Props:** `commands: CommandRegistry; dynamicItems (workflows, projects, docs,
  accounts); onRun(command)`; rebindable via registry ids.
- **Anatomy:** input + grouped results (commands / workflows / issues / docs /
  accounts) + footer hint bar; scope prefixes (`>`, `#`, `wf`, `@`).
- **States:** `open (< 50 ms) | searching | no-results (teaching empty state)`.
- **A11y:** role `dialog` + `aria-expanded` trigger; results are `listbox`/
  `option`; full keyboard by construction; opens with focus in input, `Esc`
  closes and restores prior focus.

### 4.20 `SnoozeMenu`

- **Purpose:** the snooze affordance + wake contract — Inbox cards, DecisionCards
  (escalate-later), mobile.
- **Props:** `onSnooze(until: SnoozePreset | DateTime); currentSnooze?`.
- **Anatomy:** preset list (1h / 4h / tomorrow 9am / custom) + "reappears with a
  snoozed chip; unsnooze anytime" caption + wake countdown in the snoozed chip.
- **States:** preset selection; custom opens a datetime popover (guarded to the
  future); snoozed cards show `⏰ until 16:02 · unsnooze`.
- **A11y:** menu role; every option labeled with the wake time; snoozing
  announces "snoozed until 16:02 — card hidden, decision badge remains".

### 4.21 `ConnectionStatusDot`

- **Purpose:** connection truth — rail (desktop), status bar transport (desktop),
  mobile header, pairing states.
- **Props:** `state: 'ok-lan'|'ok-tailscale'|'ok-relay'|'reconnecting'|'offline'|
  'revoked'|'down'; detail?: string; onOpenDiagnostics?`.
- **Anatomy:** 10 px dot + label (when space) + tooltip/popover with transport,
  latency/last-sync, cursor position, diagnostics link.
- **States:** per the table in MOBILE-COMPANION-UX §8 (colors: green/green/blue/
  amber/gray/red; amber pulses ≤ 1 Hz, the only animation in the system allowed
  on a status indicator).
- **A11y:** dot is `role=status` with the full text label; state changes announce
  politely (verbosity-aware).

---

## 5. Iconography & Motion

- **Icons:** 16/20/24 px stroke set (lucide-style, single source in
  `design-tokens/icons`). State icons are mandatory companions to state colors
  (§6). Icon-only buttons always carry `aria-label`.
- **Motion:** only the token durations/easing (§2). Allowed: panel open (160 ms),
  popover fade (80 ms), toast slide (160 ms), dial thumb (micro). Forbidden: badge
  animation, streaming-text animation, scroll-triggered animation, parallax.
  Snap-close rule: panels close at 0 ms. `prefers-reduced-motion`: everything
  collapses to ≤ 80 ms opacity fades or none (§6).

---

## 6. Accessibility Contract (component-level; story D6-6 owns the gates)

### 6.1 Contrast & targets

- WCAG 2.1 AA: text ≥ 4.5:1 (≥ 3:1 for ≥ 20 px semibold), UI components ≥ 3:1 —
  enforced by CI on **both built-in themes, every imported VS Code theme, and the
  Material You mapping**.
- Touch targets ≥ 44 × 44 px on mobile (spacing tokens guarantee hit areas; visual
  size may be smaller with padded hit slop).
- Focus visible everywhere; `F6` region landmarks (desktop §13); no keyboard traps
  (preview, terminal, modals — Esc always escapes).

### 6.2 Screen-reader 3-verbosity engine announcements

A single announcement engine (`packages/client-runtime/src/a11y/announcer.ts`)
wraps every engine-state transition (daemon/workflow/provider/transport events the
UI projects). Three user settings (Settings → Accessibility, default `standard`):

| Level | Announces | Examples |
|---|---|---|
| **quiet** | only human-action-required transitions | "Decision required: Review r-44." "Workflow errored." |
| **standard** | state transitions that change what the user can do | + "Workflow wf-8f2 suspended, waiting for review." "Account switched to kimi_k3.1_pro." "Reconnected over LAN." |
| **verbose** | full narrated engine state (the power-user / a11y-testing mode) | + "Phase entered: review. Document Decomposition d-12 validated. 14 events in the last minute. Quota claude_work weekly 71 percent." |

Mechanics: `aria-live=polite` region for standard/verbose; `assertive` reserved for
decision-required and error. Announcements are deduplicated (same-state repeats
collapse) and rate-limited (max 1 per 1.5 s under bursts — a burst collapses into
"…and 12 more events"). Every announcement is a string from the i18n catalog
(§6.3), never inline text — the catalog is the same for `quiet/standard/verbose`
templates.

### 6.3 Internationalization

- **No inline strings.** All UI text (including a11y announcements, empty states,
  error notices, notification templates) externalized to
  `packages/design-tokens/locales/<lang>.json` (desktop) + `apps/mobile/locales`
  (shared source of strings where possible).
- CI check: a string-extraction lint fails on any new hard-coded literal in
  component render paths; a pseudo-localization (äüçç-℮-í expansion) build must
  lay out without truncation — catches both missing externalization and
  fixed-width assumptions.
- v1 locale scope: `en` baseline + the externalization + CI gates (translation
  itself is future work; the *mechanism* is v1, D6-6 AC).

---

## 7. Versioning & Governance

- Tokens are semver'd; a breaking token change (rename/removal) bumps the
  `@tamma/design-tokens` major and lists the migration. Component specs in this
  document are the review baseline: a PR that changes a primitive's anatomy,
  states, or a11y contract must update this document in the same PR.
- The contrast + a11y + pseudo-loc CI suite is the enforcement surface
  (D6-6's test plan); token files are generated artifacts — hand edits fail CI.
