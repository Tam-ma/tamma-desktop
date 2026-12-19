---
schema: 1
tag: v0.1.66
up_to_commit: ee90f1664
built_from: full
---

# Trail snapshot: v0.1.66

## Keep doing

- Run `trail recall "<words about the task>"` first in every session and again when the work moves to a new area. With `require_recall` on, edits and writing shell commands are refused until it has run. (#854)
- Put rules every agent must follow in the repository (this trail, `AGENTS.md`), not in one agent's private memory, which is per login and per provider. Before benchmark work, read `d20261216-benchmark-rules`. (d20261216-benchmark-rules)
- Run benchmarks as gated, one-at-a-time runs through test-platform: clear a level before starting the next, stop at the first run that misses (not passed, not faster than plain Claude Code, or numbers that disagree), cap a run at 30 minutes, use the UI driver for Tamma, and judge code quality and requirement-following, not only time. (d20261216-benchmark-rules)
- For a layout jump near the tail of a thread, compare frames where the preceding row is visible. In a component test hold the status response pending and assert the original disclosure is still mounted, since an immediately resolved mock hides the intermediate collapse. (#869)
- Test layout through the ancestors of the elements, not DOM order alone: a form can come after its heading in the DOM and still cover it. Inspect a partly visible card with the agent dock open. (#870)
- In a dock test, locate the content inside its log and don't rely on the open attribute alone. (#871)
- Give a delegated turn the same workflow and project ownership as the tool approval projection, keep its cursor across step changes, show active tool names without arguments, and measure the wait for visible output. (#872)
- Keep check IDs in the structured data that completion decisions use, and convert them to plain names only in generated text. (#873)

## Stop doing

- Don't keep shared rules or plans only in one agent's memory or a compaction summary. A summary can drop a plan started days earlier, so search thread history and the trail before saying a plan does not exist. (d20261216-benchmark-rules)
- Don't run CLI-driver benchmarks for Tamma or judge mainly on time. Those were the wrong kind of benchmark and ran for several days under other logins. (d20261216-benchmark-rules)
- Don't treat a symptom as the cause: the Jump to latest bar flashing at its 48 px threshold was only the symptom of a review being detached by an empty approvals array published again in `OrcThread`. Derive each scalar input so a redundant read does not happen. (#869)
- Don't convert check identifiers in text a person typed, or where a missing request can look like an identifier. (#873)

## What we learned

- The trail is on for every agent (Claude Code, Codex, Cursor, Gemini CLI, Antigravity, plus `AGENTS.md` for OpenCode, Kimi and z.ai). Codex, Cursor, Gemini and Antigravity hooks call `trail` from the PATH, so each machine needs trail 0.4.0 or later or they enforce nothing. A hook that fails allows the edit and shows a one-time notice, so it guards against forgetting and is not a security boundary. `snapshots.after_tag` is `v0.1.65`, so the first snapshot is for v0.1.66. (#854)
- The benchmark measures Tamma Desktop by setup: local, Lite and full, each with Jev off and on (setups 1 to 9) against plain Claude Code with Opus (setup 0). Setup 1 must beat setup 0 on time and correctness, and a run that loses is a bug in the app or the kit. "Passed" means the acceptance criteria are met and never includes speed. Tasks are UI, threading, real-time, complex and vague asks. Do not cut process steps such as requirements and review just to beat Claude Code's time. Describe a task by what it does, not its code name. (d20261216-benchmark-rules)
- The model sweep runs every top model 3 times per test in its original harness, installs a missing harness instead of skipping it, runs locally, and records the harness version per run. Delegated work goes by role: coding to Gemini Neon 4, UI work and review to Astra, review, research and low-end work also to OpenCode and z.ai. (d20261216-benchmark-rules)
- A merge heading moved between y=429 and y=479 for 29 consecutive frame transitions in a room booking UI run because an empty approvals array detached an already loaded review: the virtual stream rebuilt its row wrappers and the review effect cleared its history while requesting the same version. A real refresh keeps the previous history visible. (#869)
- A sticky clarification footer holding three answer fields, the acknowledgement and the actions covered the decision heading and badges before any answer was filled in. Keeping it in normal flow fixed it, while an ordinary short review action bar still needs its sticky positioning. (#870)
- The reviewer tab showed an open disclosure with only its heading because the message log and the review each took half the remaining height even with no messages. (#871)
- The Implement tab was blank because the dock asked for the implement turn while a coding or debug turn could be doing the work, and it used only text deltas. A step change does not necessarily start a new turn, and incomplete structured text can have bytes and still show nothing. (#872)
- The automatic fix message named `ask_completed`, and a second path put check IDs in completion summaries for accepted and skipped work. The notice is stored as prose, so translating it when projecting `run.fixing` events also fixes historical conversations. (#873)

## Open

- The 5-test suite does not exist yet. As of 2026-12-16 the platform served only the 8 older kit tasks (test-platform PR 48). (d20261216-benchmark-rules)
- The benchmark kit is a plain folder outside git, so its changes have no history. (d20261216-benchmark-rules)

## Missing events

None.

## Index

| Event | Date | Kind | Title |
| --- | --- | --- | --- |
| d20261216-benchmark-rules | 2026-12-16 | decision | Rules for the agent benchmark (levels, task types, model sweep, how runs are done) |
| 0854-agent-trail-0-4-0 | 2026-12-17 | pr | Turn on agent-trail 0.4.0 for every agent |
| 0869-review-row-jump | 2026-12-18 | pr | Keep the conversation review mounted through approvals polls |
| 0870-clarification-heading | 2026-12-18 | pr | Keep the clarification questionnaire below the decision heading |
| 0871-dock-review | 2026-12-18 | pr | Give the expanded dock review room to show its body |
| 0872-developer-progress | 2026-12-18 | pr | Follow the delegated turn in the developer dock |
| 0873-plain-check-labels | 2026-12-18 | pr | Name checks plainly in automatic messages and run cards |

