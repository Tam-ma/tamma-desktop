---
schema: 1
kind: pr
pr: 1251
title: Tamma AI is told what settled the open requirements points, and a wait it gives back is the person's
date: 2026-12-24
session: a370268a-2cb1-4ee7-878d-bde059e6dd2c
agent: claude-code
---

## What happened
A requirements run on Tamma AI could not say why its `ask` step asked nothing, so the server had to
guess whether the person had answered. The receipt now says so (`settled_by`), and only to a gateway
whose answers list `requirements_settled_by` (#1232, stacked on #1237).

The first version left the field out again when the gateway's header went away before a retry. The
server's document forbids that: a gateway knows a repeated receipt by its whole content, so a changed
one is refused. The choice is now made once, when the receipt is built, and kept with it. Only a `400`
that names the field changes a receipt, once. When the first receipt had been taken and its answer
lost, that receipt is tried again every 5 minutes for 15 minutes, or until the server says the run
has moved on. Then the work waits for the person, who can try again or cancel. A first version moved
the run to this computer instead. That was taken out: a run does not change where its flow comes
from unless the person chooses it.

When Tamma AI gives the same wait back after an automatic answer, it is the person's: one chat
message, never held for the Orchestrator again, across a restart too.

The app's log now records each `ask` receipt sent and each approval wait received: ids and codes
only, taken from what was sent or received. A value that is not an id is written as "invalid".

## What we learned
- A retry must repeat the request, not decide it again. Anything read "right before sending" breaks
  that.
- An automatic answer and the person's later one to the same wait had the same request id, so the
  server would have replayed its first reply. An id must name who answered, not only what.
- The driver still marked a run as assumed after `settled_by: answers`. Only the test that follows
  the engine's own run to the end showed it.

- The test server followed an old rule: it went on to write when incorporate reported nothing new.
  The real 1.1.0 flow asks whenever the assessment is unclear. Tests against the wrong copy would
  have hidden or invented a round limit.

## Keep doing
- Copy the server's own test run into the test server, step by step.

## Stop doing
- Letting a test server hand out the same token for ever: it hides a client that keeps an old one.

## Open
- Nothing here has run against the real gateway. Production runs engine 25, and the field takes
  effect in runs of `desktop-requirements` 1.1.0, which only a client that declares it gets.
