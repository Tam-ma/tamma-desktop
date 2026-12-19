---
schema: 1
kind: pr
pr: 789
title: Show unanswered Orchestrator questions in Waiting on you
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

A project chat question could sit unanswered while the flag showed zero and the
project looked idle. In a GridCalc benchmark the person missed one for 90
seconds. The desktop displayed the message but dropped asks: true from
ORC.MESSAGE.APPENDED. It now counts the question in the status bar, flag,
Reading Room and Decisions pane, marks the project row, and opens the chat with
the reply box focused. 2,924 desktop tests passed. No Rust or protocol change.

## What we learned

The first two attempts tied the question to a workflow or a run wake-up, and
review kept finding gaps: answers without a workflow id, cards released after a
failed wake-up, concurrent runs. The version that held copies the CLI inbox
rule: the latest asks:true message stays open until a later
ORC.MESSAGE.SUBMITTED with the same payload project id. It survives progress,
tool results and interruptions. A released card and an open chat question are
two pending items. Restore counts silently on replay; raise attention only for
questions still open after a live batch.
