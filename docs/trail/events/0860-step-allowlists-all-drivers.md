---
schema: 1
kind: pr
pr: 860
title: Enforce step tool allowlists across drivers, make max_turns optional, and settle held calls by rules
date: 2026-12-20
session: 8fa64923-6654-4725-a932-b23c89023858
agent: claude-code
---

## What happened

Full-mode coding steps skipped every non-Claude driver (Codex, Antigravity, Kimi Code,
OpenCode `serve_bridge`) as `restrictions_unenforced`. Two capabilities caused the skips: the
tool allowlist and `max_turns`. One shared pre-execution gate (`tool_allowlist::decide`) now
checks each driver's approval channel against the step's allowlist. A driver without a channel
that can block a call before it runs stays `enforces_tool_allowlist = false` and is still
refused. `max_turns` no longer excludes a driver. It is forwarded only to drivers that enforce
it, and the Brain omits it for clients that advertise `optional_max_turns`. The gateway
(tamma-brain#45) must deploy before the Brain (tamma#762).

The Orchestrator's rules decide a call held outside the allowlist (a held call). Review
rounds 1 to 6 hardened the gate. Then the approval design was settled:
- A clear allow is answered at once. Its record goes to `held-decisions.journal` (no fsync)
  and is committed afterwards by the `tamma-held-record` writer. At start, journaled records
  are rebuilt.
- Refusals and asks are committed before they are answered.
- 100 ms is a measured target. A miss writes `DECISION.TARGET.MISSED` and a WARN log, and
  never changes the outcome.
- A failed write stops automatic approvals. A later call the rules would allow is asked of
  the person, and the run's Orchestrator thread gets one `approvals.storage_failed` note.

The branch first refused those calls instead of asking. Asking was kept, as a shepherd ruling
that follows the supervisor-approved design ("a failed write stops auto-approvals"): asking
stops them, and the design does not say refuse. The branch also lacked a test for the WARN log
and for a target miss on the refusal path. Twelve mutations across the four design points were
all killed.

Three latency tests still asserted the 100 ms target as a limit:
- `driver_to_decision_on_15k_file_repo…`
- the realistic-repo p99 test
- tamma-workflows' rules-decision p99 test

The 15k test failed at 108 ms on a machine at load ~65. Following a shepherd ruling, all three
now print each decision against the 100 ms target and assert only a 2 s regression bound.

## What we learned

- The deadline-as-switch design (turn an allow into an ask or a deny past 100 ms) made
  outcomes depend on disk speed. Windows CI needed a 500 ms budget for the same tests. Measuring
  the rules' own time, with no write inside it, removed both problems.
- Two durable commits per automatic decision (a provisional marker, then proceed) cost about
  30 to 60 ms each on Windows (FlushFileBuffers). Moving the record off the answer path
  removed them from the caller entirely.
- The Orchestrator notice for storage trouble came only from the writer, so a run whose own
  record never failed was never told. The first call of each run now notes it.
- A textual merge of `act-sites.v1.json` went through cleanly but dropped a site main had
  added (`status_fix_stale.rs`). Regenerate it with `ACT_SITES_BLESS=1` after every merge,
  never trust the merged file.
- A wall-clock bound cannot catch an O(n²) blowup inside the gate's file-tree walk. The walk
  checks its deadline every 64 entries and stops at a 15 ms cap (`GATE_WALK_CAP`), so such a
  mutant ends as `OverBudget`: the call fails closed (asked or refused), not slow. The 2 s bound
  catches only work outside that cap, or a mutant that also removes the deadline check.
- Review round (shepherd rulings on the Sonnet review): "written before answered" holds for every
  denial, including cancels, expiries and inactive runs, not only rules refusals. A record that can
  never be written is parked after 20 attempts (about 5 s), named to the Orchestrator, and never
  re-queued; after a park, only a separate probe write ends the trouble. Claude allowlists match
  exact tool names: category widening let `Edit` allow `Write`. Pruning `held_tool_decisions` is
  follow-up #930.
- The act-sites check counts a site's line text: rewriting a listed gap's line (wrapping
  `append` in a closure) makes it a new site. A new or changed site gets a real event
  (`ACT.STATE.WRITTEN` for held-decision file appends, `DECISION.HELD.DENIED` for terminal
  denial rows), never a new gap (shepherd ruling).
- An act's payload keeps only the fields its type lists (`act_events.rs`); any other field is
  stored under `dropped`. A new field (here `file` on `ACT.STATE.WRITTEN`) has to be added to
  that list, or a test matching on it sees no events.
- `fs.write` is level 25 in the action matrix, above `act_own`'s `COALESCE_MAX_LEVEL` (3), so
  only `fold: true` folds its acts. An earlier note here called a mutant flipping `fold` for
  failures equivalent; it was wrong (shepherd ruling). It survived because `act_own::collect()`
  gives every act level 1, which folds by level. Tests that count folded acts use
  `collect_with_levels` with the matrix's real levels.
- The bounded-recovery test assumed a clear allow holds the writer lock; since point (a) it
  does not. On a slow worker it recovered the journaled allow and failed on timing alone. It now
  holds the writer with a refusal, which is committed before it is answered, and is named for
  what it checks: the denial arrives within its wall time while the writer is held.
- `provisional` was never written by any released version (migration 20 is new in this PR), so
  it was removed from migration 20's CHECK in place, with its unreachable handling.
- A park is cut back to its length before the write when the write fails part-way, as a
  journal append is. On Windows an append-only handle cannot `set_len`, so the park file opens
  for write and seeks to the end.
- The desktop composer test failed once on a Windows runner that was about 7× slow across the
  whole job (pnpm install 2.4×, a registry-only test 6×, the lib suite 61.7 s against 8.7 s).
  Nothing on the chat path waited longer: the test gave the whole chat 10 s of wall clock. It
  now waits for the chat itself to end, which the turn's own waits bound, and reports whether
  its poll acted first.
- Windows failed two note tests that Linux and macOS passed: the writer flips the trouble flag,
  then stores its Orchestrator notes, and the tests counted notes right after seeing the flag.
  Windows' scheduling lost that race. The product order is right (approvals stop before a
  note's own write, which may be the one failing). The tests now wait for the note itself.
  A test-fixture delay before each note reproduces the race on every OS: the old one-shot
  count fails with it on macOS.
- Owner rule: never hard-code what can be a flow. `role_denial_reason` had an arm for
  `git.push.force`, `pr.merge`, `git.merge.remote` and `linear.delete`, none of them a matrix
  action id, so it could never fire; it is deleted, as are `config.`, `git.status`, `git.diff`,
  `git.log` and `git.read.`, also not matrix ids. Reading the role rule from the role catalog was
  not cheap: the brain's role names (`repairer`, `sre`, `dba`, ...) are not catalog ids, the
  catalog would newly refuse writes to researcher, tech-writer and security, and it resolves
  layered config on the 100 ms path. So Planner/Reviewer/Orchestrator keep a documented
  fail-closed floor, and #945 (matrix role column) replaces it (supervisor ruling, relayed by
  the shepherd). A test checks every id and prefix the floor names is a matrix action.
- CI (Linux) failed `a_park_retried_after_a_failed_fsync_writes_its_line_once` with 2 failed
  park acts, not 1. It was not a double write: the byte check before it passed. The act sink is
  process-wide, `cargo test` runs a crate's tests as threads of one process, and every temp
  folder's path shows as the same redacted text, so the unlocked torn-park test's failed park
  landed in the count. Locally 199/200 runs of the old tests failed under `cargo test`, and
  nextest (a process per test) never shows it. Tests now collect by the act's key (the
  file's real path) with `act_own::collect_where`, and interleave another recorder's acts.
  Loop a sink-counting test with `cargo test`, not nextest.
- The tracked-15k pinned-check test asserted `decisionMs <= 100` and failed on a Windows runner
  at 153 ms. The work is bounded, not repo-sized past the budget: the clean-by-content check
  stops at the gate deadline (100 ms less 35 ms headroom) and the call fails closed
  (`shell.run.local`). The extra 53 ms is git teardown and the rules on a loaded runner.
  The driver test now only reports against the 100 ms target. Asserting its outcome instead
  races the machine too (a fast machine verifies 15k files inside the budget and allows, a
  slow one fails closed), so both sides are proven with the deadline given: an expired
  deadline fails closed (`shell.run.local`), a 60 s one keeps `test.run` (shepherd ruling).
  A test that asserts what a deadline does gives it the deadline; it never races one.
- On Windows the deadline test got `None` for a generic `shell` (`ToolSet::Codex`) call: a
  generic Windows shell is never split into parts (`posix_shell`), so the call is out of
  bounds and asks a person before any gate. That is stricter than `shell.run.local`, not a
  gap. The gate test runs through `Bash` (POSIX on every OS) and checks the Windows
  generic-shell `None` separately. A shell test meant for every OS uses `Bash`.
- A `#[cfg(feature = ...)]` attribute belongs to the item right after it: inserting a new
  function between an attribute and its function moves the gate. `cargo check -p <crate>`
  without the feature catches it; clippy over the crate's tests does not, since the crate's
  dev-dependency on itself turns the feature on.

## Keep doing

- Write the failing test for each design point first, then mutate the line it guards. The
  test for "asked instead" was written against the refusal and failed for that reason.

## Stop doing

- `let _ =` on a denial's write. A best-effort write that fails silently loses the record the
  approval design promises; log it and stop automatic approvals.

- Picking ask or refuse for a fail-closed path without a recorded ruling. Check the
  approval design, and name its point in the test.
