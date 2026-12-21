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

A third review found the check's view narrower than the matrix's, and a fourth found where
it was wider. The floor (`reads_secret_file_in`) now:
- reads every field a harness names a file in (`tool_actions::paths`, so `locations[].path`,
  `filePath` and `paths` count, but not `patterns`, which may be search text), a command in
  `cmd` as well as `command`, and every folder spelling a harness uses (`CWD_KEYS`). The
  rootless `reads_secret_file` reads the same fields, which widens its four policy callers;
- judges each path three ways: as written with `..` resolved by name, where the system lands it
  (links followed through the whole path, a linked folder on the way included), and where it
  lands once its `..` are resolved by name. A `..` the system can't follow is judged by name,
  never as clean;
- judges each place with the matrix's own predicate (`is_sensitive_path_below` in
  `tamma-decide`), from the step's root down. That gives the secret folders and their files, a
  public key inside a secret folder, and Windows' spellings (`.env `, `.env::$DATA`, `.ssh.`).
  A checkout kept under a folder named `.aws` is not all secret; a path outside the root is
  judged whole;
- leaves a general glob (`src/*`, `./*`, `cfg/*.json`) to the matrix: only a glob aimed at
  secret material counts.

A step's own call is refused by the same check before the rules weigh it: on main, a step's
own patch adding `.env` in a worktree was allowed.

A shell word is judged as a path when it has a separator, so a secret folder's path in prose
(`git commit -m "fix ~/.ssh/config"`) is refused, the safe side. What a check made before the
call runs can't see is #1031.

## What we learned
- Match an action id only against the catalog. A comparison to an id that doesn't exist reads
  like a guard and protects nothing.
- A guard that checks only `additional` entries misses a primary entry. Check all entries.
- A path check must read every place a tool's input names a path. A shape that lists its files
  (`changes[].path`, `move_path`) slips past a check written for one `file_path`.
- A floor must see at least what the rules see. Call the rules' own predicate rather than a
  neighbour with the same lists, and judge the path where it lands and as it is written.
- A glob is a pattern, not a name: a name check that treats `*` as "could be `.env`" refuses
  every `ls src/*`.
- A safety floor belongs beside the classification, not inside it. A rule that only relabels
  the winning entry loses to any other entry that already wins.
- On Windows, `WinPath::parse` leaves non-final segments ending in `.` (like `.ssh.`) raw, so
  `is_sensitive_file_path` must strip trailing dots, spaces, and alternate data streams from
  every path component before checking secret folders, not only the final file name.

## Keep doing
Cover each branch of a held-call decision (with and without a worktree, each write tool and the
shell) with the same assertion, so a branch that skips a floor shows up as one failing case.
