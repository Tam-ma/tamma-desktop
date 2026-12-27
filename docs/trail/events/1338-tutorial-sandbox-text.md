---
schema: 1
kind: pr
pr: 1338
title: Clarify tutorial and action-matrix text for coding tools that cannot ask Tamma
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Updated `tutorial.s9.sandbox` in `catalog.en.ts` and `catalog.ar.ts` (translated into Arabic) so it states plainly that coding tools which cannot ask Tamma before acting run in chats under their own rules with the user's access to files, network, and sign-ins, and that Tamma cannot stop their commands. Also clarified the `[sandbox]`, `[agent_routes]`, and `agent.turn.sandboxed` comments/notes in `crates/tamma-decide/src/matrix/action-matrix-v2.toml` to reflect that whole-turn sandboxing is planned rather than active.

## What we learned
PR #1325 had already removed the earlier "project folder only, no network" wording from `tutorial.s9.sandbox`, but `catalog.ar.ts` still had an untranslated English string and `action-matrix-v2.toml` comments still described whole-turn sandboxing as active.
