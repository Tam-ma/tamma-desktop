---
schema: 1
kind: pr
pr: 1377
title: Wire live driver facts, retry loop, strict validation, and JSON-escaped secret cleaner
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Removed all hardcoded `PreStartInput` and `ShownCard`/`LiveWorkSnapshot` constants from `blocks_v1::driver::BlockDriver`, pulling pre-start facts from `DriverPort::pre_start_input` (unknown fails closed), reading live open points and saved step versions/digests/markdown headings from SQLite, and re-reading live work snapshots after `answer_question` to catch unshown changes (`VoidReask`). Implemented the real retry loop for `StepRetryOrFailedCard` (`StepRetryScheduled` until `max_tries`, then `NeedsFailedStepCard`), included the stage's own `brief` in the assembled AI brief, passed only cleaned stage JSON to `run_task`/`run_look`/`run_record`, refused all validator errors in `init_or_resume_block`, and extended `safety::scan_and_clean` to redact JSON-escaped private values and `\n`-escaped PEM key blocks while preserving clean text byte-for-byte. Added `tests/blocks_v1_piece1_pr8b2.rs`. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

## What we learned
- Scanning only embedded JSON string literals containing `\` (up to 64 nested levels) and replacing only spans whose decoded text triggers redaction preserves clean text byte-for-byte while catching `\uXXXX`, `\"`, `\/`, `\\`, and `\n`-escaped secrets and PEM keys.
- Validating standalone blocks strictly in `init_or_resume_block` catches typos and missing required fields early instead of letting malformed blocks enter execution.
