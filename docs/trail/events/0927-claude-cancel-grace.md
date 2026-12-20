---
schema: 1
kind: pr
pr: 927
title: The Claude cancel grace is judged by when the peer answered, not by when the driver read it
date: 2026-12-20
session: b8c0ca20-df80-44ab-bf42-dee4253b22d4
agent: claude-code
---

## What happened
`stream_json_cancel_sends_interrupt_then_reports_cancelled` failed twice on #915's Windows
nextest shards with "graceful interrupt, no kill". It was a product bug, not a flake. In
`drive_inner` (claude.rs) the cancel grace started at the interrupt and was checked at the
top of every loop turn. It kept running after the peer had answered, and the driver's own
work counted against the peer. A probe showed the mock answering 0.1 ms after the
interrupt. `classify_text` on the cancelled result then took about 200 ms, because its
regexes are compiled lazily on first use. On the next loop turn the 300 ms test grace had
passed, and the driver killed a peer that had already answered. Run one process per test
(as nextest does), the test failed 34 of 500 times on an idle Mac. In production (both
graces 5 s) the same bug kills a peer that answered in time whenever the driver's own work
pushes it past the deadline, for example a slow sink. It also counted the exit from the
interrupt, so a peer that answered late in the cancel grace had only the rest of it to
exit.

Each stdout line now carries the time the reader thread received it. A cancelled peer is
killed only when nothing it sent arrived before the deadline. Once it answers the
interrupt, `exit_grace` counted from the answer bounds its exit, whatever `cancel_grace` is.
A peer that answers and then never exits is still killed, at answer + `exit_grace` (5 s by
default).

## What we learned
- A deadline for another process must be judged by when its answer arrived, not by when
  the driver read it. A deadline checked at the top of a loop also charges the peer for
  the driver's own work in the previous turn.
- nextest runs each test in a fresh process, so lazily built state (`OnceLock` regexes) is
  cold in every test. `cargo test` hides that, because an earlier test in the same process
  warms it. A timing test that passes under `cargo test --workspace` can fail under nextest
  every time it is the first to touch such state.
- A test whose peer answers should not race the grace at all. The regression tests for a
  slow sink and a slow exit use a `Barrier` handshake, so the answer is queued before the
  interrupt goes out and only the thing under test can cross the short grace. The original
  test, and the test that the exit is still bounded, use a cancel grace of `WAIT`.

## Keep doing
Before calling a timing failure a flake, put a timing probe on the failing path and run the
test one process per run, as nextest does.
