---
schema: 1
kind: pr
pr: 873
title: Name checks plainly in automatic messages and run cards
date: 2026-12-18
session: 01a28979-4a72-7ba0-87e1-93504deee37f
agent: codex
---

## What happened

In u41f at 13:15.88 the automatic fix message named ask_completed. A second
path inserted check IDs in completion summaries for accepted and skipped work.
The expanded coding and debugging checklists also displayed raw identifiers.

## What we learned

The notice is stored as prose. Translating it when projecting run.fixing events
also fixes historical conversations. Limit the conversion to generated text
because a person can type an identifier, and a missing request can itself
look like one. Retain IDs in the structured data used for completion decisions.
