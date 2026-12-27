---
schema: 1
kind: pr
pr: 1327
title: Update tutorial, user guide, and prompt notices for Release 1 limits
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Updated the automation tutorial strings (`catalog.en.ts`, `catalog.ar.ts`), user guide (`autonomy-and-approvals.md`, `getting-started.md`), and `README.md` so they accurately describe Release 1 behavior:
- Non-asking tools (OpenCode, Pi, Cursor, Gemini CLI) are not sandboxed by Tamma yet and are refused for read-only requirements and pre-merge checks.
- Local starting-branch merges (`git.merge.base`, level 100, min 100) only apply in local-only repositories with no remote and never after a refusal or an opened pull request.
- Windows project checks ask on the computer before each command while AppContainer confinement is pending.
- Dependency installs scrub environment tokens; token files inside the project folder remain readable to install scripts.

Also added honesty instructions to the requirements prompt (`requirements/stages.rs`) and research prompts (`documents/mod.rs`, `fast_path/investigation.rs`) so steps plainly report when Git history, web lookup, or external sources are unreachable instead of guessing or omitting them.
