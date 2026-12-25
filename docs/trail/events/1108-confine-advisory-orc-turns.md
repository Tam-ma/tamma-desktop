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

With TAMMA_SANDBOX_WRITE_ROOTS set, the Orchestrator's judge and the visual check's planner never
started: they name no folder, and the hub prepares a sandbox only for a turn that has one. The hub
now gives such a turn a private, empty folder for the attempt, on every driver, and removes it
after; startup clears what a stopped daemon left. `scratch` threads and the Orchestrator chat of a
project outside Git are conversations, so each keeps a folder of its own across turns. The approval
rules treat those as run folders, and git commands ask unless the run's folder is the top of its
own repository. A failed judge turn records its cause, with personal details and paths removed.

PR #1241 shipped the folder first for the planner and fix sizing. Here it covers every turn without
a folder, with one place in the hub that makes it and a temp folder inside it.

## What we learned

- The refusal was right and the gap was upstream. One fix in the hub covers every caller.
- "Names no folder" is not "advisory": a `scratch` thread also sent none, and it resumes.
- Dropping a resume means the handoff must be planned without one too, or the turn gets too little.
- Only macOS can hold write roots today, so tests of them must ask the backend what it supports.
- An approval starts no process, so the git check reads folders instead of running git.
- On Windows a shell line needs `/` in paths, and `PathBuf::join("..")` on a `\\?\` path drops a
  folder instead of keeping the `..`: write the `..` out in a test.
- A test that fails on one system may show a fault every system has. Find out why the others pass
  before calling it a platform quirk.
- A folder per attempt also ends the reuse of agent processes, which are kept by start folder. Such
  an agent now ends with its turn, so a judge turn on Codex or an ACP agent starts a new process.
- When a test and a rule disagree about why a call asks, find which answer is stricter and why
  before changing either.

## Keep doing

Look for the place that decides before patching each caller. Replay the recorded request in a hub
test with a driver that records what it was handed. Read the reason code a failing test prints.

## Open

- Write roots on Linux (TAM-144) and the Agent SDK transport (TAM-150).
- Whether Claude Code adds a config entry per turn folder: count on a live run with a throwaway
  `CLAUDE_CONFIG_DIR`.
