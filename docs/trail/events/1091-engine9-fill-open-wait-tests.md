---
schema: 1
kind: pr
pr: 1091
title: "test(brain): engine 9 fills and open waits through the real driver"
date: 2026-12-22
session: 682590bd-61f5-4af2-a482-3cb5476e9dcf
agent: claude
---

## What happened
Added component tests that run made-up flows (contract shapes from tamma-brain `a475184`) through `BrainService` / `RemoteRunDriver` with `DaemonExecutor` against MockBrain. `brief_fill`, `after_calls` (receipt `calls`), filled `file_issue` params, `question_fill` + `questions_from`, `answer_not_shown`, and an open wait that stays open and takes its answer all run completely on a v2 start. Two gaps are ignored with issues: a plain start declares no `calls_and_fill`, which the server refuses with `422 client_update_required` (#1087), and an open wait does not survive a restart (#1088). MockBrain gained scripted waits, start `inputs`, and no expiry for `expires_at_ms: 0`.

## What we learned
- Engine 9 runs on Desktop only in a hand-off (`run_in_context`) start. Every other start is v1 with no capabilities, and Tam-ma/tamma refuses engine 9 flows without `calls_and_fill`.
- The workflow-run start always sends empty `inputs`, so `{input.*}` fills have nothing to read there.
- `BrainService::shutdown` records a waiting run `cancelled` locally but sends no cancel to the server. Pending waits live only in memory, so nothing can answer them after a restart.
- The MockBrain test world is a free seat (Lite). A v2 hand-off start needs a `pro` session plus a second `register_device` to reach the full Brain.
- The server takes start `inputs` only as a string-to-id map of at most 16 entries (`400 bad_request`, `invalid_inputs`). Desktop also sends count and bool values, which the server refuses (#1093). A mock that accepts more than the server does hides that kind of gap.
- Assert messages in these tests print fixed text only, never a request, response, wait card or service error (CodeQL flags them as cleartext logging).
- MockBrain had been closing a wait with `expires_at_ms: 0` on its first event read, which hid the open-wait case.

## Keep doing
- Drive features through `BrainService` plus the daemon executor, not by calling `exec.execute` directly: the capability and restart gaps only show at that level.
- Check the server source at the pinned commit for what it refuses, not just the contract's sample shapes.
