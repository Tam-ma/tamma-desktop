---
schema: 1
kind: pr
pr: 846
title: Record locally unverifiable asked items as can't be checked here
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

A run could end in a false "Not done" escalation when an asked item can only be checked with an outside client, service or person, such as refresh behaviour in a real third-party calendar app. `completion::Item` gained optional `cannot_check_here` and `reason` fields, so `ask_completed` passes such an item, lists it in the final summary and on `WORKFLOW.COMPLETION.CHECKED`, `WORKFLOW.RUN.COMPLETED` and the Orchestrator's run.completed note, and shows it with its reason on the run completion card (English and Arabic). A run with verified outside-only items reports the distinct verdict `done_with_outside_checks`, never plain `all_done`. 17 commits, 20 files, about 6,000 lines added.

## What we learned

Letting a model mark items "can't check here" is an easy way to excuse unfinished work, and the guard went through several designs:
- Matching free-text wording about unavailability falsely refused real cases (outside-only OAuth, a real iPhone), so the item now carries a structured `dependency` and a `limitation` from a closed set (`not_installed`, `no_account_or_credentials`, `no_physical_device`, `no_network_access`, `production_only`).
- Cheap deterministic pre-filters run first: changed files, paths and symbols from the diff, local substitutes such as mock, stub, fake, emulator and simulator in the reason, excuses, multi-sentence items, non-Latin or mixed-language text. Then an independent per-item model judge decides, failing closed on false, error, malformed or empty replies. Its reply is parsed into a strict typed struct with unknown fields denied, so duplicate JSON keys are rejected.
- Heuristics for joined clauses such as "send and edit messages in Slack" refused legitimate outside checks, so they were removed and the judge prompt now says to answer `outside_only: false` when the item also asks for any local action. An earlier requirement that items lead with a verification verb was removed for the same reason.
- Cached premerge approvals must be versioned: `CANNOT_CHECK_HERE_GUARD_VERSION` was bumped on every change to the guard, ending at 13, so records written by an older guard are rechecked.
- The last review rounds made the judge's reply parsing strict: duplicate keys, array-wrapped replies and fragments are refused, and malformed or oversized items fail closed.
- When `ask_completed` is the only failing check, the Not done title names the missing item instead.
- The `tammad --test brain` suite hit two timeout flakes under load and passed 22/22 on rerun.
