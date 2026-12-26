---
schema: 1
kind: pr
pr: 1301
title: Private files stay closed to the commands Codex runs
date: 2026-12-26
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Tamma gives Codex a permission profile with the paths its commands may not read: keys, sign-in
folders, browser data, Tamma's own data and `.env` files. The list is made anew before each turn.
Git works with a settings file Tamma writes: name, email and what a commit needs. The oldest Codex
Tamma starts is now 0.161. The texts about level 0 say what Tamma asks about there.

## What we learned
- A list of single files grows with the person's folders until it no longer fits. On macOS one
  pattern per folder does the same work: 267 entries became 34 here.
- What leads to the project must be looked at before names like `.env*` are closed, or a project in
  such a folder closes itself.
- A branch that started before a squash merge conflicts with its own work. Merging with the squashed
  commit as the base (`git merge-tree --merge-base`) leaves only real differences.
- Time limits in tests that hold on a quiet computer fail on a busy one: compare with a measurement
  of the same moment, take the best of three, or count from the last progress.

## Keep doing
- Try the closed list with the real Codex, and time the search on a real home folder.
- Run a failed test once more alone, then find out why it failed before changing it.

## Stop doing
- Keeping the temp folder of a test run under the home folder: paths are shown shortened there.

## Open
- `.env` files of projects outside the home folder are not closed.
- The full fix: Codex runs in Tamma with the person's settings kept.
