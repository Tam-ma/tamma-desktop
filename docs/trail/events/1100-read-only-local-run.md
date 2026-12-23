---
schema: 1
kind: pr
pr: 1100
title: A model's list never makes an unread program a local run
date: 2026-12-23
session: 1727747e-b904-47ba-ab4f-299dcb8578fe
agent: claude
---

## What happened
- The Orchestrator's model maps shell parts the rules could not read. Its list could name `shell.run.local` (40) for a program the command map does not list (`flyctl deploy`), and the engine ran it within the dial, in read-only and editing steps alike. Red tests reproduced this end to end through the router, and in `map_reply`.
- `map_list` now holds from the model any program run only the rules name. That covers command-map execute actions and, in a shell call, any execute action below the rules' level for an unknown program (`shell.run`, read from the matrix), except where a `cd` back to an unknown folder means the rules read every word.
- Fourteen cloud and deploy CLIs now classify as remote actions instead of ACTION.MISSING: deploys and applies as `deploy.production` or `infra.destroy`, and every other form as the new `cloud.cli` (90).

## What we learned
- A named action that carries no targets (execute, where=in) is the model vouching for the program itself. The judge's checks only class paths and hosts, so such an action must come from the rules, never the list.
- The rules' own read-only answer was already closed to unread parts: `scope_kind` needs `shell_stays_in_folder`. A rules-read `node server.js` still runs at the default dial without edit tools (owner's rule: running and testing apps never asks).
- Matrix `Bash(...)` rules are raise-only (≥ 85). A catch-all `Bash(tool:*)` would raise a command-map form of the same tool (`wrangler --version`), so for such a tool, list its remote subcommands instead.

## Keep doing
- Write the end-to-end route test with a fake judge first. It shows what the person sees, not only what `map_reply` returns.
- Read the floor level from the matrix (the shell fallback), never a number in code.
