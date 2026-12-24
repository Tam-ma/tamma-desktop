---
schema: 1
kind: incident
issue: 1173
title: Steps with output.local run, and their local text stays on this computer
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
Desktop refused every step with `output.local`. It now runs them: the reply format names each local field and its caps, repair turns correct the reply without doing the step's work again, and later steps fill from the saved output. The rules are in `docs/spec/FULL-MODE-BRAIN-DRIVEN.md`, section 9.
- **The saved row decides.** The first version judged the reply. A 150 KB reply within its caps was then saved cut, or as a pointer to a file without the local fields, and the step still reported success. The check now reads the saved row, and a row that does not fit is dropped. It runs right after the turn, with the hash check of #1086 and from the same read, so a later commit or push does not run for a step that failed.
- **Declarations that can never work are refused before any call:** caps larger than what is kept, one name in `report` and `local`, and names that a saved step result has for itself. The local log names the field.
- **`summary`** stays allowed in `local`, because the contract's own example uses it. There it is a list. As a text it is the result's own summary, so an empty one is corrected or fails with `output_invalid`.
- **`sections` and `documents`** are refused as `unsupported`: the contract does not say what a reply must contain to have them.

## What we learned
- A reply passes through a step that rewrites it before it is saved, so a check of the reply says nothing about what a later step reads.
- A reply with `status` and a text `summary` is taken for a step result. With a list `summary` it is not, and is saved as it is.
- A cap in characters is not a cap in bytes. The check before the call counts one byte per character, so text in other scripts can still be too large and is caught in the saved row.

## Keep doing
- Judge what later steps read, not what the model said.
- Refuse a declaration that can never work before spending a model turn on it.
- Hold limits that two crates share together with a test.

## Open
- The server side has to say what a reply needs for `sections` and `documents`, or stop offering them.
- Outputs and hashes on `seats` and `for_each` steps.
