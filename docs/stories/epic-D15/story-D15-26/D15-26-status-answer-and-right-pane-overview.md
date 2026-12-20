# Story D15-26: Live `status-answer` Flow & Right-Pane Overview

**Wave:** 0 / 1 (built alongside D15-1 & D15-2; right-pane UI in its own PR) · **Priority:** P0 · **Repos:** `tamma-desktop`, `tamma`, `tamma-brain`

## Motivation

An orchestrator previously answered *"the plans are waiting on your answers"* from stale PR bodies when the Lawh decision board already showed them decided. Status answers must come from live sources read in the current turn—never from stale docs, PR descriptions, or memory—and the right pane should surface that live truth by default.

## Part A — `status-answer` Job (Local · Lite · Full + SaaS WebSocket Chat)

1. **When:** A person asks any status-shaped question about the state of work (e.g., *"is X done?"*, *"what's waiting on me?"*, *"did we decide Y?"*, *"why did the run stop?"*).
2. **Orchestrator flow-selection rule:** Any status-shaped question **must** route to `status-answer`, never a direct orchestrator answer.
3. **Steps:**
   1. **`classify`** (`orchestrator`): determine what the question is about and which live sources bear on it.
   2. **`gather`** (`researcher`, read-only, level 0): read each relevant live source in this turn:
      - Event store (DCB events for the run, issue, or project)
      - Decision board (Lawh / Tamma decisions, answered decisions, and comments from the decider)
      - Workflow and run status (Brain cell instances, bookmarks, waits, local runs)
      - Thread and sub-thread history, including messages sent between threads
      - PRs, reviews, and CI checks
      - Tracker issues
      - Approvals and their history
   3. **`reconcile`** (`researcher`):
      - When sources disagree, the **live source wins** over docs and PR bodies; the **newest event wins** over older ones.
      - List every stale doc, PR body, or label found.
   4. **`answer`** (`orchestrator`): reply in the main chat with what is **done**, what is **waiting and on whom**, and what **comes next**. Every claim names its source with a full link. Unknown means *"not found in X, Y"*—never a guess.
   5. **`fix-stale`** (`orchestrator` bookkeeping): update or flag each stale PR body or doc label, or open a follow-up for it. A line of the description of a PR Tamma opened is updated as `forge.pr.edit` (the matrix's `pr.author` fact, read from the forge connector's own record of the PRs it opened, and checked again at the write), a PR label (when the live label is known and the repository has it) as `forge.pr.label`, each through the normal action gate: under the dial it runs at once, above it the person is asked by the gate's inbox card, and a denied or declined edit is flagged. Docs in the repository, other authors' PR descriptions, and items with no safe edit are flagged only. An edit with an unknown outcome is checked again on the next pass. Each edit records `STATUS.STALE.UPDATED` and each flag `STATUS.STALE.FLAGGED` (with a closed `reason`). **Not fed yet:** `gather` reads PRs from this computer's linked records only and sets no edit target, so until a live PR-description and label reader exists every stale item is flagged; the edit path is ready for that reader.
4. **Computed Done Check (not model-judged):**
   - Every state claim in the answer is backed by a source actually read in this run.
   - Any claim without a read-in-this-run source fails the computed check and loops back to `gather`.
5. **Actions:** Read-only tools for `gather`/`reconcile` (`fs.read`, `git.read`, `forge.read`, `tracker.read`), the orchestrator's main-chat reply (not a remote `message.send.*` matrix action), and `fix-stale` edits at their normal matrix levels. **Never ask the person** (`agent.ask.person` forbidden); this flow answers them.
6. **SaaS Parity:** Port `status-answer` to SaaS (`Tam-ma/tamma`) so the exact same job runs over the SaaS WebSocket chat.

## Part B — Right-Pane Overview (`apps/desktop/src/lib/components/right/RightPane.svelte`, own PR)

1. **Diff / PR tab hidden by default:**
   - Add a Settings toggle (**"Show Diff / PR tab"**), **off by default**.
   - When turned on, the Diff / PR tab works identically to today (turn diff, checkpoints, PR/CI).
2. **New default tab: `"Overview"`** (the right pane's main view):
   - **Status:** Live `status-answer` output—what is done, what is waiting and on whom, and what comes next. Each line links to its source (decision, event, run, thread, PR). Stale docs/PR bodies are flagged visibly.
   - **Current tasks by user:** Who is doing what right now, grouped by the person and each active agent/role.
   - **Epics and stories (live status tree):**
     - `Project → epics → stories → tasks` rendered as expandable/collapsible branches and leaves.
     - Colour every branch and leaf by status: `planned`, `in progress`, `in review`, `done`, `blocked`, `waiting on a person`.
     - A branch's colour/progress indicator rolls up its children (e.g., a done/in-progress mix reflects progress).
     - Active path is highlighted; clicking a node opens its spec, plan, or run.
     - Updates live from DCB events (never polling).
     - Uses accessible theme tokens in light and dark passing contrast checks, and pairs colour with an icon or text label per status for colour-blind users and screen readers.
   - **Current tasks, task queue and what's next (subway line map):**
     - Original subway-line-map visualization (not a copy of any transit brand) showing stations = tasks in order.
     - Done stations behind the current task are filled; a **"you are here"** marker sits on the running task; upcoming stations are labelled as planned.
     - Parallel work (sub-threads and fan-out children) branches off as separate coloured lines and rejoins at the fan-in station.
     - Blocked or waiting stations display a distinct mark with the reason shown on hover or keyboard focus.
     - Auto-scrolls to keep **"you are here"** in view, and flows right-to-left in Arabic (`dir="rtl"`).
   - **Spec, design and plan:** The active work's spec, design, and plan documents with their accepted state; each opens directly in the pane.
3. **Rules:**
   - **Decisions** stays as its own tab; pending decision cards still auto-open the right pane.
   - **Works offline / without a Tamma account:** Reads local events, runs, threads, and tracker. Hosted Lawh data appears only when signed in.
   - **Non-blank empty states:** Every empty state explains what is missing and why—never a blank pane.
   - **Whole-window UI verification:** Capture and review full-window screenshots across **light & dark themes**, **Arabic RTL**, and **narrow & wide pane widths**, reviewing the entire app layout (not just the pane).

## Evidence & Contract Tests

| Deliverable | Measurable result | Failure case |
|---|---|---|
| `status-answer` flow-selection rule | Any status-shaped question routes to `status-answer` across Local, Lite, Full, and SaaS WebSocket chat | Orchestrator answers status directly from memory or stale PR body |
| Computed claim-source check | Every state claim in `answer` matches a source read in `gather`; unsourced claim triggers retry loop to `gather` | Claim without a read source passes or guesses instead of saying "not found in X, Y" |
| Reconcile precedence | Live decision board (`decided`) beats stale PR body (`awaiting approval`) and flags PR body for `fix-stale` | Stale PR body or older event overrides newer live source |
| `fix-stale` edits | A stale PR description line or label is edited at its own level: at once under the dial, through the inbox above it, flagged when denied or declined; a second run changes nothing | An edit that skips the action gate, asks the person directly, is made twice, or rewrites a doc or another author's PR |
| Right-pane Overview & Diff/PR toggle | Overview is default tab; Diff/PR hidden until Settings toggle enabled; Decisions tab auto-opens on pending cards; live tree + subway map update from events without polling; works without Tamma account | Blank pane on empty state, polling timer, colour-only status indicators, broken RTL/narrow layout, or Diff/PR shown by default |
| Whole-window visual review | Full-window screenshots verified in light, dark, Arabic RTL, narrow, and wide layouts | Clipped tree/subway map, low contrast, or missing RTL directionality |

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md) · [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md) · [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md)
