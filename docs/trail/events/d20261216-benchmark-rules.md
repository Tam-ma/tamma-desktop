---
schema: 1
kind: decision
title: Rules for the agent benchmark (levels, task types, model sweep, how runs are done)
date: 2026-12-16
session: 60092e73-420a-478e-bbe4-c9038566aa89
agent: claude-code
---

## What happened

The owner set the rules below for the agent benchmark between 2026-12-03 and 2026-12-16.
They were kept only in one agent's private memory, under one login, so sessions on other
logins and other providers lost them and ran the wrong kind of benchmark (CLI runs on the
old tasks, judged mostly on time) for several days. This event puts them in the repository
in each repository the benchmark touches (tamma, tamma-desktop, test-platform) so every agent (Claude Code, Codex, Gemini/Antigravity, OpenCode, z.ai) reads the same rules.

### The rules

**Where runs live.** Every benchmark run goes through Tam-ma/test-platform: tasks are pulled from
the platform with a checksum (`TASK@VERSION`), and every run's result is imported into it.
Problems found in the platform are fixed from the benchmark side.

**Purpose.** Measure Tamma Desktop in each mode: local (no playbook), Tamma AI Lite and Tamma
AI full, each with Jev off and on (setups 1–9). First, setup 1 (local, Jev off) must beat
plain Claude Code (setup 0) on time and correctness. That proves Tamma's steps add no delay
or bad results. A run that loses to Claude Code is a bug to find and fix in the app or the
kit, not a result to report.

**Definitions.** "Passed" means the result meets the acceptance criteria. Speed is a separate
measure and is never mixed into "passed". The control is called "Claude Code" (plain Claude
Code with Opus); the comparison is Claude Code vs Tamma, not one model vs another.

**Levels, played like a game.** Clear one level before starting the next:
1 local → 2 Lite → 3 full → 4 local + Jev → 5 Lite + Jev → 6 full + Jev → 7–9 Jev with the
abstract context. A level is cleared when every run's numbers agree (timeline, judges and
summary tell the same story, stage times add up), every result meets the request, and Tamma
beats Claude Code on time. Until then: run, find the bug, fix it in place, commit each fix
on its own, rerun.

**Gated runs.** Never a fixed batch. One run at a time; the next starts only if the last one
passed, was faster than Claude Code, and its numbers agree. Stop at the first miss and fix it.
A single run is capped at 30 minutes: stop it, diagnose, fix, rerun.

**UI runs only for Tamma.** Tamma runs use the UI driver (`go-ui-local.sh`, records a video
of the real app), never the CLI driver (`go-cli-local.sh`, `--driver cli`, `run-cli.mjs`).
Plain Claude Code (setup 0) has no app and stays on its own driver.

**What the tasks test.** After overhead bugs are fixed, compare code quality and what is
generated, not only time. Tasks are hard problems: UI, threading, real-time, complex
requirements, vague requirements. Mix tasks where the agent gets a ticket with acceptance
criteria and tasks where it gets only a short or vague ask and only the judge holds the
criteria. Each task shows how a one-shot agent vs Tamma's process changes code quality,
number of bugs, requirement-following and accuracy. Do not cut process steps (requirements,
review) just to beat Claude Code's time. When reporting, describe a task by what it does,
not by its code name.

**The suite and the model sweep.** Build a 5-test suite on Tam-ma/test-platform one test at a time,
checking each has the attributes above before starting the next. Run every top model 3 times
per test (Fable, Opus, Sonnet, GPT Sol, Astra, Gemini Neon, Hydrogen, Kimi, GLM and others
available), each in its own original harness (Claude Code, Codex, Antigravity CLI, Kimi CLI,
z.ai's agent through T3), OpenCode when a model has no harness. Install a missing harness
rather than skip it. Runs are always local on the owner's Mac; record the harness and its
version per run. Then run Tamma the same way.

**Which agent does which work** (for delegated work around the benchmark): coding goes to
Gemini Neon 4; UI work and review to Astra; review, research and low-end work also to
OpenCode and z.ai.

## What we learned

- An agent's private memory is per login and per provider. A rule kept only there is lost when
  the session runs under another login or another agent. Rules that every agent must follow
  belong in the repository (this trail, `AGENTS.md`), not in one agent's memory.
- A compaction summary can drop a plan started many days earlier. Search the thread history
  and the trail before saying a plan doesn't exist.

## Open

- The 5-test suite does not exist yet; the platform serves only the 8 older kit tasks (test-platform PR #48).
- The benchmark kit itself is a plain folder outside git, so its changes have no history.
