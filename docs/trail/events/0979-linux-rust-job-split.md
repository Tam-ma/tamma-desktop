---
schema: 1
kind: pr
pr: 979
title: The Linux Rust job runs as parallel jobs, slow apt downloads are cut off, and three flaky tests are fixed
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
"Rust Build, Clippy & Tests" hit its 45 min limit on #922 (job 156297381475). Running the tests
had grown from 2.9 min on 2026-12-03 (2,641 tests) to 22-25 min (about 9,300), and the sandbox
step from 2.5 to 6-8 min. Successful PR runs on 2026-12-20 had a median of 38.8 min.

#979 runs format, Clippy and doc tests, the nextest shards, and the sandbox escape tests side by
side. The required check keeps its name, on a job that fails unless all of them succeeded.

First run (head 118e17035, no cache, two shards, 30 min limits; now three shards, because of
shard 2):

| Job | Wall time | Share of limit | Tests |
|---|---|---|---|
| format, Clippy, doc tests | 4m09s | 14% | |
| shard 1/2 | 16m06s | 54% | 4,648 in 514 s |
| shard 2/2 | 20m00s | 67% | 4,638 in 721 s |
| sandbox | 10m04s | 34% | |

"Desktop Host (ubuntu-latest)" hit its 20 min limit once (job 156294804381) because the apt
mirror sent 64 MB at 98.7 kB/s. `scripts/ci/apt-install.sh` now ends such a download after 2 min
and tries again without the Azure mirror.

Three flaky tests are fixed here too. They were #987, which was folded in because the second one
failed two runs of the third shard in a row:
- `a_click_navigation_that_commits_after_the_settle_still_waits_for_its_icon` failed once on a
  Windows shard (job 156329986207, #984): Chrome's icon request ended in
  `net::ERR_NO_BUFFER_SPACE`. The test now repeats its visit for exactly that error, at most three
  visits in all. Every other missing 404 still fails at once.
- `m1_per_turn_chat_timeout_and_remaining_seconds_in_prompt` failed on a Linux shard (job
  156346071204, and its rerun): it wanted a whole call with a 40 ms turn limit to end within 250 ms. Its fake chat
  now holds the reply until the test lets go, and the test checks that the call returned first.
- `a_judged_unknown_program_is_remembered_and_answered_without_the_model_next_time` failed on a
  Windows shard (job 156355351976): the fastest of eight replays took 11 ms, over its 10 ms limit.
  #779 had already eased that measurement once. A new test counts the replay's classings and
  compares its time with those classings timed alone on the same machine.

## What we learned
- `cargo test` runs its test binaries one after another (537 here), so its time grows with every
  new binary. nextest runs several at once.
- A missing cache adds only about 2-3 min to the Linux job. Look at test time first.
- A slow mirror that keeps sending never trips apt's own timeout. Put the limit around the
  download only, never around dpkg.
- `timeout --kill-after` is not enough on these runners (uutils coreutils 0.10.0): in run
  50662045875 a child that ignored TERM outlived it, and both later tries failed on apt's lock.
  `apt-install.sh` kills the process group itself, and the same case then passed (job
  156327919978).
- apt resumes between tries: with the download throttled (job 156327919678), the last try needed
  27.8 MB and fetched 6.8 MB.
- Do not compare `cargo test`'s printed totals with nextest's: tests that rerun their own binary
  print a second total. Compare by binary and test name.
- nextest marked two sandbox tests leaky that `cargo test` had passed without a word
  (`a_holder_that_does_not_identify_itself_is_refused`, `other_processes_are_out_of_sight`). Each
  killed only a shell it had started, and the shell's `sleep` kept the test's output open. They
  now start the shell in its own process group and kill the group.
- No Tamma test was found using up the sockets. In three sampled reruns of the shard (run
  50665334868) there were at most 404 TCP entries, against 16,384 outgoing ports, and at most
  3.5 GB committed of 19.3. Windows returned `ENOBUFS` only at about 16,100 open connections.
- `ERR_NO_BUFFER_SPACE` did not come back, so what that runner ran out of is not known.

## Keep doing
- Before raising a limit, compare the shard times with the table. Over 60% of the limit, add a
  shard.
- If `ERR_NO_BUFFER_SPACE` shows up in other tests, sample the runner before adding more retries: a
  second case would point at something that the one-off did not.
- To show that a call does not wait for something, hold that thing until the call has returned. A
  time limit in the fake is only there to turn a hang into a failure.
- A fixed time limit on a debug build measures the test machine. Count the work, and time it
  against the same work on the same machine. A product's time limit belongs in the nightly release
  check (`approval-delay.yml`), which does not time a replay today.

## Open
The repository's caches are over the 10 GB limit (11.39 GB), mostly per-PR copies, so many runs
start cold.
