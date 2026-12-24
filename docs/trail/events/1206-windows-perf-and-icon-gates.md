---
schema: 1
kind: pr
pr: 1206
title: The append gate no longer times SQLite's checkpoints, and icons a page replaces are checked whatever Chrome requested
date: 2026-12-24
session: dc679a80-3f80-4dec-8e37-0e061eab297e
agent: claude-code
---

## What happened
Two tests failed at random on Windows CI and blocked merges and releases.

**`tamma-store::perf_gates` (issue #1026).** The slow appends were SQLite's automatic checkpoints.
With `synchronous = NORMAL` an append flushes nothing, except when its commit takes the WAL past
1,000 pages: then the same call flushes about 4 MB of WAL, writes the pages back and flushes the
database. That is 14 of the burst's 200 appends, more than the 5% a p95 leaves out. On a runner
with a slow disk two of them took 16.4 s and 11.2 s (job 159663189618). The canary from #1027
made about 250 one-row commits, never reached a checkpoint, and saw only its own small flushes: 7%
to 19% of each stall. The burst now runs with a reader open that keeps checkpoints out, and the
test fails if one runs anyway. A new test holds the disk work to counts read from the WAL, with
no clock: one commit per append, at most 150 pages on average (65 measured
over its 60 appends, 75 over the burst's 200), and no checkpoint
before 1,000 pages. The time limits did not change. The canary no longer flushes, as the appends
don't.

Regressions put into the store, each caught: a lock held 4 s over two writes (stall storm), a
checkpoint after every append (counts), an fsync per event (cost), `synchronous = FULL` (counts).

**`visual_verify` icons (issues #1036 and #1020).** This was a hole in the product, not only the
test. Chrome requests the icon it finds declared when it gets round to it. If a page declares a
missing icon and replaces it, or changes its URL, in the same turn, Chrome may never request it, so
no 404 is logged and the check passes. The page observer knew the icon had been declared, but that
was only used to judge a 404 that did arrive. Now, when the console is read, the backend requests
(`Network.loadNetworkResource`) each icon declared since `load`, replaced since, and never requested
by Chrome, and logs a missing one as Chrome does. The 80 ms spin that 15 test cases used to give
Chrome time is gone. Without the product fix the two flaky tests then failed 2 of 2 runs, and a new
test, with 13 missing icons declared in one turn, failed 3 of 3.

**What was shown, and what was not.** The checkpoint was found by reading the WAL on macOS. On Windows
a loop (run 51673758842: six runners, nothing else running, this version and main's in turn) passed
36 of 36 for each test here, and 36 of 36 for main's version too. So the old failures did not come
back, and the loop shows that the new tests are stable on Windows, not that they cure the flake.
The case for the fix is the cause, and the tests that fail without it. The loop's append times
support the cause: with checkpoints in the burst the worst append was the longer one in all 36 pairs.

| Windows, 36 bursts each: median (highest) | main | this version |
|---|---|---|
| Median append | 11.6 ms (12.4) | 12.5 ms (13.9) |
| p95 | 238 ms (432) | 14 ms (25) |
| Worst append | 350 ms (2,145) | 45 ms (99) |

The log doesn't say which appends checkpointed, and main's canary also flushed, so this fits the
cause but doesn't prove it append by append.

## What we learned
- Find out what the slow operations have in common before measuring the host. Reading the WAL after
  each append showed at once that the slowest were the ones that checkpointed.
- A read transaction opened before the writes keeps SQLite's automatic checkpoint from doing any
  work, with no change to the store.
- Read a WAL's work from the `-wal` file only. On Unix, closing another handle on the database or
  its `-shm` file drops the process's locks on it.
- The first guess for the icons, that Chrome cancels a request still in flight when the page
  replaces the icon, was wrong: held for 2 s, the request still finished and its 404 was logged.
  Only a request that was never sent is lost.
- A path in the test server's log does not say which visit asked for it. The log covers every visit.

## Keep doing
- Put work the disk decides under counts, and time only what the code decides.
- When a test needs a pause to give another process time, ask whether the product needs it too.

## Stop doing
- Trusting a mutation run that passes before checking that the mutation was reached. Two tests in
  one process shared a mutation's counter, so the timed one got one stall, not two, and passed.

## Open
- No gate times a checkpoint now. In production it still runs inside the append, about 1 append of
  100 events in 14, and makes that append wait for the disk. Moving it off the append path: issue
  #1207.
- The static preview server is the one app that takes a secret header, and the backend's own icon
  request can't carry it (checked in real Chrome: it doesn't pass through `Fetch`, and the server
  answers 403). So that flow's own icons are skipped, and one replaced in the same turn can still
  pass there: issue #1208.
- A failed read of the page's icons skips the check, and one console read can take about 7 s: issue
  #1209.
- An icon that is still declared when the console is read is left to Chrome, which picks one of
  several sizes. One pointed at a new URL so late that Chrome has not asked for it yet is not
  waited for (issue #1209).
