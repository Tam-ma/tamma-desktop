# Tamma Desktop — Visual System

**Status:** Implemented on `feat/ui-theme-overhaul`
**Scope:** `apps/desktop` (Tauri 2 + Svelte 5 + Tailwind 4)
**Replaces:** the "Quiet Studio 2.0" tokens in `apps/desktop/src/app.css`
**Companions:** [DESKTOP-UI-UX-DESIGN.md](./DESKTOP-UI-UX-DESIGN.md) (layout and behaviour, unchanged) · [DESIGN-SYSTEM-AND-COMPONENTS.md](./DESIGN-SYSTEM-AND-COMPONENTS.md)

---

## 1. Direction

The model for how Tamma Desktop should feel is the **Claude desktop app** (Claude for
Windows and macOS). T3 Code stays as a secondary reference for the agent-specific
surfaces Claude desktop does not have (sub-agent dock, diffs, providers).

We take interaction patterns and overall feel. We do **not** take Anthropic's logo,
name, wordmark, illustrations, typefaces or brand colours. Tamma keeps its own name,
its own violet accent and its own neutral ramp (section 3 lists the exact values;
none match Anthropic's palette).

### 1.1 Patterns taken from the Claude desktop app

| # | Pattern | Where it lands in Tamma |
|---|---------|-------------------------|
| C1 | Window title bar blended into the app. Windows: one themed bar with built-in minimize / maximize / close. macOS: traffic lights inset into the sidebar header. | Title bar (section 6) |
| C2 | Calm, full-height left sidebar: search at the top, then conversations and projects, with account-level destinations pinned at the bottom. | Sidebar (5.1) |
| C3 | Conversation in a centred, readable column with generous line height. | Thread (5.2) |
| C4 | The person's messages sit in soft rounded bubbles; the assistant's reply is plain prose with no bubble and no avatar column. | Thread (5.2) |
| C5 | A single composer docked to the bottom of the conversation, edge to edge across the centre pane under one top divider, that grows with the text, with its controls in one row inside it and a round send button. | Composer (5.3) |
| C6 | Warm neutral surfaces in light and dark. Surfaces are separated by tone and hairlines, not by bright outlines. | Tokens (3) |
| C7 | Restrained accent: only primary actions, focus and selection. Colour otherwise means status. | Tokens (3), buttons (5.6) |
| C8 | Quiet settings: a section list on the left and one plain page of grouped rows on the right. | Settings (5.5) |
| C9 | Small, quick motion: fades and 1–2 px shifts, nothing bouncy. | Motion (4.5) |

### 1.2 Ideas kept from T3 Code (secondary)

| Idea | T3 source | Where it lands |
|------|-----------|----------------|
| 40 px themed title bar height on Windows/Linux; controls drawn in the app's own colours | `apps/desktop/src/window/DesktopWindow.ts:48`, `:322-343` | Title bar height and control colours (6) |
| macOS inset traffic lights with the content padded clear of them | `apps/desktop/src/window/DesktopWindow.ts:59-60`, `:327-333` | macOS inset (6.3) |
| One set of named geometry tokens so sidebar, palette and toolbar controls cannot drift | `apps/web/src/index.css:99-112` | Radius and control-height tokens (4) |
| Dense metadata sizes (11 px) as a named step, not ad-hoc values | `apps/web/src/index.css:177-186` | `text-2xs` (4.1) |
| Low-contrast separators plus hover/selected fills instead of boxed rows | `apps/web/src/index.css:1188-1228` | `line` token, sidebar rows (5.1) |
| Compact tab strip for sub-agents with a status dot per tab | T3 thread tabs / terminal drawer | Sub-thread dock (5.4) |

### 1.3 What was wrong before

References are to `main` at `d03eaec`.

- Every separator, card and control used the same bright 3:1 border
  (`--color-border: #8490a5`, `apps/desktop/src/app.css:16`), so the window read as a
  grid of outlines. `border-border` appears 127 times in components.
- Cool blue-slate surfaces with five close elevation steps (`app.css:10-15`).
- The accent was used for decoration (section icons, list glyphs) as well as for
  actions, so nothing read as primary.
- The conversation ran edge to edge with a label gutter
  (`src/lib/components/canvas/OrcRow.svelte:22-29`) and a composer boxed in by a
  full-width top border (`canvas/Composer.svelte:88-147`).
- The OS drew the title bar (`src-tauri/tauri.conf.json:14-23`), white on Windows.
- The top bar existed only above the centre pane (`canvas/CenterCanvas.svelte:16`),
  with a heavy bordered pill for limits and a boxed toggle group
  (`canvas/TopBar.svelte:34-81`).
- Fourteen different arbitrary font sizes (`text-[11.5px]`, `text-[12.5px]` …).

---

## 2. Principles

1. **Tone before lines.** Regions differ by surface tone. Where a line is needed it is
   a hairline (`line`). The 3:1 `border` is reserved for controls whose edge is the
   only thing that identifies them (text fields, switches, checkboxes, meters).
2. **Colour is information.** Green, amber, red, blue and teal mean a state. The violet
   accent means "this is the main action", "this has focus" or "this is selected".
   Icons and headings are neutral.
3. **One primary action per view.** `btn-primary` appears at most once per surface;
   everything else is secondary or ghost.
4. **Readable first.** Conversation text is 15 px / 1.65 at a 46 rem measure. Interface
   text is 13 px. Metadata is 12 or 11 px.
5. **Consistent geometry.** Sizes come from the scales in section 4, not ad-hoc values.
6. **Honest.** No placeholder data and no controls that do nothing. Unknown is shown as
   unknown.
7. **Plain words, no architecture.** Text says what the person can see or do, never
   how the app is built. The thing you talk to is "Tamma". The optional cloud feature
   is "Tamma AI" (two words, always). These never appear in English or Arabic text:
   "orc", "orchestrator", "daemon", "tammad", "Brain", "Lawh", "Saqr", "engine",
   "background service", "UI". Decisions are "decisions" (the list is "Reading"); phones
   are "mobile devices". When something is wrong the message is about Tamma ("Starting
   Tamma…", "Tamma couldn't start", with the technical reason under Details).
   `src/lib/copy-guard.test.ts` fails the build if an internal name reaches a catalogue
   value or component text. "Autonomy" carries a one-sentence explanation as a tooltip,
   in its popover and on its Settings page.
8. **Accessible by construction.** Every text/surface pair is checked in
   `apps/desktop/src/lib/themes.test.ts`; focus is always visible; motion respects
   `prefers-reduced-motion`.

---

## 3. Colour tokens

Defined in `apps/desktop/src/app.css` as Tailwind 4 `@theme` variables
(`--color-<name>` → `bg-<name>`, `text-<name>`, `border-<name>` …). Dark is the
default; light applies for `data-theme="light"` and for system-light with no explicit
choice; high contrast applies for `data-theme="high-contrast"`.

### 3.1 Roles

| Token | Role |
|-------|------|
| `chrome` | Sidebar, title bar over the sidebar, status bar |
| `bg` | Main canvas |
| `surface` | Cards, composer, inputs on canvas |
| `surface-2` | Inset areas, secondary button fill |
| `raised` | Selected segment, meter track on cards |
| `pop` | Popovers, menus, dialogs |
| `hover` / `active` | Row hover / selected row |
| `bubble` | **New.** The person's message bubble |
| `line` | **New.** Decorative hairline: pane dividers, card outlines, list rules |
| `border` | Edge of a control that needs it to be identifiable (≥ 3:1) |
| `border-strong` | Hover/emphasis edge, scrollbar thumb |
| `fg` / `muted` / `faint` / `dim` | Text, from primary to least prominent |
| `accent` / `accent-2` / `on-accent` | Primary action, focus ring, selection; hover step; text on accent |
| `ok` / `warn` / `danger` / `info` | Status |
| `steer` / `on-steer` | A message you sent straight to a sub-agent |
| `agent-msg` / `-surface` / `-border` | A message from another agent |
| `meter` | Meter track |
| `close` / `on-close` | **New.** Window close button hover (Windows convention) |

`line` is new because WCAG 1.4.11 asks for 3:1 only where the graphic is *required to
identify* a component or state. A divider between two panes, or the outline of a card
that already differs in tone, is not. Using the 3:1 colour for those is what made the
old theme heavy. `line` is therefore tested for a visibility floor (≥ 1.15:1 against
every surface it sits on) rather than 3:1, and controls keep `border`.

### 3.2 Values and measured contrast

"Worst text contrast" is the lowest ratio of that token against **all eight** surfaces
(`chrome`, `bg`, `surface`, `surface-2`, `raised`, `pop`, `hover`, `active`); in both
themes the worst case is on `active`.

**Dark (default)**

| Token | Value | Worst contrast | Requirement |
|-------|-------|----------------|-------------|
| `chrome` | `#171614` | — | |
| `bg` | `#1c1b19` | — | |
| `surface` | `#242321` | — | |
| `surface-2` | `#2a2826` | — | |
| `raised` | `#33312e` | — | |
| `pop` | `#282624` | — | |
| `hover` | `#292725` | — | |
| `active` | `#34322f` | — | |
| `bubble` | `#302e2b` | — | |
| `line` | `#3b3835` | 1.16 (on `bubble`) – 1.55 vs surfaces | ≥ 1.15 (decorative) |
| `border` | `#8e8982` | 3.68 | ≥ 3 |
| `border-strong` | `#aba59d` | 5.23 | ≥ 3 |
| `meter` | `#8e8982` | 3.68 | ≥ 3 |
| `fg` | `#f4f2ee` | 11.43 | ≥ 4.5 |
| `muted` | `#cbc6be` | 7.52 | ≥ 4.5 |
| `faint` | `#b3ada5` | 5.74 | ≥ 4.5 |
| `dim` | `#aaa49c` | 5.17 | ≥ 4.5 |
| `accent` | `#b9adff` | 6.38 | ≥ 4.5 |
| `accent-2` | `#cbc2ff` | 7.73 | ≥ 4.5 |
| `on-accent` | `#1a1633` | 8.69 on `accent`, 8.95 on `danger` | ≥ 4.5 |
| `ok` | `#5fd3a2` | 6.89 | ≥ 4.5 |
| `warn` | `#f3bd58` | 7.44 | ≥ 4.5 |
| `danger` | `#ffa198` | 6.57 | ≥ 4.5 |
| `info` | `#93c2ff` | 6.94 | ≥ 4.5 |
| `steer` | `#62e2cf` | 8.09 | ≥ 4.5 |
| `on-steer` | `#04201c` | 10.82 on `steer` | ≥ 4.5 |
| `agent-msg` | `#86cdf5` | 8.81 on its surface | ≥ 4.5 |
| `agent-msg-surface` | `#1c2630` | `fg` 13.72, `muted` 9.03 | ≥ 4.5 |
| `agent-msg-border` | `#5687a8` | 3.96 | ≥ 3 |
| `close` / `on-close` | `#c42b1c` / `#ffffff` | 5.66 | ≥ 4.5 |
| on `bubble` | | `fg` 12.11, `muted` 7.97, `faint` 6.08, `dim` 5.48, `accent` 6.76; `border` 3.90 | ≥ 4.5 (text), ≥ 3 (edge) |

**Light**

| Token | Value | Worst contrast | Requirement |
|-------|-------|----------------|-------------|
| `chrome` | `#f0eeea` | — | |
| `bg` | `#f8f7f4` | — | |
| `surface` | `#ffffff` | — | |
| `surface-2` | `#f1efeb` | — | |
| `raised` | `#e8e5e0` | — | |
| `pop` | `#ffffff` | — | |
| `hover` | `#eae7e2` | — | |
| `active` | `#e0ddd7` | — | |
| `bubble` | `#eceae5` | — | |
| `line` | `#dedad3` | 1.16 (on `bubble`) – 1.39 vs surfaces | ≥ 1.15 (decorative) |
| `border` | `#7f7972` | 3.17 | ≥ 3 |
| `border-strong` | `#57524c` | 5.70 | ≥ 3 |
| `meter` | `#7f7972` | 3.17 | ≥ 3 |
| `fg` | `#1d1b18` | 12.68 | ≥ 4.5 |
| `muted` | `#4c4842` | 6.70 | ≥ 4.5 |
| `faint` | `#5c5750` | 5.28 | ≥ 4.5 |
| `dim` | `#605b54` | 4.96 | ≥ 4.5 |
| `accent` | `#4a3bb5` | 6.00 | ≥ 4.5 |
| `accent-2` | `#3d3099` | 7.44 | ≥ 4.5 |
| `on-accent` | `#ffffff` | 8.13 on `accent`, 7.81 on `danger` | ≥ 4.5 |
| `ok` | `#0a5a3c` | 6.10 | ≥ 4.5 |
| `warn` | `#7a3d00` | 6.21 | ≥ 4.5 |
| `danger` | `#9f1f1f` | 5.76 | ≥ 4.5 |
| `info` | `#1b4698` | 6.52 | ≥ 4.5 |
| `steer` | `#075048` | 6.89 | ≥ 4.5 |
| `on-steer` | `#ffffff` | 9.33 on `steer` | ≥ 4.5 |
| `agent-msg` | `#075985` | 6.86 on its surface | ≥ 4.5 |
| `agent-msg-surface` | `#edf5fb` | `fg` 15.59, `muted` 8.24 | ≥ 4.5 |
| `agent-msg-border` | `#3f84b5` | 3.68 | ≥ 3 |
| `close` / `on-close` | `#c42b1c` / `#ffffff` | 5.66 | ≥ 4.5 |
| on `bubble` | | `fg` 14.29, `muted` 7.55, `faint` 5.95, `dim` 5.60, `accent` 6.76; `border` 3.58 | ≥ 4.5 (text), ≥ 3 (edge) |

**System** resolves to dark or light from `prefers-color-scheme`. The light values are
written twice in `app.css` (explicit and system); a test asserts the two blocks are
identical.

**High contrast** — pure black canvas, white text, solid edges. Every text and state
token exceeds AAA (7:1) on the canvas:

| Token | Value | Contrast on `#000000` |
|-------|-------|-----------------------|
| `fg` | `#ffffff` | 21.00 |
| `muted` | `#e0e0e0` | 15.91 |
| `faint` | `#c8c8c8` | 12.55 |
| `dim` | `#b4b4b4` | 10.13 |
| `accent` / `accent-2` | `#c4b8ff` / `#ddd5ff` | 11.65 / 15.04 |
| `ok` / `warn` / `danger` / `info` | `#6dfcb0` / `#ffd166` / `#ff9aa5` / `#9fd0ff` | 16.20 / 14.56 / 10.42 / 12.94 |
| `steer` / `agent-msg` | `#5ef0dc` / `#7ce8ff` | 14.97 / 14.84 |
| `line` and `border` | `#8a8a8a` | 6.08 (hairlines are solid here) |
| `border-strong` | `#ffffff` | 21.00 |
| `bubble` | `#141414` | `fg` 18.42, `muted` 13.96 |
| `close` / `on-close` | `#ff6b5e` / `#000000` | 7.52 |

Focus in high contrast is a 3 px white outline with a 2 px offset.

Status labels on tinted fills (`bg-ok/10`, `bg-warn/15`, `bg-steer/25` …) are checked
at the densest tint in use on `bg`, `surface`, `surface-2`, `raised` and `bubble`, and
stay ≥ 4.5:1.

---

## 4. Scales

### 4.1 Type

Font stack: system UI (`-apple-system`, `Segoe UI Variable`, `Segoe UI`, `system-ui`);
mono: `ui-monospace`, `SF Mono`, `Cascadia Code`, `Consolas`. No web fonts are loaded.

| Step | Size / line | Use |
|------|-------------|-----|
| `text-2xs` | 11 / 16 | Counters, timestamps, keyboard hints |
| `text-xs` | 12 / 16 | Metadata, secondary labels, small buttons |
| body (default) | 13 / 1.5 | Interface text, list rows, buttons, fields |
| `text-sm` | 14 / 20 | Composer text, dialog body |
| `text-prose` | 15 / 1.65 | Conversation text |
| `text-base` | 16 / 24 | Dialog titles, empty-state titles |
| `text-lg` | 18 / 28 | Page titles |

Weights: 400 body, 500 labels and buttons, 600 titles. No uppercase tracking labels;
section labels are 12 px medium in `faint`.

### 4.2 Spacing

4 px grid. Page gutters 24 px; card padding 16 px; row padding 8 px; control gap 8 px;
gap between related items 4 px. Conversation rows and the composer: the full width of the centre pane on 24 px gutters; running text in a row keeps a `max-width: 46rem` measure.

### 4.3 Radius

| Token | Value | Use |
|-------|-------|-----|
| `rounded-control` | 8 px | Buttons, fields, list rows, icon buttons |
| `rounded-card` | 12 px | Cards, popovers, menus |
| `rounded-bubble` | 18 px | Message bubbles |
| `rounded-composer` | 20 px | Composer, dialogs |
| `rounded-full` | pill | Chips, switches, send button, status dots |

### 4.4 Elevation

| Token | Use |
|-------|-----|
| none | Everything in the page flow. Cards use a hairline, not a shadow. |
| `shadow-composer` | Not used by the composer since it is docked (kept for themes) |
| `shadow-pop` | Popovers, menus, dialogs, toasts (includes a 1 px ring so the edge holds on dark) |

Dialogs sit on a `scrim` (black at 45 % dark / 30 % light).

### 4.5 Motion

| Token | Value | Use |
|-------|-------|-----|
| `--duration-fast` | 120 ms | Hover, pressed, colour changes |
| `--duration-base` | 180 ms | Popover/dialog fade, disclosure |
| `--ease-quiet` | `cubic-bezier(0.2, 0.8, 0.2, 1)` | Everything |

Only opacity, colour and transforms of a few pixels animate. Streaming rows never use
Svelte transitions (enforced by `src/lib/anti-leak.test.ts`). Under
`prefers-reduced-motion: reduce` all animation and transition durations collapse to
0.01 ms (asserted in `themes.test.ts`).

### 4.6 Focus

`:focus-visible` draws a 2 px `accent` outline with a 2 px offset on every interactive
element. Fields additionally switch their border to `accent`. The outline is never
removed without an equivalent replacement.

---

## 5. Component specifications

### 5.1 Sidebar — `src/lib/components/nav/LeftNav.svelte`

Pattern C2. Full window height, `chrome` surface, a single hairline on its inner edge.

- **Header (40 px):** part of the title bar row and a window drag region. Windows and
  Linux: the app name on the left. macOS: 78 px left inset for the traffic lights. A
  "Hide sidebar" button sits at the inner edge on all platforms.
- **Search:** one quiet 32 px row ("Search" + shortcut hint) that opens the command
  palette. No border; `surface-2` fill on hover.
- **Scratch:** the no-project conversation, same row style as projects.
- **Projects:** 12 px section label, then rows: status dot, name (13 px medium), one
  line of current task in `faint`, counters as plain text chips. Selected row uses
  `active` fill only — no accent bar. Hover uses `hover`.
- **Completed:** collapsed disclosure with the same rows.
- **Bottom group:** Providers, Usage, Tasks, Reading, Settings. Selected item uses
  `active` fill and `fg` text; the pending-count badge is the only accent.

### 5.2 Conversation — `canvas/OrcThread.svelte`, `canvas/OrcRow.svelte`

Patterns C3, C4.

- Every row spans the centre pane on 24 px gutters, the same edges as the composer's text. Running
  text (Tamma's replies, agent messages) keeps a 46 rem measure on the start edge; your
  message's bubble stays on the end edge, at most 85 % of the row or 46 rem.
- **Live cards** (requirements, debug and coding runs, tool approvals, caller info, start
  proposals, completion checks, interventions) are rows of the thread, placed when they
  happened, and use the row's full width. A card that waits stays answerable where it is;
  when one arrives or starts to wait, the thread scrolls to it like a new message. There is
  no separate box of cards between the thread and the composer.
- **Your message:** `bubble` fill, `rounded-bubble`, 16 × 10 px padding, aligned to the
  end edge, at most 85 % of the column.
- **Tamma's reply:** plain text at `text-prose`, no bubble, no author gutter. The
  streaming cursor is a 2 px `accent` bar.
- **Time:** 11 px `faint`, under the message, shown while the pointer is over it. The
  task divider above always carries the time, so nothing is hidden for good.
- **Task divider:** centred 12 px `faint` label between two hairlines, sentence case.
- **Decision prompt:** a `surface` card with a hairline, a status-coloured icon, the
  question and one secondary button. Colour is carried by the icon, not the border.
- **Direct message to a sub-agent** and **agent-to-agent messages** keep their teal and
  blue identities, on the column grid.
- **Empty state:** centred title + one sentence, no illustration.

### 5.3 Composer — `canvas/Composer.svelte`

Pattern C5.

- Docked to the bottom of the conversation, edge to edge across the centre pane: a `line`
  top divider (the same hairline as the other pane dividers) and a `surface` fill, with no
  outer radius, side or bottom border, shadow or gap. Padding is only inside, so the text
  lines up with the rows' 24 px gutters. The thread keeps 24 px of room above the divider.
- Cards opened from the composer (Tamma AI consent, `/usage-limits`) and the `/` menu sit
  above the divider on the rows' 24 px gutters.
- The text area starts at one line and grows with its content up to 240 px, then
  scrolls.
- One control row inside the composer: on the start side a "Commands" button (opens the
  `/` menu) and a chip naming the active provider account (opens Settings → Providers);
  on the end side the send hint and a 32 px round primary send button.
- Focus: the top divider becomes `accent`; no glow.
- The previous paperclip, `@` and `/` glyphs were inert decorations and are removed.
  File attachment is not built yet, so no attach button is shown.

### 5.4 Sub-thread dock — `dock/*.svelte`

T3-style compact strip under the conversation. Hairline top edge, `chrome` header row
with tabs (status dot + name); selected tab has `active` fill. The direct-message field
is a single-line version of the composer, docked the same way: edge to edge under a `line`
top divider on `surface`, no pill border; the divider turns teal on focus. Teal marks direct
steering only.

### 5.5 Settings — `settings/SettingsView.svelte`, `lib/settings/pages.ts`

Pattern C8. **Settings is the single home for every configuration surface.** Nothing
that configures the app lives in the main sidebar or in a standalone view. Quick
controls elsewhere (the Autonomy control and language button in the status bar, the
theme button in the title bar, the first-run steps) read and write the same values and
link back to their page here.

**Layout**

- Settings is a full page. While it is open the sub-agent panel (and its
  direct-message bar) and the collapsed strip are not shown, and the panel toggle in
  the title bar is disabled. The saved panel state is untouched, so "Back to chat"
  brings it back exactly as it was.
- A two-level list on the left (224 px, `chrome`): sections grouped under 12 px labels;
  the open section lists its pages indented beneath it. Selected item uses `active`
  fill. A section with one page is itself the page.
- A search field above the list. Typing replaces the list with matching pages (it
  searches section, page name, summary and keywords); choosing one jumps straight to
  that page and clears the search.
- The page: a breadcrumb (`Section › Page`), the page title (16 px semibold) and one
  sentence, then the content. Panels that already carry their own title row get the
  breadcrumb only.
- **No long scrolls.** Every page is sized to fit a 1440 × 900 window. Big panels are
  split into pages or tabs rather than stacked. Connector accounts are paged four at a
  time; the notification preview table and keyboard shortcuts scroll inside their own
  area.
- One primary button per page.

**The map** (`lib/settings/pages.ts` is the source; the list, the search, the command
palette and the tests all read it)

| Section | Page | What it holds | Came from |
|---------|------|---------------|-----------|
| Providers | Accounts | Provider accounts; each account has **Sign-in** and **Models** tabs | Settings → Providers; the sidebar's "Providers" item (removed) |
| | When one runs out | Switching rules, the saved fallback order and what would be used next | Config Studio "Model switching" + "Fallback order" |
| | Models for each task | Ordered model choices per task | Config Studio "Per-task model priority" |
| | Rules for each role | Allow / deny per role | Config Studio "Role allow / deny" |
| Git & worktrees | Projects | Known repositories | Settings → "Projects & Worktrees" |
| | Worktrees | Working copies and their branches | same panel, second half |
| Connectors | Connectors | GitHub / Linear / Jira accounts (four per page, with sync results), branch stacks, publishing (its own three tabs) | the standalone Connectors view |
| | MCP servers | The MCP servers agents use through Tamma: add, edit, turn on or off, test, remove, browser sign-in, and import of a pasted `mcpServers` JSON; keys are secret references (keychain or 1Password), never shown again | new |
| Agents | Autonomy | The one autonomy control, with its plain-language explanation | the status-bar dial (which stays as a quick control on the same value); the second slider in Config Studio is not shown in Settings |
| | Approvals | What always needs a person; required reviews | Config Studio "General" |
| | Messaging | Whether agents may message other threads | Config Studio (it was embedded there) |
| Mobile devices | Paired devices | Pair a phone, approve requests, remove devices | Settings → Devices |
| | Connection | How phones reach this computer | same panel, "Access & transport" |
| Notifications | — | How much is announced, with a preview | Settings → Notifications |
| Updates | — | Installed version, check / download / restart | top of "General & Appearance" |
| Appearance | Theme & language | Theme and interface language | "General & Appearance" |
| | Window & panels | Keep running on close; open the side panel by itself; re-run setup | "General & Appearance" and Config Studio "Desktop app" |
| Keyboard shortcuts | — | Rebind shortcuts | Settings and the standalone Keybindings view |
| Advanced | Presets | Ready-made configurations and what is waiting to be applied | Config Studio presets + "Unsaved changes" |
| | Configuration file | The same configuration as text | Config Studio "Power TOML" |
| | Layers | Where each value comes from; import an older setup | Config Studio "Layers & provenance" |
| | Ask Tamma | Describe a change in words and review the proposal | Config Studio "Ask Tamma to configure" |
| Tamma AI account | — | The optional cloud planning service and sign-in; server address and device identifiers under "Advanced" | Settings → Tamma AI |
| About | — | Version | Settings → About |

**How panels are split.** The panels keep their logic. The larger ones take an optional
`page` prop and render one part at a time (`ConfigStudio`, `DevicesSettingsPanel`,
`PreferencesView`, `ProjectsSection`); with no prop they render everything, as before.
One `ConfigStudio` instance serves all of its pages and stays mounted for the whole
Settings visit, so an unapplied change and its Apply bar survive a look at another page.

**Entry points.** `ui.openSettings(section, page?)` and `ui.showSettings(section, page?)`
take the ids above. The older ids still resolve (`general` → Appearance, `projects` →
Git & worktrees, `routing` → Advanced → Presets), as do the former views
(`openView("connectors" | "keybindings" | "preferences" | "config")`). The command
palette has one "Settings · Section · Page" entry per page.

### 5.6 Controls

| Control | Height | Shape | Notes |
|---------|--------|-------|-------|
| `.btn` (secondary) | 32 (`.btn-sm` 28) | `rounded-control`, hairline, `surface-2` | Label identifies it; hover `raised` |
| `.btn-primary` | 32 | `accent` fill, `on-accent` text | One per view |
| `.btn-danger` | 32 | `danger` fill | Destructive confirm only |
| `.btn-ghost` | 32 | No fill or edge until hover | Tertiary |
| `.icon-btn` | 28 | `rounded-control` | Needs `aria-label`; pressed = `fg` + filled glyph |
| `.field` | 32 | `rounded-control`, 3:1 `border`, `surface` | Focus: `accent` border + outline |
| Switch | 20 × 36 | pill | Off: `border` ring. On: `accent` |
| `.seg` | 28 | `surface-2` track, selected `surface` + hairline | |
| `.chip` | 22 | pill, hairline | Status chips tint with the status colour |
| `.kbd` | 18 | 4 px radius, hairline | |

### 5.7 Dialogs, popovers, command palette, toasts

- **Dialog:** `pop` surface, `rounded-composer`, `shadow-pop`, 24 px padding, title
  16 px semibold, body 14 px `muted`, buttons end-aligned with the primary last.
- **Popover / menu:** `pop`, `rounded-card`, `shadow-pop`, 4 px inner padding, rows
  `rounded-control`.
- **Command palette:** 560 px, `rounded-card`, 44 px search row with a hairline below,
  group labels 12 px `faint` in sentence case, selected row `active`.
- **Toast:** `pop`, `rounded-card`, `shadow-pop`; errors colour the text, not the box.

### 5.8 Status bar — `status/StatusBar.svelte`

Stays a product invariant (always visible, escalation badge always rendered). Visually
it recedes: 28 px, `chrome`, hairline top, 12 px `muted` text; only non-OK states use
colour.

---

## 6. Title bar

Pattern C1. One 40 px row across the top of the window; there is no second bar under
it. The row is made of the sidebar header (5.1) and the top bar
(`src/lib/components/shell/TitleBar.svelte`), which spans the conversation and the
inspector.

### 6.1 Contents, start to end

1. macOS only, when the sidebar is hidden: 78 px inset for the traffic lights.
2. "Show sidebar" button when the sidebar is hidden.
3. Thread title: project name (13 px semibold) and a quiet branch / pull-request chip.
4. Connection state — shown only when the background service is offline or winding
   down, with a Reconnect button.
5. Flexible drag space.
6. Open in terminal, limits meter, panel toggles (dock, inspector, focus mode), theme.
7. Windows and Linux only: minimize, maximize/restore, close.

### 6.2 Windows and Linux

- `decorations: false` in `src-tauri/tauri.conf.json`; window title "Tamma". The
  window keeps its OS shadow and remains resizable from every edge and corner (Tauri's
  undecorated-resize handling; `resizable: true`).
- The bar and the sidebar header carry `data-tauri-drag-region`. Dragging moves the
  window; double-click maximizes or restores. Interactive children do not carry the
  attribute, so they stay clickable.
- **Controls** (`shell/WindowControls.svelte`): three buttons, each 46 × 40 px, flush
  with the top-right corner, 10 px glyphs drawn as inline SVG strokes in
  `currentColor`.
  - Rest: `muted` glyph, transparent. Hover: `hover` fill, `fg` glyph.
  - Close hover: `close` fill with `on-close` glyph.
  - Maximize shows one square when restored and two offset squares when maximized; the
    state is read from the window and refreshed on every resize.
  - Real `<button>`s in tab order, with `aria-label`s "Minimize", "Maximize" /
    "Restore" and "Close", and the standard focus ring (inset so it is not clipped).
- **Close calls `getCurrentWindow().close()`**, which raises the normal close request
  so the host's quit flow (`QuitDialog`, "agents are still working") runs. The app
  never calls `destroy()` or exits the process from this button.

### 6.3 macOS

- `src-tauri/tauri.macos.conf.json` overrides the window with `decorations: true`,
  `titleBarStyle: "Overlay"` and `hiddenTitle: true`: native traffic lights over the
  app's own surface, no title text.
- The sidebar header reserves 78 px at the start so nothing sits under the traffic
  lights; when the sidebar is hidden the top bar reserves the same inset. In full
  screen the inset is removed.
- The row is a drag region; double-click follows the system setting (zoom/minimize).
- No custom window buttons are drawn.
- In a right-to-left language the sidebar moves to the right but the traffic lights
  stay at the physical top-left, so the inset moves to the end of the top bar.

### 6.4 In a plain browser (development, tests)

No window controls and no insets; the bar is an ordinary header.

### 6.5 Permissions

`src-tauri/capabilities/main-window.json` adds exactly:

| Permission | Why |
|------------|-----|
| `core:window:allow-start-dragging` | `data-tauri-drag-region` |
| `core:window:allow-internal-toggle-maximize` | Double-click on the drag region |
| `core:window:allow-minimize` | Minimize button |
| `core:window:allow-toggle-maximize` | Maximize / restore button |
| `core:window:allow-close` | Close button (close request, not destroy) |
| `core:window:allow-is-maximized` | Correct maximize / restore glyph |
| `core:window:allow-is-fullscreen` | Drop the macOS inset in full screen |

`core:window:default`, `core:default` and every other window permission stay
ungranted; the Rust test in `src-tauri/src/shell.rs` pins this allowlist.

### 6.6 Known limits

- Custom-drawn controls do not get the Windows 11 Snap Layouts flyout on hover over
  maximize. Win+Z, Win+arrows and dragging to screen edges still work.
- None of this can be run on Windows from the development machine; it is verified by
  unit tests, the Windows CI build and a macOS run, and needs a manual check on
  Windows.

---

## 7. Verification

| Gate | Where |
|------|-------|
| Contrast for every pair in section 3 | `apps/desktop/src/lib/themes.test.ts` |
| Explicit light = system light | same |
| Reduced motion | same |
| Title bar behaviour (labels, close calls `close()`, maximize glyph, platform variants) | `src/lib/components/__tests__/TitleBar.test.ts` |
| Window permission allowlist | `src-tauri/src/shell.rs` |
| No fixtures in the product bundle | `src/lib/anti-leak.test.ts` |

Screenshots are in `docs/media/desktop/`, 1440 × 900. They are produced by the
development-only harness at `apps/desktop/src/test/screenshots/index.html`
(`?theme=…&scene=…&chrome=windows|macos`), which mounts the real app on the test
fixtures and is not part of the production build. The window buttons in the "after"
set are the app's own; the browser used for capture has no OS frame, and on macOS the
empty inset at the top-left is where the native traffic lights sit.

| Screen | Before (`main`) | After |
|--------|-----------------|-------|
| Conversation | `before-thread-{dark,light}.png` | `after-thread-{dark,light}-windows.png`, `after-thread-{dark,light}-macos.png`, `after-thread-high-contrast-windows.png` |
| Empty conversation | `before-empty-{dark,light}.png` | `after-empty-{dark,light}-windows.png` |
| Side panel open | `before-right-{dark,light}.png` | `after-right-{dark,light}-windows.png`, `after-right-{dark,light}-macos.png` |
| Settings (before: two of the old sections) | `before-settings-providers-{dark,light}.png`, `before-settings-general-{dark,light}.png` | `after-settings-<section>[-<page>]-{dark,light}-windows.png`, one per page in the map above (23 pages) |
| Usage & Limits | `before-usage-{dark,light}.png` | `after-usage-{dark,light}-windows.png` |
| Command palette | `before-palette-{dark,light}.png` | `after-palette-{dark,light}-windows.png` |
| Quit dialog | `before-stop-{dark,light}.png` (the stop dialog it replaced on `main`) | `after-quit-{dark,light}-windows.png` |
| First-run setup | — | `after-welcome-{dark,light}-windows.png` |
| Arabic (right-to-left) | — | `after-{thread,settings-appearance-theme,welcome}-dark-windows-ar.png`, `after-thread-light-macos-ar.png` |
| Side panel Overview (D15-26) | — | `after-overview-{light,dark}-{wide,narrow}-windows[-ar].png` (Status from the `status-answer` flow, current tasks by person), `…-scrolled.png` (epics and stories tree, task queue) and `…-docs.png` (queue map, spec, design and plan); 1440 × 900 wide, 900 × 900 narrow |
