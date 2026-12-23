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
hub tests also left `cwd` out of work turns that resume; those now name a folder. A `scratch`
thread now works in a folder of its own, `<threads root>/scratch/<thread>` (`0700`), the same one
every turn: its folder and its scratch folder, so the hub confines it and it resumes there. Its
teardown already removed that path. A folder that cannot be made fails the thread
(`THREAD.WORKSPACE_UNAVAILABLE`). An `orch` thread with no worktree path never runs a turn
(`tree.rs` waits for its worktree), so it needs no folder. Thread turns in other modes still name
no scratch folder, so the hub doesn't confine them; that predates this change. This is a visible change: before, every tool call in a scratch thread asked the person
(`NoCheckout`); now reads and other in-scope actions run at the thread's dial, confined to its
folder. The Desktop host test that waited for such an ask (an `echo`) now asks for a change of
user, which always reaches the person. The PR body has the line for the 0.1.71 release notes.

Dropping the resume was not enough on its own. The hub still planned the handoff as if the
session would be resumed, and then dropped that session: a turn's second step got strategy
`none` and nothing of step 1, and after a switch back it got only the runs the session had
missed. CI caught it in the daemon's failover test (`tammad/tests/providers.rs`), where every
`provider.turn.run` names no folder. The plan now treats a folderless turn as having no session
to resume, so it is handed every earlier run (`full`). Its session is not kept in the lineage
either, so a later turn that has a folder never resumes a session whose folder is gone. The
resume and delta handoff after a switch back are now checked in `quota_fallback` with a folder.
The switch-back in that test needs a verified recovery: a usage read newer than the stop, a
probe and a try-again. Moving the clock past the reset is not enough for an account whose
usage can be read. The handoff preview (`provider.handoff.plan`, `HandoffStep.folderless`)
follows the same resume rule, and a folderless turn's result names no session.

The Orchestrator chat for a project outside Git sent no folder, so it became folderless too:
every turn started a new session and a long chat kept only a capped digest of its early turns.
It now runs in a folder of its own, `<workflows>/orc-chat/<project>-<hash8>` (`0700`, kept
across turns), and resumes as it did before. Any turn sent with no folder (the shape of an advisory turn) is
also planned as one that resumes nothing, which is how this showed up.

A folder of its own only works if the rules treat it as one. Under Tamma's state folder, the
state floor asked for every read in it, so in the real layout `cat notes.md` in the chat's
folder asked. `workflows/orc-chat/<project>-<hash8>` and `threads/scratch/<thread>` are now
managed run roots (real folders only, no `..` or link spelling, never a neighbour's folder); the chat's
`workflows/runs/<id>/tmp` scratch already was one. A test in its own binary pins the state root
to that layout. A folder that is not in Git can still sit under one that is, and git climbs:
`git log -p` there would read the parent repository. Every git part now asks (`GitOutsideRun`)
unless its run root is a repository's own top, `-C <read root>` included: a read root beside
such a run root is in the same repository above. The floor reads the folders, never starting
git, because an approval starts no process (the first version ran `git rev-parse` per ask and
broke `approval_latency_tests`). It errs toward asking: it climbs past ceilings and filesystem
edges; it asks in a bare repository, inside a `.git`, for a `.git` that is a link, shares or
borrows another repository's history, and for a `.git` file that names no linked worktree that
names it back (a stray one, a submodule's). A `.git` planted since the last ask is seen at the
next. A real `git worktree add` worktree is a top, so no special case for Tamma's own checkouts
is needed. git spelled `Git`, `GIT`, `git.exe` or by a path is git to the floor, and a
`GIT_DIR`-like variable set before it, through `env`, or by an earlier `export` asks too. The
chat folder's name carries a short hash of the project id, so `a/b` and `a_b` never share one.

A write from the chat outside the project never reaches the person: the owner's own-project
rule (`own_scope`) refuses it outright at every dial, before any routing, records the refusal
and tells the driver why. The first end-to-end test expected a card for an outside write, and
so did its second try with a home-folder path (CI showed `outside_project`, no route). The test
now checks that refusal; a card is checked with `sudo true`. Read the reason code a failing
end-to-end test prints before deciding the design is wrong.

On Windows a test's shell line with `C:\...` paths reached the access floor, not the floor
under test: in a POSIX shell the backslashes are escapes. Shell lines in tests spell paths
with `/`.

## Keep doing

Look for the place that decides confinement before patching each caller. Replay the exact
recorded request (key shape, `cwd`, policy, tools) in a hub test with a driver that records what
it was handed.

## Open

Write roots on Linux (bwrap / Landlock) are not implemented; until they are, a Linux run with
TAMMA_SANDBOX_WRITE_ROOTS set refuses every Claude Code turn (TAM-144).

Whether Claude Code's `~/.claude.json` gains a `projects` entry per turn folder is to be counted
on a live run with a throwaway `CLAUDE_CONFIG_DIR`.

The Agent SDK transport still keeps a transcript for folderless turns: its bridge rejects unknown
start fields, so it isn't sent the no-persistence flag (TAM-150).
