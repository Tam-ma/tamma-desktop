---
schema: 1
kind: pr
pr: 854
title: Turn on agent-trail 0.4.0 for every agent
date: 2026-12-17
session: 60092e73-420a-478e-bbe4-c9038566aa89
agent: claude-code
---

## What happened

Turned on agent-trail v0.4.0 here for Claude Code, Codex, Cursor, Gemini CLI and Antigravity
(`trail init --agent …`), plus `AGENTS.md` instructions for agents with no hooks (OpenCode,
Kimi, z.ai). `.trail.toml` gained a `[hooks]` section with `require_recall = true`.

## What we learned

- With `require_recall` on, an agent's edits and writing shell commands are refused until it
  runs `trail recall "<words about the task>"` in the session. Run it first, with words about
  the task, and again when the work moves to a new area.
- The Claude Code plugin is pulled from agent-trail's `v0` tag and runs its own bundled copy.
  Codex, Cursor, Gemini and Antigravity hooks call `trail` from the PATH, so each machine
  needs `trail` 0.4.0 or later installed, or those hooks do not enforce anything.
- A hook that fails allows the edit and shows a one-time notice; it is a guard against
  forgetting, not a security boundary.
- `snapshots.after_tag = "v0.1.65"`, so the first snapshot is due at the first tag after v0.1.65.
