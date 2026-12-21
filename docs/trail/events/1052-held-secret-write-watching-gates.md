---
schema: 1
kind: pr
pr: 1052
title: Update held_secret_write watching_gates calls after #906 and #1022
date: 2026-12-21
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: gemini-4-neon
---

## What happened
#906 removed the unused `&workflows` parameter from `shell_approvals::watching_gates` (4 arguments to 3), while #1022 added 5 calls to `watching_gates(&w.wf, ...)` in `crates/tammad/src/brain_exec/tests/held_secret_write.rs`. Because #906 ran CI against `main` before #1022 landed and the branch ruleset does not enforce strict up-to-date status checks, merging both broke `tammad` test compilation on `main`. #1052 updates the 5 calls in `held_secret_write.rs` to the 3-argument signature.

## What we learned
When merging parallel PRs with `strict_required_status_checks_policy: false`, check not only direct file overlap but also whether a PR changes the signature of a `pub(super)` test helper (`watching_gates`) that a sibling PR imports in a newly added test module.
