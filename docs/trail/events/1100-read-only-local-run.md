---
schema: 1
kind: pr
pr: 1100
title: An unlisted program just asks; everyday runs never do
date: 2026-12-23
session: 1727747e-b904-47ba-ab4f-299dcb8578fe
agent: claude
---

## What happened
- The Orchestrator's model maps calls the rules could not read. For a program the command map does not list (`flyctl deploy`, `acme-cloud push --all`), its list could name `shell.run.local` or a plain read, and the engine ran it within the dial, in read-only and editing steps alike.
- The router now sends a shell call that runs an unlisted program (as a part, inside `eval`/`case`/`xargs`, or behind a launcher) to the person as always-ask, with no model call. In a workflow step that is the Orchestrator's hold, asked in the main chat, never a card in the agent's chat.
- The person's answer is kept for the command as written: the memory key pins the unlisted program's words, so a yes to `acme-cloud status` never runs `acme-cloud push --all`. The shell half of Layer 3 (the model's remembered reads of an unlisted program) could no longer be reached and was removed; the MCP half stays.
- The judge holds every program run the model names in a shell call, and every local run but `test.run` for another tool.
- Runner forms joined the command map (`yarn/pnpm/bun dev`, `vite`, `vitest`, `jest`, `python -m http.server`, `dotnet run|test|build`, `./gradlew`, `swift`, `xcodebuild`, `docker compose up`, `uvicorn`, `flask run`, `rails s`, `wrangler/vercel/netlify dev`, `heroku local`), and the matcher reads launchers that never download (`npx --no`, `pnpm exec`, `yarn exec`) and output-only flags before a subcommand (`cargo -q test`, `pnpm -s dev`). A route table checks that about 45 everyday commands run at the default dial with no question and no model call.
- The SaaS's shell reader runs the same router, so its `read` now gives an unlisted program `routing_kind: always_ask` (it was `unclear`). `judge_prompt` answers `not_unclear` and `judge_reply` answers `escalated`. The wire shape is unchanged; the SaaS sees it when it re-pins the reader past 0.1.70.

## What we learned
- A run action with no targets is the model vouching for the program. The judge only classes paths and hosts, so the program has to come from the rules.
- Adding a form to a program with no subcommand (`firebase emulators:start` as a positional) turns every other use of it (`firebase deploy`) from ACTION.MISSING (always asks) into `map.*` at 85, which a high dial runs. Such forms wait for that program's remote subcommands to be classed (the cloud CLI PR).
- `npx CMD` may download a package and run it. Peeling it made `npx evil-pkg` drop from 101 to 85; only launchers that never download are peeled.
- A command the engine cannot parse alone (`frobnicate a >&2 <&0` once quotes are dropped) still names its program, so check the program word by itself as well.
- The shell reader (`tamma-shell-reader`) runs the desktop's router and judge, so a routing change also changes its `serve` tests and the SaaS's contract. Run its tests with every router change.

## Keep doing
- Write the route test through the real router with a fake judge first, and give each case a run of its own (a registry holds only so many live turns).
- Before listing a new program, probe its other subcommands against the old map, and run the hook-command tests whenever the matcher's wrappers change.
