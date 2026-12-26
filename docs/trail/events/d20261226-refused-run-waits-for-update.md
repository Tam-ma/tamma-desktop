---
schema: 1
kind: decision
title: A run the server refuses for its app version waits for the update
date: 2026-12-26
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
When the server says this version of Tamma is too old, a run no longer fails. It keeps its work,
says that Tamma needs an update, and goes on from the same step once the updated app starts, or
when the person presses Continue. Coding, debugging and requirements runs behave the same.

## What we learned
- Whether an update is needed comes from the kind of refusal, not from the code that comes with it.
- One run with missing stored data must not stop the others from continuing at start.
- An old error text kept on a restarted run hid the next failure: clear it when the run starts anew.
- Continue must start the run itself after the write is stored, and only what had stopped.

## Keep doing
- Test a refusal at the first step and in the middle of a run.
- Test that a second refusal after Continue is said again.
