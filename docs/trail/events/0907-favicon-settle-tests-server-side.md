---
schema: 1
kind: pr
pr: 907
title: Settle waits for Chrome's in-flight favicon requests; its tests assert order, not elapsed time
date: 2026-12-19
session: e655f96f-7517-4587-a39d-bdc3a778fd52
agent: claude-code
---

## What happened
#907 makes `wait_for_settle` in `tamma-computer-use` keep waiting past its cap while one of
Chrome's favicon requests is in flight: each request until 5 s after the backend saw it
start, and the whole settle until the cap plus 5 s. Review found two gaps in its tests:
- Nothing in `tamma-computer-use` tested the change deterministically. Replacing the
  in-flight check with `now >= deadline` (mutation A) passed all 8 `headless_favicon_wait`
  tests. Only a visual_verify test caught it.
- `an_icon_request_that_never_finishes_is_waited_for_only_once` allowed 9.5 s against a
  measured 7.0 s, and would fail at 11.7 s. A slow Windows runner had only about 2.8 s of
  headroom before it failed falsely.

The fix:
- The backend got a test-only `with_favicon_wait_limits(per_request, past_settle_cap)`,
  behind the `test-fixtures` feature. Production still uses 5 s for both.
- The test server records a path just before it writes the answer. "The step returned
  before the server answered" is then a count, not a time.
- New click test: a click points the icon at a URL that is answered after 3 s.
- The hung-icon test now uses a 2 s per-request wait and a 60 s total wait, and holds the
  icon for 30 s. A correct navigate returns in about 3.5 s.
- The swap test now uses a 60 s per-request wait and a 2 s total wait. It reads the page's
  own swap count.

Mutation results, each with a fresh "Compiling tamma-computer-use":

| Mutation | Caught by |
|---|---|
| A: settle ignores in-flight favicon requests | the new click test (server answered 0 times); unit test passes |
| B: no per-request age cap, total bound kept | hung-icon test (answered 1 time, after 30 s); unit test |
| C: no total bound | swap test (page made all 20 swaps) |

On the item-3 visual_verify test, Chrome sent the added icon's request 2 to 13 ms after the
first icon (5 runs, load average about 40). The budget is the 1.5 s settle.

## What we learned
- A test that compares elapsed time to a limit is only as wide as the gap between the times
  it passes and fails at. With one 5 s knob, that gap is always one cap, about 5 s. Splitting
  the knob in two (per request, and total past the cap) lets each test stretch the wait it
  does not test past a server hold. The step then either returns before the server answers
  or after it, and nothing in between.
- Counting icon requests at the server does not tell whether a page made N icon swaps.
  Chrome opens at most 6 connections to one host, so held icons queue its later requests.
  Under mutation C the click ran 74 s and the server saw fewer than 20 requests, so a
  server-side count passed the mutation. The page's own counter (`window.swaps`) caught it.
- Record "answered" before writing the response, not after. After the write, a backend that
  had already seen the answer could return before the server thread logged it.

## Keep doing
- Run each mutation with `sleep 1`, `touch`, and a check for "Compiling", then restore and
  `diff` against a saved copy.

## Open
- The `icon_scenario_script` tests still need Chrome to send the scenario's icon request
  inside the 1.5 s settle. visual_verify's late-icon test now reports the gap in its failure
  message, so a failure from that bound can be told apart from one in the wait.
