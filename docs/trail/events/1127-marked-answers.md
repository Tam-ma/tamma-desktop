---
schema: 1
kind: pr
pr: 1127
title: Marked answers (engine 20) — a refused automatic answer leaves the wait to the person
date: 2026-12-23
agent: claude
---

## What happened
Desktop declares `marked_answers` on every start (tamma #867). An automatic answer passes where 0.1.70's rules allow it or where the wait marks the option `orchestrator: true`. A missing mark is never read as anything, and Desktop cannot tell the cell's engine version (the start, next-step, catalog and header answers carry none), so there is no engine switch (supervisor ruling, option 2). On `400 approval_requires_user` the wait goes back to the person for good: `PendingHuman.person_only` on the Brain run path, and `ReqWait.person_only` saved with the run's wait for requirements and debug/coding runs. The card shows, the run keeps waiting, and nothing is resent. Before this, the Brain run driver removed the slot and ended the local run. The requirements and devruns drivers stayed in `respond` and resent the automatic answer on every drive, so the person never saw the card.

## What we learned
A refused answer is not a failed call. When the cell keeps the wait open, the local state must go back to "waiting for the person" and stay there, also across a restart, or the client either ends a live run or keeps resending what the cell refuses. Put the mark in the row that already persists the wait, and carry it over when the same wait id comes again (`/active`, reconcile), so no migration is needed. Undo a refused answer by its delta, not by a snapshot: the person keeps acting while the answer is in flight (a routed message), and restoring whole lists erases that. Give an automatic answer its own idempotency key, or a gateway that replays by key hands the person's answer the refusal. A floor that depends on a fact the data does not carry (whether an assumption keeps existing behaviour) waits for the fact rather than shipping fail-closed: #1127 merged on #1113's `keeps_existing`, and the interim fail-closed rule never reached a release. Match a cell's refusal by status and the code at the end of the message, not the top-level code: every refusal arrives as the generic `bad_request`.

## Keep doing
Check what the client can actually learn from the wire before writing a rule that depends on it: here the engine version was not on the wire at all. Mock cells for each engine (`marked_answers_cell`, `marks_only_cell`) let one test run the same wait on an older cell and a newer one. For each undo or guard line, write a test that fails without that line, and say how it fails.
