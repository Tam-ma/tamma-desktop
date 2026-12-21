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

`orc/queue.rs` (schema 22) stores each message at once and reads each project's queue one message
per turn, in order, on the daemon's blocking pool. It holds primitives (enqueue, edit, remove, send
again, list) and floors (50 waiting messages, the chat's own size limits). The claim and each edit
or removal are one conditional update in one transaction. Once a message is read or removed the
queue drops its text and files; a message that was cut off, refused or failed keeps them.

The first version joined waiting messages into one turn. Review stopped that: joined messages
shared one model pick and one fate. Grouping is left to #976 D's flow.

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
  as its turn id must check that no other project already used it, or that project's queue stops.
- Crash tests did not cover a graceful stop. While the daemon was stopping, the reader went on
  claiming: each waiting message was picked up, refused by the stopping turn and lost its text.
  Test both ways of stopping, and never let a refusal delete what the person wrote.
- A queued "ok" can be read after Tamma has asked something new. Store what the person had seen
  when they wrote it; an answer or approval counts only for that question.
- `${V} args` in zsh does not split `$V`; a red-first run written that way ran nothing. Read the
  log of a run that was expected to fail before counting it.
- An outage of the accounts fails every waiting message in turn unless the queue pauses. Resuming
  on "can an account answer?" alone can still spend a message each minute when that answer is
  wrong (a full disk, an account that looks ready). The pause resumes by itself only if no account
  could answer when it began; otherwise the person says when.
- Consent needs a code floor, not a prompt label. A queued "yes" read after the Orchestrator asked
  about a run's wait could approve it with `workflow.answer`. Each message now stores which
  questions were the person's when they wrote it, and an answer to any other is refused. Send
  again keeps that record, and an edit takes it from when its box opened.
- A replayed command id must not answer "stored" when the person removed that message since.
  Otherwise Send clears the box and nothing is queued.
- Store failure codes, not the daemon's English text: the Arabic window showed English, and a
  stopped reply read as a provider failure.
- A reply that started a run and then failed must not start the same work again on Send again.
  Finding that run from the turn's record leaves a gap: the run commits first, and a daemon that
  dies before the record lets the same work start twice. The run carries the queued message's id
  (`input.queued_message`), written in the start's own transaction, and so does a start card that
  waits for the person. A card counts like an open run.
- A pause lifted with no event leaves the app's banner up, and pressing Try now leaves no record.
  Every change to the queue's state needs its event, the pause included.
- A client-side retry id outlives the person's intent. A "yes" whose answer was lost must not make
  the same "yes" months later count as already sent. Drop the id when the draft or the late edit
  is emptied, and let it expire after 15 minutes. That window is safe only because the daemon
  keeps every id for good: a test pins it.
- Every path that takes the person's open question as answered needs the same consent floor:
  the requirements run, `workflow.answer`, the "Address …" shortcut, and `workflow.resume`, which
  releases a not-done card. The fourth was found in review, not by a test. A floor checked in a
  read before the transaction that acts is no floor: the run can stop with a new card between the
  two. Check it inside that transaction, against the card it would consume.
- A per-row correlated lookup by a JSON field reads every run for each queued message. Give it an
  expression index (partial, with the same `IS NOT NULL` or `kind` term in the query, so SQLite
  can use it), and pin it with `EXPLAIN QUERY PLAN`. Compared with a TEXT column of the outer
  query, the expression gets that column's affinity and SQLite scans the whole index; a unary `+`
  on the column keeps it a seek. Assert `SEARCH … (<expr>=?)`, not just the index name.
- A limit that appears in UI text belongs to the daemon: send it with the refusal, so the two
  never disagree. Cross-model review found `daemon_ops.rs` still enforced 8,000 chars locally
  with `DAEMON_OP.INVALID`, making `CHAT.TEXT.TOO_LONG` unreachable from Desktop; chat ops now
  forward up to a transport ceiling so `tammad` returns `CHAT.TEXT.TOO_LONG` with `limit`, and
  `act-sites.v1.json` / `ACT-SITES.md` were re-blessed after the `*_written` refactors.
- A stamp of what the person saw must come from the screen they acted on. Reading it after the
  click can include a question that arrived in between.
- A test that counts calls to a shared hook races the daemon's startup recovery, which calls the
  same hook on its own thread. Count only the calls made on the test's own threads.
- The screenshots showed what tests did not: an English reason in the Arabic window, and a list of
  up to 50 messages with no height limit.
- `chrome-headless-shell --screenshot --virtual-time-budget` can save a half-painted frame: no side
  padding, black text on dark, Send greyed out, while the live DOM was right. Drive the page over
  the debug port and capture after it settles; read computed styles before blaming the code.
- A floor made of two checks needs a test for each check alone. The local mutation run found
  that `written_before` (the question was in view, and it was not asked again since) had no test
  that failed with either half removed: every scenario tripped both. The waits half alone is
  reachable only through a devrun card, because the requirements run holds a chat message itself.
- When you write a mutation that skips a call, check that the call really is skipped:
  `x.is_empty() || f()` still calls `f()` whenever `x` is not empty.

## Open
- Stop acting at once, and asking which run: #976 B. Steering a run, and removing the
  `completion_inputs` fallback: #976 C. Grouping and routing rules as a flow: #976 D.
- `RunCompletionCard`, `QuestionCard` and the Settings ask box still call `orc.chat` directly, so
  they run beside the queued turn and ahead of waiting messages: #976 B and D.
