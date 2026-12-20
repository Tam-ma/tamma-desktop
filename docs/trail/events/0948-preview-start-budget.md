---
schema: 1
kind: pr
pr: 948
title: Visual verify takes its preview start budget from the service limits
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
`r6_approving_head_preview_command_allows_run_and_new_head_reprompts` failed three times in a
row on #915's Windows shard 5 ("approved head1 script should have run", 18.6 to 19.0 s).
`run_visual_verify` waits a fixed 15 s for a preview command. On Windows the auto-detected
command is `npm.cmd run start` (cmd, then npm, then cmd, then `node approved.js`). Under
shard-5 load that chain took more than 15 s to reach the script, so the tree was stopped before
node wrote the marker. The static page fallback then served, and the step still ended `Done`.
The budget is now `Limits::preview_start_timeout`, still 15 s by default. The r6 test gives it
120 s, so it waits for the command to exit. A new test runs a script that writes its marker
only after the default budget.

## What we learned
- Load alone did not reproduce it. Alone, under `cargo test` or nextest, the chain reached the
  script in 0.3 to 0.6 s. 144 parallel `cargo test` runs under extra load all passed. Only a
  real shard-5 run showed it: the approval step took 11.85 s, against 0.72 s for the step
  before it. 3.2 s of setup plus the full 15 s budget is the 18.6 to 19.0 s of the failures.
- A step that ends `Done` says nothing about which path it took. Visual verify has many
  fallbacks to `Done`: a candidate that times out or exits, the static page, a failed preview
  worktree, the manifest scan deadline. A test that needs one path must check for that path.
- A test whose subject must run to its end should wait for its exit, under a budget no runner
  reaches, not race the product's wall-clock default.

## Open
An approved auto-detected preview that neither serves nor exits within the budget falls back
to the static page. Only a tracing warning records it, so the person is not told their dev
server did not come up.
