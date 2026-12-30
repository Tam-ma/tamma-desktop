---
schema: 1
kind: pr
pr: 1369
title: Check managed Codex web_search overrides on strict non-web steps
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Extended `codex_refuse::check_with_web_gate` to refuse machine-managed `managed_config.toml` setting `web_search` outside `"disabled"` (and macOS managed preferences plists) when `strict_no_web` is set, while only logging a warning for existing flows. Wired `strict_no_web` from `TurnRequest::require_builtin_web_disabled` in `codex.rs`, updated the `OLDEST`/`NEWEST` review-checklist comment, and added unit tests covering managed vs. user config and `thread_params_with_disabled_mcp`.
