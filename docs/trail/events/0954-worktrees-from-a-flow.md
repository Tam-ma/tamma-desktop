---
schema: 1
kind: pr
pr: 954
title: Checkouts come from the shared flow run.worktrees.prepare
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Runs and threads each made their own worktree with code that decided which repository, which
base, whether to start from the remote, whether to adopt a checkout left by a crash, and where
the setup command came from. Those choices are policy, so they moved into a shared local flow,
`run.worktrees.prepare`, whose shipped defaults are what the code did before. A child thread may
now work in another repository the project recorded (the flow's `child_repos: project`); before,
it could only work in its parent's.

## What we learned
A shared flow does not have to be a run. The worktree flow runs inside the checkout step that
needs it (`"runs": "inline"`): it has triggers and versioned steps like any shared flow, but its
steps' gates are the caller's, and it never appears in the catalog.

A folder read from a stored list is a claim, not a fact. The repository list stores canonical
paths, but a folder can be swapped for a link after it was recorded, so the checkout
canonicalizes it again and checks it is still inside the project folder at use. A test swaps the
folder for a link between admission and checkout, through a fault point that holds the checkout
back until the restart's reconcile.

Moving a lazy setting into a struct field can change when it is read. The run's start-from-origin
setting asks the forge; it is asked only when a checkout is really made, as before.

## Open
- B2: multi-repo runs under `runs/<workflow>/<name>/`, all-or-none on failure, cleanup.
- #955 (after this PR, before B2): the other places that still make a checkout directly
  (`orc/workdir.rs`, the devruns driver, `workflow_forge.rs`, the `workspace.create` RPC) ask
  the flow too, and a lint fails on any direct call to the worktree-add layer outside the
  primitives.
- The tutorial-levels fixture needs regenerating for `worktree.status`.
