---
schema: 1
kind: pr
pr: 1283
title: Tamma does not start Codex when it keeps its own settings
date: 2026-12-25
session: dc679a80-3f80-4dec-8e37-0e061eab297e
agent: claude-code
---

## What happened
Tamma does not start Codex yet when Codex has settings of its own that Tamma can't leave out of a
turn. The next model takes the work, and the chat says once which file it is and what kind of
entry. With no other model, the message says what to do. The account is not set aside.
The same goes for a Codex older than 0.150 or newer than 0.180; Tamma installs 0.180.0.

## What we learned
- To read another program's file format safely, read the lexer of the version it pins, and refuse
  what the small reader does not know.
- A skip that borrows another skip's set also borrows its words: the account was listed as a budget
  stop until it got a reason of its own.
- A line added to a model's reply breaks a caller that parses the reply: it travels beside it.

## Keep doing
- Break several unrelated parts at once and check that each one's own test fails: one build.
- Name the file and the kind of entry in a message, never its contents or full path.
- Try the built daemon with the real tool in a throwaway home: it showed when the line appears.

## Stop doing
- Sharing one process pool between account checks and turns.

## Open
- The full fix: Codex runs in Tamma with the person's settings kept.
- "Check setup" shows a Codex outside the versions as ready, and an install doesn't say that it can
  replace a newer Codex.
