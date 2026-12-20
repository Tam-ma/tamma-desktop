---
schema: 1
kind: pr
pr: 980
title: Chat messages wait in a durable per-project queue; composer drafts survive a restart (#976 A)
date: 2026-12-20
session: 570c631a-5c42-4347-b40c-a4c686237ee6
agent: claude-code
---

## What happened
Send was off while the Orchestrator replied, in every project, because `Composer.svelte` had one
`sending` flag and a `sending || session` guard. A daemon restart mid-reply left a message
unanswered with nothing to show for it, and drafts lived in memory only.

`orc/queue.rs` (schema 20) stores each message at once and reads each project's queue one turn at
a time on the daemon's blocking pool. It holds primitives (enqueue, edit, remove, send again,
list) and floors (50 waiting messages, the chat's own size limits). Messages that pile up are
joined into the next turn. The claim and each edit or removal are one conditional update in one
transaction. Once a message is read or removed the queue drops its text and files.

Nine of twelve UI and draft tests failed with main's `Composer.svelte` and `ui.svelte.ts`.

## What we learned
- The effects of a turn (a started run, a start card, an answer) are not keyed to the message, so
  replaying a cut-off turn can start a second run. A turn whose message is already in the chat is
  marked `interrupted` instead, and only the person sends it again. A turn that stored its receipt
  settles as read.
- A reader that checks "did more come?" under a lock and frees its slot after releasing it loses a
  send that lands between the two. 150 rounds of concurrent sends did not catch that mutation; a
  direct test of the slot (`a_send_as_the_queue_empties_always_finds_a_reader`) does. Check and
  free in one step under the lock.
- A crash test whose second model never asks for the action cannot fail. The model after the
  restart has to start a run when it reads the message, or "exactly one run" proves nothing.
- Faking a crash by editing rows back to `picked` stopped matching reality once settling cleared
  the text. A trigger that refuses the settling write is the real fault.
- The turn's receipt is keyed by command id alone, so a queue that reuses the person's command id
  as its batch id must check that no other project already used it, or that project's queue stops.
- `${V} args` in zsh does not split `$V`; a red-first run written that way ran nothing. Read the
  log of a run that was expected to fail before counting it.
- The screenshots showed what tests did not: an English reason in the Arabic window, and a list of
  up to 50 messages with no height limit.

## Open
- Stop acting at once, and asking which run: #976 B. Steering a run, and removing the
  `completion_inputs` fallback: #976 C. Batching and routing rules as a flow: #976 D.
- `RunCompletionCard`, `QuestionCard` and the Settings ask box still call `orc.chat` directly.
