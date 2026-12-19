---
schema: 1
kind: pr
pr: 843
title: Add the agent trail and record the benchmark rules for every agent
date: 2026-12-16
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

Set up the agent trail in this repository: `.trail.toml` with `missing_after` set to the latest PR number so older PRs are not listed as missing events, `docs/trail/`, the Claude Code plugin in `.claude/settings.json`, the Codex hooks in `.codex/hooks.json`, the `AGENTS.md` block (read by Codex, Gemini/Antigravity, OpenCode and z.ai) and a pointer in `CLAUDE.md`. The same change added the decision event `d20261216-benchmark-rules` with the benchmark rules: every run goes through test-platform, levels, gated runs one at a time with a 30-minute cap, UI runs only for Tamma, the task types (UI, threading, real-time, complex and vague asks), the 5-test suite and the model sweep, and which agent does which work. The same event also went into the tamma and test-platform repositories (test-platform PR #49). 8 files, 280 lines added, `trail check` passed.

## What we learned

The rules had been kept in one agent's private memory under one login, so sessions on other logins and other providers lost them. Rules every agent must follow belong in the repository, where `CLAUDE.md` and `AGENTS.md` point to them.
