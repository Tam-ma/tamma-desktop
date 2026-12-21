---
schema: 1
kind: pr
pr: 978
title: Check flow definitions from the command line with the app's own rules
date: 2026-12-20
session: 461fc2d9-f28c-425e-b7b9-f47ac655f47e
agent: claude-code
---

## What happened
Flow definitions move to Tam-ma/flows, whose CI must refuse what the app would refuse. `tamma flow
check` runs the format schema, the action catalog, code floors, outcome sets, the engine
requirement, required flows and the version rules on folders of definitions. `tamma flow engine`
prints the engine version, the schema and the catalog, which is generated from code and checked
in. The loader now refuses a parameter above its floor; before, the primitive lowered it when it
ran.

The review found that the loader and the check disagreed: the loader took an empty title or a
misspelled step key that the schema refuses, and the check took a start folder outside the project
that every search refuses. Both now read a definition with one function, and the search and its
inputs schema share one pattern.

Triggers became a closed list. A published version with a misspelled trigger would never start and
could not be corrected, because versions are never changed. The loader, the check and
`workflow.shared.run` now take only the names some call site fires, and each name is one constant
that the call site uses too.

Merging main after #954 (worktree steps for a shared flow) was not textual: #954 extended the
old loader, which this PR had replaced with the shared check. The merge absorbs #954's list
entries: the worktree actions' inputs schemas and engine features, and the trigger names
`workflow-checkout` and `thread-checkout`. #954's step rules (each step's action fits how the flow
runs, its matrix level, no action twice, steps in order, an inline flow names every worktree step)
run in the loader after the shared check, with #954's messages.

## What we learned
A JSON Schema validator's message quotes the value that failed, and its instance path holds the
author's own keys. Both can carry a secret into a public CI log, so a finding is a code and a
pointer that stops before any key the schema does not declare.

A comparison that skips what it does not recognise passes when it is pointed at the wrong folder:
`--against` one level too high read as nothing published and exited 0. Anything unexpected on the
published side is now an error.

A mutation run does not need a build per mutation. Every mutation went behind one environment
variable, so one build and four parallel runs covered 78 of them in about a minute. Two survived
and showed missing tests. A test that puts several faults in one definition stops at the first
check, so each refusal needs its own definition.

`tempfile::tempdir()` makes a folder named `.tmp…`. Adding a project refuses a hidden folder, so a
test that adds one needs a named prefix.

`apps/desktop/src-tauri` has its own `Cargo.lock`. Moving a test dependency of a workspace crate to
a normal one changes that file too, and only a `--locked` command there shows it.

CI starts by itself only for pull requests into `main`. A stacked one needs
`gh workflow run ci-and-security.yml --ref <branch>`.

A cross-model review caught two read-safety gaps in `flow_tooling.rs`: `walk()` used
`Path::is_file()` on `<id>/<version>.json` (following symlinks via `stat`, unlike the directory
check's `DirEntry::file_type()`), `read_capped()` checked `metadata().len()` before `fs::read`
(TOCTOU and zero-len special files), and `Against::Folder` read without a size cap. `walk()` now
uses `file.file_type()` so symlinked version files are reported as stray, `read_capped()` uses
`File::open` + `Read::take(cap + 1)`, and `Against::Folder` enforces `MAX_VERSION_BYTES`.

## Open
- `tamma flow check` runs #954's step rules too, through the loader's one function, and the
  catalog's `actions` lists the worktree actions: the multi-repo follow-up.
- The store reader (#962 W0, second PR).
- Resolving and pinning a `requires.flows` range when a run starts: with the first action that takes
  a `flow` parameter.
