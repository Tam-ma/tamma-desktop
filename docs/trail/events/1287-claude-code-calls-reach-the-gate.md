---
schema: 1
kind: pr
pr: 1287
title: Tamma's gate judges every Claude Code tool call, and unsaved work stays
date: 2026-12-25
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Every Claude Code turn now starts with settings of Tamma's own that send each tool call to Tamma's
gate. A person's deny rules still count. Their Claude Code hooks don't run in Tamma. The start is
checked first: Tamma needs Claude Code 2.1.273 or newer, and an account whose Claude Code can't be
asked is set aside with its reason until the tool changes or the person checks it again in the app.
A file named with `@` outside the project asks. A call that ran without a question stops the turn.
A question to the person, a secret card included, waits for the person and doesn't use up the
turn's time.

Below automation level 80, Tamma doesn't remove a working copy with unsaved work by itself. Storage
doesn't clear one either: it names the folder and the next step. The clean copy of a run that ended
without finishing can be cleared by the person, and its branch stays. A coding step that no account
can run waits for the person instead of ending the run.

## What we learned
- Claude Code reads deny rules, then ask rules, then allow rules. An ask rule for everything keeps
  the person's deny rules working.
- A tool can refuse a call by itself, before it asks. That result has no question either, so tell
  it apart from a call that ran before stopping the turn.
- Added servers write their own result text. Only the tool's own mark says who refused, not the
  words.
- A reason to set an account aside needs a rule for what lifts it. A later, weaker reason must not
  replace it, and only the person's own check in the app may lift it early.
- The crate-selection test compares every path named in a test with its list. A new test that writes
  a file with such a name needs a line there, also when the file is in a temporary folder.
- `test-select-crates.py` lists extra paths when `node_modules` exists. Run it on a clean checkout.
- "The run is over" and "nothing would be lost" are two questions. A folder may go only when both
  are answered.

## Keep doing
- Check with the real tool, in a throwaway home, that calls reach the gate. A stand-in only shows
  what we believed about it.
- Run a script's check for its exit code, and report the code.
