---
schema: 1
kind: pr
pr: 906
title: Gate-watching tests wait on the decision and the gate event, not on a clock
date: 2026-12-20
session: adopt-906
agent: claude-code
---

## What happened
"Daemon & Core (Windows)" (run 50512501800) failed three verify-gate tests with "the decision
neither finished nor opened a gate": `watching_gates_running_checks` polled every 20 ms
against a 180 s deadline, and the real `npm run test` the decision runs took longer on that
runner under the parallel suite. #906 makes the helper sleep on a condvar woken by the
decision returning or a `TASK.GATE.OPENED` event of the run (the test world's event sink),
with a 60 s / 600 s backstop that only ends a hang. `check_results`'s cancel-child test
waits on `ScriptedDevAgent::wait_until`, woken by a held turn, a cancelled turn or `poke`.

Adopted after its session ended. With a 190 s delay injected into `run_bounded`, main's
helper failed `the_verify_gate_runs_an_unchanged_confirmed_check_at_dial_75_without_asking`
at `shell_approvals.rs:107` after 192 s, the CI message.

## What we learned
- A waiter that re-checks its condition after the backstop hides a missing wake-up: removing
  either `poke` in `ScriptedDevAgent` left the cancel-child test passing, 60 s late. The
  backstop is now strict (past it, `wait_until` returns false even if the condition holds),
  and unit tests in `devruns/stages.rs` pin each wake-up and the strict backstop. With that,
  removing a `poke`, `poke`'s `notify_all`, or the gate-cancels-decision line fails a test.

## Keep doing
- Mutate the wake-up lines of an event-driven wait: a surviving mutant that only makes the
  run slower means the backstop, not the event, is what passes the test.
