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
- **`sections` and `documents`** are refused as `unsupported`: nothing says what a reply must contain to have them. The contract (tamma-brain f5eb13b, pinned here) now says the same and has no example of them, so the refusal is tested in `tests/engine8.rs`, not from the contract. The gateway still passes the two lists on.

- **The contract's newer examples.** The pinned contract also describes engines 14 to 23. The 37 examples this client does not carry yet are listed in `tests/protocol_contract/not_supported_yet.rs`, each with the issue or branch that will carry it. The list tells an example that does not parse from one that parses and loses a field. A test fails when an example on it starts to round-trip, fails in another way, or is gone from the contract.
- **What can reach this client unread:** `approves` on a wait option, `accepts_action_outcomes` on a step, and `run_unreadable` as the message of a conflict. No capability gates them. Ignoring `approves` leaves a gap: with a plan that cannot be verified, a list of names decides, so an approving option called `edit` would pass (#1215). The other two change nothing. `read_only` and `refusal` on a step are held back by the server from a client that does not declare them.

## What we learned
- A reply passes through a step that rewrites it before it is saved, so a check of the reply says nothing about what a later step reads.
- A reply with `status` and a text `summary` is taken for a step result. With a list `summary` it is not, and is saved as it is.
- A cap in characters is not a cap in bytes. The check before the call counts one byte per character, so text in other scripts can still be too large and is caught in the saved row.

## Keep doing
- Judge what later steps read, not what the model said.
- Refuse a declaration that can never work before spending a model turn on it.
- Hold limits that two crates share together with a test.

## Open
- Outputs and hashes on `seats` and `for_each` steps.
