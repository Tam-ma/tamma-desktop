---
schema: 1
kind: pr
pr: 1035
title: The slow 503 error body test proves the turn deadline by order, not a 750 ms bound
date: 2026-12-20
session: d79d32c2-2ed0-45b1-b43d-ec11d2d23984
agent: claude-code
---

## What happened
`http_api_slow_error_body_respects_single_total_deadline` failed on loaded Linux shards (763 ms,
798 ms) against a fixed 750 ms bound for a 300 ms turn deadline. The server now keeps dripping
the 503 body and holds it open until the test has its error back (or a 30 s cap), and records
when it let the body end. The test checks the error came back while the body was still held,
and no earlier than the deadline. Red first: with the error-body read made to wait for the
body, the new check failed after the 30 s cap (run 50713039152, job 156487752069). Closes #1028.

## What we learned
- A lower bound (at least the deadline) is safe on any runner; an upper bound only measures it.
- A check that the test reached the path it means to prove (`body_started`) is itself timed
  against the deadline; the turn deadline went from 300 ms to 2 s so only a 2 s server stall
  could fail it. The order proof doesn't depend on the deadline's size.
- The hold must end only on the test's signal or the cap: a write failing because the client
  hung up would otherwise end it and race the test's check.

## Keep doing
Prove "doesn't wait for X" by holding X until the answer arrives and checking it is still held.
