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

## What we learned
A JSON Schema validator's message quotes the value that failed, and its instance path holds the
author's own keys. Both can carry a secret into a public CI log, so a finding is a code and a
pointer that stops before any key the schema does not declare.

`apps/desktop/src-tauri` has its own `Cargo.lock`. Moving a test dependency of a workspace crate to
a normal one changes that file too, and only a `--locked` command there shows it.

CI starts by itself only for pull requests into `main`. A stacked one needs
`gh workflow run ci-and-security.yml --ref <branch>`.

## Open
- The store reader, and resolving a `requires.flows` range when a run starts (#962 W0, second PR).
