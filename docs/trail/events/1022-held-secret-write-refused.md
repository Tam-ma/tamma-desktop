---
schema: 1
kind: pr
pr: 1022
title: A held write to a secret file is refused, with or without a managed worktree
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
A step's call outside its allowed tools that wrote a secret file (`Write` or `Edit` of `.env`)
on a writing step with no managed worktree was put to a person as "Edit a file outside a
managed worktree?" instead of being refused (#1021). The branch meant to skip secrets compared
the action to `fs.write.secrets`, which the catalog doesn't have: a write to `.env` is
`fs.read.secrets`. Its other guard looked only at the call's additional entries, and the secret
was the primary one. The held path now checks every entry for a secret file, the same test its
refusal message uses. Introduced with #860.

The security review found a wider route. A patch (Codex's `apply_patch`, and the multi-file
edits of other harnesses rewritten to it) names its files in `changes`, and the secret-file
check read only top-level paths. So a patch adding `.env` was an ordinary `fs.write.env` (85),
asked for or allowed as a worktree edit. The check now reads every change's path and move
target.

A second review found the classification route itself can't carry the secret. The override
that lifts a call to `fs.read.secrets` skips one the rules already class at 101: a write outside
the project, a patch whose other file is such a write (it depends on the order), or one under
`.claude/`. The held path now refuses any call the secret check knows before anything else is
weighed, whatever the classification says. The check reads a multi-edit's own paths.

A third review found the check's view narrower than the matrix's. Its secret folders now come
from the matrix's own lists (`tamma-sensitive-paths`: `~/.ssh/authorized_keys`, `.kube/config`
and the rest), not a copy. It also judges each path where it lands
(`reads_secret_file_in`). A relative path is joined onto the step's root and the call's `cwd`.
The whole path is resolved, so a link to the secret file and a linked folder on the way to a
secret folder both count. A link that points at nothing yet is followed to where a write
through it would go. A step's own call is refused by the same check before the rules weigh it.

## What we learned
- Match an action id only against the catalog. A comparison to an id that doesn't exist reads
  like a guard and protects nothing.
- A guard that checks only `additional` entries misses a primary entry. Check all entries.
- A path check must read every place a tool's input names a path. A shape that lists its files
  (`changes[].path`, `move_path`) slips past a check written for one `file_path`.
- A floor must see what the rules see. Take its lists from the same place, and judge the
  path where it lands, not as it is written.
- A safety floor belongs beside the classification, not inside it. A rule that only relabels
  the winning entry loses to any other entry that already wins.

## Keep doing
Cover each branch of a held-call decision (with and without a worktree, each write tool and the
shell) with the same assertion, so a branch that skips a floor shows up as one failing case.
