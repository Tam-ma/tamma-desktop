---
schema: 1
kind: pr
pr: 986
title: Read the published flows from the signed store and keep them on the computer
date: 2026-12-20
session: 461fc2d9-f28c-425e-b7b9-f47ac655f47e
agent: claude-code
---

## What happened
Desktop reads its shared flows from the signed store at flows.tamma.dev. The daemon sets the saved
flows before the workflows recover, checks the index at start and about every hour, and fetches
the versions new runs need right after it. An index counts only when a built-in key signed it and
its `seq` is not below the highest one trusted. A version that is missing or has the wrong bytes
holds back only its own flow; an older version runs only in place of one this app cannot run. A
run keeps its version and sha256. A failed check is logged. With no flow to run at all, the chat
says once whether they are still to be downloaded or this version of Tamma cannot use them.

## What we learned
Two writes that belong together need an order in which a crash between them is harmless. The
highest trusted `seq` is written before the index, so a crash leaves an older index that was
trusted before. The rollback rule therefore applies to a fetched index, never to the saved one.

A test that checks only the flows that came out missed that a flow id from the index was no longer
validated: the loader refused it later, after its path had been joined. Where a check guards a
path, assert that the path was never asked for.

A size limit on reading and a hash of the contents can make each other untestable. Where one check
made another impossible to trigger, the second was removed.

A test that damages a file before the request does not cover damage between the request and its
"unchanged" answer. The test server damages the file as the request arrives.

Arabic is behind an experimental flag. A front-end test must switch it on, or `setLocale("ar")` is
ignored and the test sees English.

A value a server sends and we send back needs its own check: `ETag: *`, saved as it came, would
have made every later answer "unchanged" and frozen the flows for good.

Deleting the line that starts the checks, or swapping two start-up steps, passed every test: each
part was tested alone. The order is now in one function that a test runs with one blocking thread
and a clock that notes what is set when the recovery reads the time.

Dropping a task does not stop the blocking work it started. The checks' writes are tracked, and the
drain waits for them before the state folder is released.

Every network request in the app was a listed gap in the act log, so there was no event to reuse.
The store's requests are the first to record one; the request's record is written when it is
dropped, so one cut off by a shutdown is not lost.

## Open
- The privacy text and at least one published flow must be live before the first release with this.
- Choosing and pinning a `requires.flows` range when a run starts: with the first action that takes
  a `flow` parameter.
