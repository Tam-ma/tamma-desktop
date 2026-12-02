# Automation tutorial: UX spec

The design brief for the automation tutorial (action levels v2, §13; owner decision 19). It
follows the same headings as the UX designer stage's spec: tokens, components, layout, copy,
states, accessibility, sizes, and things to avoid.

## What it is

Twelve screens that explain what Tamma does by itself and how the person stays in control.
**Nothing runs by itself until the last screen is confirmed.** The background service enforces
this: until a finished record exists, every decision is made at automation level 0. Tamma can
still be used; it asks before everything.

## Where it lives

- A center view (`ui.view = "tutorial"`), like Welcome. The left nav, right pane and status bar
  stay where they are, so Tamma stays usable while the person reads.
- It opens by itself once per launch when it isn't finished and nothing else is open.
- While automation is off, a banner under the title bar says so, with **Start the tutorial**
  (or **Continue the tutorial**, or **See what changed** for an update).
- The Autonomy popover and Settings → Agents → Autonomy say the same and link to it.
- After it is finished, Settings → Agents → Autonomy and the command palette
  (**Automation tutorial**) open it again, read-only.

Leaving the view is not skipping. Automation stays off, and progress made in this session is
kept until the app closes.

## Layout

One card per screen, `max-w-2xl`, centered, in the view's scroll area.

1. A line "Step N of 12" and a 12-segment progress bar (filled to the current step).
2. The card: the screen's heading (`h2`), its body, and its action.
3. A footer inside the card: **Back** (ghost, from step 2), a hint in muted text saying what
   is still needed, and the primary button (**Continue**, or **Turn on automation** on the
   last screen). The primary button stays disabled until the screen's action is done.

There is no skip button, no "accept all", and no way to jump forward from the progress bar.

## Screens and their actions

| # | Heading | The person must | Built from the matrix |
|---|---|---|---|
| 1 | What Tamma does | Continue | |
| 2 | AI makes mistakes | Tick the statement | |
| 3 | Every action has a level | Continue | The five examples' levels |
| 4 | Your automation level | Move the practice slider | The actions under the slider switch between "Runs by itself" and "Asks you" |
| 5 | What the default, 75, does | Tick the statement | Both lists for the matrix's default level |
| 6 | Some actions always ask | Continue | The always-ask list, the three locked ones first |
| 7 | Needs you | Approve one practice request and decline the other | The practice requests' levels |
| 8 | Changing one action's level | Open the practice warning, then close it | The sample action's level |
| 9 | What Tamma can't see | Continue | |
| 10 | Spending | Continue | |
| 11 | Choose your starting level | Keep the default (preselected) or pick a preset | The presets and what each adds |
| 12 | Turn on automation | Tick, then **Turn on automation** | Both lists for the chosen level |

Which actions are named, and their plain names, live in the app (`tutorial/model.ts`,
`tutorial.action.*`). Their levels, and which side of a level they fall on, always come from
the matrix.

## Components and tokens

Existing pieces only: `card`, `chip`, `eyebrow`, `btn` / `btn-primary` / `btn-ghost` /
`btn-sm`, `field`, `Icon`, the bits-ui `Dialog` (screen 8), a native range input (screen 4),
native checkboxes and radios with `accent-[var(--color-accent)]`. Warnings use the
`border-warn/40 bg-warn/10` treatment the CLI banner uses. "Runs by itself" uses `text-ok` and a
check; "Asks you" uses `text-warn` and the inbox icon; always-ask uses a lock chip.

## States

- **Loading the levels**: screens that need the matrix say "Loading the action levels…" and
  their Continue stays disabled.
- **Levels failed to load**: an inline error with **Try again**.
- **Finishing**: the button reads "Turning on…" and is disabled.
- **Finishing failed**: the error shows in the card; nothing is turned on.
- **Done**: "Automation is on at N", where it was saved, and **Back to chat**.
- **Short update** (a newer version changed a point to confirm): screens 2, 5, 11 and 12
  only, with a note at the top.
- **Review** (finished): every screen, freely navigable; ticks shown ticked and disabled; the
  presets show the current level; no Turn on button.

## Accessibility

- Every control is a native button, checkbox, radio or range input, so it works with the
  keyboard alone.
- On each new screen focus moves to its heading (`tabindex="-1"`), so screen readers start there.
- The hint next to the primary button is `aria-live="polite"` and is linked with
  `aria-describedby` while the button is disabled.
- The progress bar is a labelled list with `aria-current="step"`; each segment has a
  screen-reader label.
- The practice slider has `aria-valuetext`; its list is `aria-live="polite"`.
- The screen-8 dialog traps focus, closes with Esc, and returns focus on close. Every way of
  closing counts as "without saving".
- Always-ask and locked markers have text, not only icons.

## Sizes

The card fills the center zone down to its minimum width. The two lists sit side by side from
the `sm` breakpoint and stack below it.

## Copy rules

Plain English, short sentences, second person. Never: orchestrator, orc, daemon, tammad, Brain.
The matrix's descriptions are shown on screen 6 through `plainAbout()`, which replaces the
internal name the matrix uses. Arabic shows the English text for now; the keys are in both
catalogs.

## Avoid

- A modal that blocks the whole app: Tamma must stay usable while automation is off.
- Lists written into the screens: they must follow the matrix.
- Any shortcut past a screen: no skip, no "accept all", no clickable steps ahead.
- Practice controls that change anything real: the slider, the practice requests and the
  warning's Save are all inert.
