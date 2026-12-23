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
On restart, a requirements run waiting for the person that was missing from both of the server's open-run lists (the device's and its own thread's) was moved to local recovery: its server run and its question were dropped. The gateway leaves out a run it cannot read (tamma-brain #115), so a live run could lose its place. Now the run itself is asked (`/workflows/events`): it goes to local recovery only when the server says it finished or no longer knows it. When the server cannot be asked, the run is kept as it is.

## What we learned
A list of open things is not a list of everything open. Absence from a bounded or filtered list proves nothing; ask the item itself before ending it.

## Keep doing
Test the three answers (ended, live, cannot tell) in one table against the same seeded run, and keep the "really ended" case so the old recovery is still covered.
