---
schema: 1
kind: pr
pr: 926
title: The remote URL and hook checks follow git config includes instead of failing closed on them
date: 2026-12-20
session: 4349cc90-abe9-410f-9013-d4ea8a4e1659
agent: claude-code
---

## What happened
The product rule is that a known action under the dial never asks, and the scorer fails closed
only when it really can't tell. Any `[include]`/`[includeIf]` broke that, even a missing include
in `~/.gitconfig`, in two independent places:
- The remote URL parser failed closed, so `git fetch`/`pull`/`ls-remote` scored 85.
- `git_hooks_present` treated any config text containing "include" as a possible
  `core.hooksPath` and raised every git form that may run a hook.

Both now follow includes as git does. That covers `include.path`, `includeIf` with `gitdir:`,
`gitdir/i:` and `onbranch:` (which applies whatever the branch), relative and `~/` paths,
depth 10, and a missing include skipped.
Includes share the deadline, the size cap and the entry cap. A config Tamma cannot follow
still fails closed, and the hook check then keeps its old text test.

## What we learned
- The first version fixed only the remote check, and the "plain include stays at 3" tests still
  got `git.fetch (85)`. That level came from the hook check, not the remote check: the two read
  the same config files separately. When a score is wrong, find which check raised it before
  changing the one you expected.
- Cycle detection does not change the result, because git's own depth limit also stops a cycle.
  It changes the work done (each file read once instead of once per level), so it is tested by
  counting reads with `measure_reads`, not by the level.
- A shell commit is always 101, so it cannot show a hook raise. `git checkout -b` (20 when the
  include is followed, 85 when it cannot be) does.
- `gitdir:` uses git's wildmatch with `WM_PATHNAME`, where `*` stops at `/`. The existing
  `glob_match` lets `*` cross `/`, so a new matcher was needed. It refuses `[:class:]` rather
  than guess.

- A security review found that following includes trusted files the agent can write in the
  same command (`echo … > shared.gitconfig && git fetch`), and branch state the command can
  change (`git checkout -b x && …` before an `onbranch:` include). Following a config is only
  as safe as the files it names are fixed for that command. An include inside the run or
  project now fails closed, and `onbranch:` applies whatever the branch.
- Where a path resolves is not where it can be changed from. A path through a link in the run
  resolves outside, yet the link is in the run and the command can replace it. The writable
  check judges the path as written too, not only `infer_path_scope`'s resolved answer.
- `canonicalize` is not git's realpath. On a case-insensitive disk it also takes each name's
  case from the disk, which made a case-sensitive `gitdir:` pattern match the wrong case.
  Resolving links only, keeping names as written, matches git.

## Open
- Includes set through `GIT_CONFIG_COUNT`/`GIT_CONFIG_PARAMETERS` still fail closed.
- `hasconfig:remote.*.url:` fails closed; following it needs every config's remotes first.
- #923 merges this in and raises the fail-closed score to 101.
