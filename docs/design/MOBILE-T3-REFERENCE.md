# Mobile companion: lessons from T3 Code Mobile

What we take from T3 Code's App Store screenshots (iOS 2.4, Nov 2026) and its source (`/Users/mahmouddarwish/Code/t3code/apps/mobile`, `docs/internals/mobile-layout.md`). Inspiration only: do not copy their name, logo, copy text or icons. Local copies of the screenshots for reference (not committed, they are T3's property): `/private/tmp/claude-501/-Users-mahmouddarwish-Code-TammaDesktop/72218b9a-b3c0-41d4-8048-6637e599caac/scratchpad/t3shots/` (`01-sessions.jpg` … `06-live-activity.jpg`, iPad: `review.jpg`, `thread.jpg`, `threads.jpg`, `environments.jpg`, `terminal.jpg`).

## What their screens look like

| Screen | What it shows | Take for Tamma |
|---|---|---|
| Inbox (home) | One list of every thread from every machine. Row: project icon + project name, status at the right (`9m`, blue `Working`, orange `Approval`), bold title, then `branch · machine` in small grey mono, provider icon at the far right. Sections below: **Unsent** ("Sends on reconnect"), collapsed **Snoozed (2)** and **Settled (3)**. Only a `•••` button in the header, no clutter. | Make Inbox the home and the most polished screen. Decisions needing the user float to the top with a coloured status word. Show the offline queue as an "Unsent — sends on reconnect" section, not a hidden badge. Collapse finished work. |
| Machines | A sheet listing machines: green dot, name, address, "Connected", an on/off switch, chevron. A separate relay section ("Available · Relay online"). | Settings & Pairing: list paired desktops with a live dot, route (LAN / relay), and a switch. Pairing is a `+` in the sheet header. |
| Thread | Back button, title with `project · machine` subtitle, a small glass capsule of actions at top right. User message is a grey bubble on the right; agent reply is plain text, no bubble, with a collapsible "Worked for 2m ›" above it. Floating rounded composer: `+`, placeholder, mic, round send button. | `orc` thread: same shape. No terminal action (Tamma rule: zero PTY); the capsule holds Diff and Workflow instead. |
| Diff | Header "Dirty worktree +15 −2". Each file is a collapsible card: path, `−2 +5`, a "viewed" checkbox. Syntax-highlighted lines, red/green backgrounds, line numbers. A floating bottom card: "Ready to merge · 2 files +15 −2 · 612 tests passed" with **Request changes** / **Approve & merge**. | Workflows & diff: per-file collapsible cards with viewed checkboxes; one sticky decision card at the bottom carrying the summary and the two actions. The decision maps to `task.respond`. |
| Lock Screen | Live Activity: "3 active agents · 2 need attention", one line per thread with a coloured status (Approval, Input, Working, Done). | Our D7-5 Live Activity / Android Live Update should use this exact summary line + per-thread status list. |
| iPad | Three columns: sidebar (search + inbox list, selected row highlighted), content (diff), inspector ("Changed files"). Dark theme. | Matches our adaptive layout: Book/expanded posture = list + detail + inspector. Selection, not navigation pushes, on wide screens. |

## Visual language

- Very light grey page (`~#F2F2F5`), white grouped cards with large radii; dark mode near-black with the same structure.
- Colour only means status: blue = working, orange = needs approval, purple = needs input, green = done, grey = time / idle. Everything else is neutral.
- Bold sans for titles, small grey monospace for branch and machine.
- Few controls on screen: one header action, one floating composer, one sticky decision card.
- Their layout rule (from `mobile-layout.md`): screens place content by role (list, content, inspector) and never check platform or width; the shell decides columns vs. sheets. Our `AdaptiveLayoutState` / foldable postures already work this way — keep it.

## Must still meet Tamma rules

WCAG AA contrast (text 4.5:1, UI 3:1) in light and dark, EN + AR (RTL), no terminal surface, no demo data (empty states must be honest), Inbox decisions are live-only.
