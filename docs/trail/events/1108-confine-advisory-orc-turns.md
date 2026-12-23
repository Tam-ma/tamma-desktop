---
schema: 1
kind: pr
pr: 1108
title: Confine the Orchestrator's advisory turns (no folder) to the write roots
date: 2026-12-23
session: 9566f74e-a0a9-41cb-9c59-1b1a52afc1ac
agent: claude-code
---

## What happened

In a benchmark run with TAMMA_SANDBOX_WRITE_ROOTS set, seven Orchestrator turns failed as
`unsupported` on Claude Code: five approval-judge turns (each ask then ended as a deny, one of
them a plain `git ls-files`) and the visual check's two flow-planner turns (the page flow was
never tested). These turns send `cwd: None` and a default approval policy. The hub prepares a
sandbox only for a turn with both a folder and a scratch folder, so it prepared none, and the
Claude driver correctly refused a turn with write roots and no launcher. The hub now gives a
turn that names no folder, on every driver, an empty private folder of its own for the attempt, under
the sandbox's state root (`turn-scratch/`), as both folder and scratch, and removes it after. A
failed judge turn's record now carries the cause. At startup, under the single-instance lock and
before the hub opens, `tammad` clears the `turn-<uuid7>` entries a daemon that stopped mid-turn
left behind, and records the sweep as one `ACT.STATE.REMOVED` with its counts. Folders are
removed without following links, and links are unlinked with their targets left alone. Review follow-ups: the judge's failure cause goes through the history sanitizer
(accounts, paths, emails) on one line; a folderless turn never resumes a native session, keeps no
transcript (`--no-session-persistence`) and is no project for pre-approved reads; a turn naming
only a temp folder (the Orchestrator chat outside Git) runs there; a folder that cannot be made
refuses the turn; Windows and hosts without a sandbox still get the private folder, never the
profile folder; advisory turns get no local servers. A second review widened the folder from
drivers that wrap their commands (Claude Code's stream-json) to every driver: Codex, ACP, the
Agent SDK transport and the HTTP harness had all fallen back to the profile folder. Each of them
takes a folder, so none has to refuse the turn; only the drivers that wrap commands are confined.

## What we learned

The fail-closed check was right; the gap was upstream. "No folder" meant "no sandbox", so these
turns ran unconfined in normal runs too, and the write-roots refusal only made that visible. A
per-caller fix would have meant five callers, each of which could forget, so the fix lives in the
hub. `allowed_tools: Some([])` is not free: drivers that can't enforce a tool list (Codex, ACP)
drop out of routing, and an advisory check then reports "not done" more often. The flow planner
and fix sizing keep `None`, and the sandbox is what keeps them safe. The judge's deny reason used
to drop the turn's error, so an unattended deny gave no cause. Only macOS's Seatbelt backend can hold
write roots (#895). Linux's backends refuse such a policy (`PolicyNotExpressible`), so on Linux
with write roots set no Claude turn is confined and every one is refused, with or without a
folder. The first version of this test expected macOS behaviour everywhere and failed in the
Linux escape-test job. Its second failure was also Linux-only. bwrap keeps a run folder's `.git` read-only, and
where there is none it mounts an empty read-only one. That leaves an empty `.git` folder in the
real folder as the mount point, so after the turn's sandbox check a "new, empty" folder holds
exactly that one entry.

A new folder per attempt has costs beyond the sandbox. Claude Code keys sessions by folder, so
a reused route key (`{wf}:fix-size`, `{wf}:settle`) would `--resume` a session from another
folder. `ctx.cwd.is_some()` was standing in for "has a project folder" in pre-approval and
setting-source choices, so one flag (`DriverContext::own_folder`) now carries that meaning.
"Names no folder" is not the same as "advisory": a delegated thread in `scratch` mode
(`tamma-threads`, `tree.rs`) also sends `cwd: None`, and it is a conversation that resumes. Many
hub tests also left `cwd` out of work turns that resume; those now name a folder.

## Keep doing

Look for the place that decides confinement before patching each caller. Replay the exact
recorded request (key shape, `cwd`, policy, tools) in a hub test with a driver that records what
it was handed.

## Open

Write roots on Linux (bwrap / Landlock) are not implemented; until they are, a Linux run with
TAMMA_SANDBOX_WRITE_ROOTS set refuses every Claude Code turn (TAM-144).

A `scratch` delegated thread now runs each turn in a new folder and no longer resumes its
session; the proposed fix is a stable per-thread folder (`<threads root>/scratch/<thread>`, which
the thread's teardown already removes), passed as its `cwd`. Whether Claude Code's `~/.claude.json`
gains a `projects` entry per turn folder is to be counted on a live run with a throwaway
`CLAUDE_CONFIG_DIR`. The Agent SDK transport keeps its transcript (its bridge rejects unknown start
fields, so it is not sent the no-persistence flag).
