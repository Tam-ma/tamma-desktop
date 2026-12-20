---
schema: 1
kind: pr
pr: 948
title: The flow sets visual verify's preview start budget, clamped in code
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
The budget is now the flow's `visual_verify.preview_start_timeout_secs` (the workflow
params already reach `run_visual_verify`). It is 15 s when the key is missing and is clamped
in code to between 1 s and a 10 min ceiling. A value that is not a whole number (integer) of
seconds is refused at workflow start, and by the step, naming the key and the value. The r6
test asks for 120 s, so it waits for its script to exit, and a hung chain still fails in
minutes. A new test gives a 1 s budget to a script that writes its marker at 8 s. The old fixed
15 s would have let it run; with the fix, the test ends once the script is stopped.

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
- Owner rule: never hard-code what can be a flow. A time budget is policy, so it travels on
  the flow's own carrier. Code keeps a hard ceiling: a flow may set less, never more.
- Never fall back silently on a bad setting. This failure was itself a silent fallback (the
  static page reported `Done`). A set value that is wrong stops the run and names itself.
- To prove a budget is honoured, give it a short value and a subject that outlives it. That
  takes seconds. A subject that outlives the default takes as long as the default.

## Open
#949: a timed-out auto-detected preview still falls back to the static page silently. Planned:
a flow knob `on_preview_timeout` and a visible warning on the result.
Project settings cannot set the budget yet: `project.visual_verify` takes only a mode.

