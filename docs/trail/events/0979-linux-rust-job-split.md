---
schema: 1
kind: pr
pr: 979
title: The Linux Rust job runs as parallel jobs, and slow apt downloads are cut off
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

## What we learned
- `cargo test` runs its test binaries one after another (537 here), so its time grows with every
  new binary. nextest runs several at once.
- A missing cache adds only about 2-3 min to the Linux job. Look at test time first.
- A slow mirror that keeps sending never trips apt's own timeout. Put the limit around the
  download only, never around dpkg.
- `timeout --kill-after` is not enough on these runners (uutils coreutils 0.10.0): in run
  50662045875 a child that ignored TERM outlived it, and both later tries failed on apt's lock.
  `apt-install.sh` kills the process group
  itself, and the same case then passed (job 156327919978).
- apt resumes between tries: with the download throttled (job 156327919678), the last try needed
  27.8 MB and fetched 6.8 MB.
- Do not compare `cargo test`'s printed totals with nextest's: tests that rerun their own binary
  print a second total. Compare by binary and test name.
- nextest marked two sandbox tests leaky that `cargo test` had passed without a word
  (`a_holder_that_does_not_identify_itself_is_refused`, `other_processes_are_out_of_sight`). Each
  killed only a shell it had started, and the shell's `sleep` kept the test's output open. They
  now start the shell in its own process group and kill the group.

## Keep doing
Before raising a limit, compare the shard times with the table. Over 60% of the limit, add a shard.

## Open
The repository's caches are over the 10 GB limit (11.39 GB), mostly per-PR copies, so many runs
start cold.
