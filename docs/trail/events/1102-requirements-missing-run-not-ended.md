---
schema: 1
kind: pr
pr: 1102
title: A requirements run missing from the server's lists is not ended
date: 2026-12-23
session: e6a2cabc-2d51-4163-90f3-192f3cddb3d9
agent: claude-code
---

## What happened
On restart, a requirements run waiting for the person that was missing from both of the server's open-run lists (the device's and its own thread's) was moved to local recovery: its server run and its question were dropped. The gateway leaves out a run it cannot read (tamma-brain #115), so a live run could lose its place. Now the run itself is asked (`/workflows/events`, read until a read brings nothing new). Finished there: local recovery. A token the cell no longer accepts (`invalid_run_token`): local recovery, saying so. `unknown_instance`: asked again, counted only when spaced apart and kept across restarts, and only after enough tries does it continue here (the cell says it for any run it failed to load). Asked with another account or computer (`forbidden`, `cell_pool_mismatch`): kept, and the person is told to sign in with the right one. Out of reach, or any other failure: kept, and said on the run until the server is reached again. A generic `not_found` is never an ending. The runs are asked a few at once, so a slow cell does not hold up the start. The live path counts the same way: an answer or step that meets `unknown_instance` keeps its call (it used to halt onto local recovery at once), and the periodic backoff sweep asks again about due runs while Tamma keeps running. Dev runs had the same one-shot (a single `unknown_instance` started the run again on a fresh server run); they now count the same spaced tries, kept in the run's facts, before that restart.

## What we learned
A list of open things is not a list of everything open. Absence from a bounded or filtered list proves nothing; ask the item itself before ending it. And one "not found" from a cell is not proof either: the cell may say it for a load that failed, so count spaced tries before acting on it.

## Keep doing
Test every answer the server can give in one table against the same seeded run, and keep the "really ended" case so the old recovery is still covered. A status the code writes about asking is the code's to clear: mark which texts are its own, and never replace a status someone else wrote.
