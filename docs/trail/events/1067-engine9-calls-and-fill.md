---
schema: 1
kind: pr
pr: 1067
title: Engine 9 calls_and_fill (local template fill, after_calls, local waits)
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Implemented Engine 9 (`calls_and_fill`) client-side support on Desktop against the pinned `tamma-brain@df302fe0` contract: advertised `calls_and_fill` in v2 start capabilities, added local template filling (`crates/tamma-brain-client/src/fill.rs`) for `brief_fill`, `tracker_action.params` `{"fill": ...}`, and `question_fill` / `questions_from` waits, executed trailing `after_calls` with per-call `calls` receipts, enforced fail-closed local persistence for `answer_stays_local`, validated outbound `calls` and `respond_human` `reason_code` invariants before network I/O, formatted `undo_failed` escalations plainly, and blessed `docs/spec/act-sites.v1.json` for the second `exec.execute(&ctx, call)` dispatch in `driver.rs execute_step`.

## What we learned
- `for_each` + `after_calls`, triage + `after_calls` (where the triage receipt sanitizer strips `calls`), and oversized `exact_calls` lists (> `MAX_EXACT_CALLS`, which would shift the trailing boundary if truncated) must all be rejected upfront before running any call.
- Filled wait questions and merged `questions_from` notes must be length-checked against the actual display limits before prompting the user, returning `fill_too_long` rather than silently truncating an approval or question.
- `answer_stays_local` persistence must fail closed before sending the `respond_human` acknowledgement so local answers are never dropped while Brain advances.
- Outbound `respond_human` error responses carrying `reason_code` must keep `choice`/`answer`/`approval` mutually exclusive.

## Keep doing
- Run `cargo test -p tamma-store --test act_sites` locally before pushing any PR that adds a new `execute` or filesystem/process site so `docs/spec/act-sites.v1.json` is blessed on the first push.
- Validate display-level text bounds on filled waits before showing cards to the person.
