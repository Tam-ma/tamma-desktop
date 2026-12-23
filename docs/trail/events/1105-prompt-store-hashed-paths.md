---
schema: 1
kind: pr
pr: 1105
title: The store reader takes prompt entries in the hashed path form the live index uses
date: 2026-12-23
session: fe6feb44-5249-4ce4-a866-ff8b7a3c9ce0
agent: claude-code
---

## What happened
v0.1.70 used none of the store's prompts. The live production index (seq 96) lists all 403 as
`prompts/<role>/<action>/<sha256>.md`, the form STORE.md names. `prompt_entry` accepted only
`prompts/<role>/<action>.md`, so it dropped every entry without a log line. Planning then
failed with `PROMPT.NOT_FOUND`, and the message told the person to go online. The store
ruling: Desktop's index moves to the flat form, Lite and Brain keep the hashed one, and the
reader takes both. The path is never joined as given: it must equal one built from the key
and `sha256`. Each refused entry now carries a reason code. The daemon logs it once, plus one
count line. "Go online" is shown only when no index was downloaded. Prune now walks the
hashed folders.

## What we learned
- Every test of the prompt reader used a fixture written from the reader's own code
  (`prompts/<role>/<action>.md`), never from STORE.md or the live index. The tammad e2e home
  seeds prompts straight into the user layer (`seed_role_prompts`), so no test ever passed
  the store's prompts through the store reader. `release.yml` builds and packages the app
  but never starts it against the live store.
- STORE.md itself says "Read it; don't build it" for the prompt path. The contract and the
  reader's safety rule disagreed, and nothing compared them.
- `PromptError::NotFound { store_empty }` was worked out from "the base layer is empty". That
  can't tell "never downloaded" from "downloaded and all refused", so the message was wrong
  in exactly the case that mattered.

## Keep doing
- Copy one real entry from the live index into the reader's tests, unchanged (key, path,
  sha256, size). A made-up fixture only proves the code agrees with itself.
- A drop of anything signed gets a reason code and a log line. A silent `filter_map` over
  index entries hides a whole outage.

## Open
- A release gate: the built app starts with an empty home, reads the live store, accepts
  every prompt and flow meant for it, and runs one planning step past prompt loading with a
  scripted agent. It comes in the PR after this one, before 0.1.71 is published.
