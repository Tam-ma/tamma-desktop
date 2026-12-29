---
schema: 1
kind: pr
pr: 1355
title: Persist person refusals across runs, checkouts, and parts
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added a unified `person_refusals` table (schema v25) in `tamma-workflows` so a person's refusal holds across raised automation levels, restarts, and later runs in the same checkout. Wired refusal checks atomically inside `action_gate_inner`'s routing transaction, escalation bookmark propagation, `git_commit_push`, `lifecycle` acceptance checks, `devruns` subject decisions, and `tamma-brain-client` cross-part/replaced-part lineage propagation. Added an explicit opt-in (`decide_by_settings_again`) to clear run-level action-kind locks, while keeping explicit yes answers scoped to the single card.

## What we learned
- Subject refusal recording must match only explicit refusal or redirection choices (`reject`, `restore_red_tests`, `back_to_coding`, etc.) and never record an approval choice such as `approve_red_edit` as a refusal.
- Event payloads must never carry local checkout paths, targets, or content hashes from refusal scopes; keep all scope details local to `workflows.sqlite`.
- After blessing `act_sites`, regenerate `docs/spec/ACT-SITES.md` with `python3 scripts/act-sites-table.py`.
