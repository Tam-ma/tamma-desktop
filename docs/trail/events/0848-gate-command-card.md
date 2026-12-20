---
schema: 1
kind: pr
pr: 848
title: Include redacted command on gate payload and decision card
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

`TASK.GATE.OPENED` never carried the command, and `DecisionCard.svelte` had no command block, only a prose summary clamped to three lines. `CardSummary` and `CardText` now carry two forms: `command_shared` (secrets, personal details and local paths redacted, invisible characters escaped, whitespace collapsed, cut to `MAX_GATE_COMMAND_CHARS = 500`) and `command_local` (secrets redacted, local paths kept, cut to `MAX_CARD_COMMAND_CHARS = 4000`). The event gets `command`, `LAWH.DECISION.PUBLISHED` and `task.inbox` get `subject.command`, and `subject.local_command` is stripped from events and non-local inbox reads, alongside `local_summary`. The card shows `decision.command` in a monospace block. 5 commits, 14 files.

## What we learned

Redacting a command is harder than redacting a field. Review rounds extended `tamma_core::redact` to URL userinfo, single- and double-quoted assignments (including `export X=...`), whole quoted `'KEY=...'` arguments, ANSI-C `$'...'` quoting with backslash escapes, and escaped spaces. Argv arrays are redacted element by element before `shlex::try_join`, so a multi-word sensitive `KEY=VALUE` never leaks its trailing words, and shell `-c` scripts are detected and redacted the same way. JSON log lines are decoded before sanitizing, since JSON-escaped backslashes can split an ANSI-C command past the redactor. Confirmed check commands pass through the redactor before they go into card text. Count the truncation ellipsis inside the 500-character limit and derive the command field and the summary prose from one formatted result, so the omitted-character counts agree; the card localizes the notice in English and Arabic.
