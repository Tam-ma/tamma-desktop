---
schema: 1
kind: pr
pr: 919
title: Headless Chrome tests run one at a time under nextest (test group plus an in-test guard)
date: 2026-12-19
session: 5aaa2346-ceba-48a2-aaab-b328c174c8d2
agent: claude-code
---

## What happened
The Windows full-workspace job runs `cargo nextest run --profile ci`. nextest runs every test
in its own process, so the `static Mutex` in `acquire_chrome_test_lock` (visual_verify.rs)
serialised nothing there. The `headless_favicon_wait` tests had no lock at all. Several
headless Chrome instances ran at once on the runner, the likely common cause of the
Windows favicon timing failures. #919 adds the nextest group `headless-chrome`
(max-threads 1). Its filter is `binary(/^headless_/) | test(/^headless_/)`, and it sits in
`profile.default`, which `ci` also uses. Nine real-Chrome tests in visual_verify.rs were
renamed to the `headless_` prefix. `show-config test-groups --profile ci` lists 52 tests.
A grep finds 50 tests that start Chrome, all of them in the group. The 2 extra tests are
fast fakes. On macOS, 11 favicon and pipe tests ran back to back in 71.8 s: each started in
the same millisecond the previous one ended.

## What we learned
- nextest (≥0.9.90) sets `NEXTEST_TEST_GROUP` in each test process. A helper that starts
  Chrome can check it against the filter as nextest evaluated it, so the guard needs no
  copy of the filter and no source scan. Removing one test from the filter (by rename) or
  narrowing the filter failed each affected test in 0.03 s with the group name.
- Overrides in `profile.default` apply after the selected profile's own overrides, so
  one copy serves both `default` and `ci`.
- A test group limits concurrency within one nextest invocation. Separate `--partition`
  shards (#915) on separate runners don't share it.

## Keep doing
A new test that starts Chrome goes in a `tests/headless_*.rs` binary or gets a
`headless_` name. It calls `assert_in_chrome_test_group()` (tests/chrome_test_group) before
it starts Chrome.

## Open
`headless_favicon_wait` still has no in-process lock, so its tests run as parallel threads
under plain `cargo test` (the Linux job).
