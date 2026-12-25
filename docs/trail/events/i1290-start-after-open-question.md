---
schema: 1
kind: incident
issue: 1290
title: Tamma started work again while its question to the person was still open
date: 2026-12-25
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened

A failed run wakes the Orchestrator. Two wake-ups about the same failure read at the same time:
one asked the person how to go on, the other started the work again five seconds later. In
another run a start card waited, and a wake-up replaced it with a start of its own.

The start, the resume and the card now check for an open question or card in their own
transaction (`crates/tamma-workflows/src/orc/person_first.rs`). One wake-up at a time reads about
a work, and a failed Tamma AI run always asks before it goes on or moves to a local flow.

The review of the first version found two gaps, both on the person's own messages. A run they
were asked about held later starts for good when the work went on as a new run, because nothing
links the two. Work started on a later message of theirs ends that hold now. And a message
written before the question could still start something new, not only resume.

## What we learned

- Every rule about asking was in the turn's own rules. Nothing outside the turn knew that
  another turn had asked.
- "The person has no question waiting" was written when the failure was recorded. By the time
  the turn read it, it could be wrong.
- A stored question can't be told apart by its text. The run it was asked for can.

## Keep doing

- Check in the transaction that acts, not before the turn.
- Put two turns in order with a gate in tests, not with a wait.

## Stop doing

- Writing the state of the person's questions into a message that is read later.

## Open

- Tamma takes a reply in chat as an answer by reading it. A "no" can't be checked by the program.
- Taking on an issue and running a schedule check just before they start, not in the same
  transaction.
- On the person's own message, Tamma can still ask which way to go and start one of the ways in
  the same turn, when no question about a stopped run is open.
