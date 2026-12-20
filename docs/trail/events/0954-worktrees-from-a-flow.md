---
schema: 1
kind: pr
pr: 954
title: Worktree steps for a shared flow, with their git-safety checks (not used yet)
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Runs and threads each make their own worktree with code that decides which repository, which
base, whether to start from the remote, whether to adopt a checkout left by a crash, and where
the setup command comes from. Those choices are policy, so this PR adds the steps of a worktree
flow (`worktree.status`, `worktree.reuse`, `worktree.create`) and the git-safety checks they
need. Nothing in the app uses them yet: runs and threads keep the checkout code they had. The
flow's definition (`run.worktrees.prepare`) lives in the flows repository, which publishes a
flow only once Desktop's main branch has its steps, so the switch-over is a second PR (#954b).

A host can hand threads a worktree flow; tests hand a made-up one. With one that allows it, a
child thread may work in another repository the project recorded, under that repository's rules
on top of the project's.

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

A path check before Git runs is not enough: the folder can change between the check and the
checkout, and a `.git` file can point anywhere. The floor now sits in `tamma-git` itself: the
identity Git resolved (top folder and Git directory, canonical) must be inside the project
folder, checked before the fetch and again under the repository lock. A fault point between the
flow's check and the checkout (`checkout.after_recheck`, a callback) makes the swap testable.

Moving a child's `repo_path` to the repository it works in looked like "governance from the
target", but runtime and local rules are keyed by the project folder, so it dropped the
project's own rules. The project folder stays authoritative; the target's rules are applied on
top, so a repository inside the project can only tighten them.

Checking a path under the lock is not checking the repository. A `.git` folder can be swapped
for a gitfile, or for a folder whose `commondir` names another repository, and every path
still looks inside. Under the lock the repository is discovered again and must be the same
one; then Git runs pinned (`--git-dir`, `--work-tree`) and the folders' on-disk identity
(dev/inode, no links) is verified just before `git worktree add`. `--git-dir` alone is not a
pin: Git follows a gitfile at that path. A mutation that drops one check can pass when another
check still refuses the same swap; each check needs a case only it catches.

Rules that apply "on top" are a list, not one value: a child of a thread in repository A that
works in B is under the project's, A's and B's rules. Every place that reads the catalog
(admission, governance, panel size, turn budget, resume, role definition) takes the strictest
of all of them. A repository whose own level is outside its own bounds is refused as a whole,
before any of this runs.

The machine-wide messaging switch is laid over every repository's settings, so a repository's
"no" was lost before anyone could read it, and the merged value cannot tell "says no" from
"says nothing". Supervisor ruling: a "no" in any of the project's repositories (the project
folder included) wins over the switch, and what the person set for that one project wins over
both. `messaging_off` reads each repository's own setting and answers with the reason, so a
refusal names the repository. Only what Tamma keeps for the project counts as the person's
choice: `.tamma/local.toml` sits in the repository, where an agent can write it.

The review of ebf1e65a3 found the "no" could still slip through: a `.tamma/local.toml` that is
a link, a folder, inside a `.tamma` that cannot be opened, or that says `agents = false`, was
read as "says nothing", because the settings loader only warns about those or skips them. The
messaging check now reads the file itself and counts anything it cannot read as settings as a
no; only a missing file says nothing. It also reads the files before the transaction and
checks inside it that the repository list and the settings it read are unchanged, refusing the
message if they moved.

A repository a thread works in that was taken off the list, or whose folder went away, made
`begin_attempt` return an error before anything was written, so the thread hung with its
message queued. It now fails the thread with the reason, like a blocked resume.

The re-review widened both. A project folder or project that is gone stops the thread the same
way. An active repository whose folder is gone or is now a link counts as a no (only one taken
off the list has no say). The comparison inside the transaction got one test per input it
covers: a person's setting, the computer's switch, the thread's repositories, the wait path and
the turn's token.

`setup_from: project_folder` silently meant the other repository's folder for a child working
there. Now it refuses such a child, and a flow says `setup_from: repository` for it. The
branch name prefix, generation suffix and folder layout stay in code as safety floors; the
checkout mode moves to the flow in #954b (#995).

On Windows no checkout inside the folder could be made at all. The pinned Git got its
directories as `\\?\C:\...` (what `std::fs::canonicalize` gives), and Git joins names to them with
`/`, which is no separator in such a path, so it could not read `HEAD`. Paths handed to Git are in
their plain form now. The swap tests accepted any refusal of one kind; each names its reason now,
because a Git that reads nothing would otherwise look like a check that works.

## Open
- B2: multi-repo runs under `runs/<workflow>/<name>/`, all-or-none on failure, cleanup.
- #955 (after this PR, before B2): the other places that still make a checkout directly
  (`orc/workdir.rs`, the devruns driver, `workflow_forge.rs`, the `workspace.create` RPC) ask
  the flow too, and a lint fails on any direct call to the worktree-add layer outside the
  primitives.
- #954b: runs and threads use the published flow and the old checkout code goes, with an
  old-versus-new comparison.
- #962 W0 TODO: the run row's integer `definition_version` holds only the flow's major; the
  full `major.minor.patch` lives in the run's input. #962's version store replaces this.
- The worktree flow is versioned like every shared flow; a THREAD.WORKSPACE.READY from a flow
  names it with `flowId` and `flowVersion`. `Loaded::get` refuses a flow when any of its
  versions is broken, the same as the start path.
