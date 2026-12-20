---
schema: 1
kind: pr
pr: 987
title: The slow-icon favicon test repeats its visit when Windows has no socket buffers
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`a_click_navigation_that_commits_after_the_settle_still_waits_for_its_icon` failed once on a
Windows shard (job 156329986207, #984): Chrome's icon request ended in
`net::ERR_NO_BUFFER_SPACE`. The test now repeats its visit for exactly that error, at most three
visits in all. Every other missing 404 still fails at once.

## What we learned
- No Tamma test was found using up the sockets. In three sampled reruns of the shard (run
  50665334868) there were at most 404 TCP entries, against 16,384 outgoing ports, and at most
  3.5 GB committed of 19.3. Windows returned `ENOBUFS` only at about 16,100 open connections.
- The error did not come back, so what that runner ran out of is not known.

## Keep doing
If this error shows up in other tests, sample the runner before adding more retries: a second
case would point at something that the one-off did not.
