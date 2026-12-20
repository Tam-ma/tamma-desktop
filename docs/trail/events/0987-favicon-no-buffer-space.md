---
schema: 1
kind: pr
pr: 987
title: Two flaky tests fixed, the slow-icon favicon visit and the per-turn chat timeout
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
- `a_click_navigation_that_commits_after_the_settle_still_waits_for_its_icon` failed once on a
  Windows shard (job 156329986207, #984): Chrome's icon request ended in
  `net::ERR_NO_BUFFER_SPACE`. The test now repeats its visit for exactly that error, at most three
  visits in all. Every other missing 404 still fails at once.
- `m1_per_turn_chat_timeout_and_remaining_seconds_in_prompt` failed once on a Linux shard (job
  156346071204): it wanted a whole call with a 40 ms turn limit to end within 250 ms. Its fake chat
  now holds the reply until the test lets go, and the test checks that the call returned first.

## What we learned
- No Tamma test was found using up the sockets. In three sampled reruns of the shard (run
  50665334868) there were at most 404 TCP entries, against 16,384 outgoing ports, and at most
  3.5 GB committed of 19.3. Windows returned `ENOBUFS` only at about 16,100 open connections.
- The error did not come back, so what that runner ran out of is not known.

## Keep doing
- If `ERR_NO_BUFFER_SPACE` shows up in other tests, sample the runner before adding more retries: a
  second case would point at something that the one-off did not.
- To show that a call does not wait for something, hold that thing until the call has returned. A
  time limit in the fake is only there to turn a hang into a failure.
