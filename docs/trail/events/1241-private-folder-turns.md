---
schema: 1
kind: pr
pr: 1241
title: The visual check's planner and fix sizing run in a private folder of their own
date: 2026-12-24
session: dc679a80-3f80-4dec-8e37-0e061eab297e
agent: claude-code
---

## What happened
This PR gives these turns a private folder. The visual check's planner and fix sizing name no
folder. They now set `private_folder` on the turn, and the hub gives each attempt an empty folder
under Tamma's own folder, with a temp folder inside, for the driver and the sandbox only. It is
removed when the attempt ends, and the daemon clears leftovers at its next start. The turns run
with Tamma's own settings and keep no session. The approval rules still see a turn with no folder,
so what asks today still asks.

With `TAMMA_SANDBOX_WRITE_ROOTS` set, both turns used to be refused on every system. On macOS they
now run, confined (part of issue #1231). Linux and Windows refuse them as before.

It is the small part of PR #1108, split out so it could ship first. The approval judge and chats
outside Git are not in it.

## What we learned
- Claude Code's own behaviour can be tested with no sign-in and no real account: start the real
  program through the hub with a stand-in model API on localhost and throwaway account folders.
  The stand-in asks for the exact calls, so the result does not depend on what a model decides.
- The Agent SDK bridge is not shipped with the app: a person builds it. A new `start` field makes
  an older bridge refuse the turn, so the refusal has to say what to update.
- `cargo test`'s binaries with `harness = false` stop at the first failure. To see which cases a
  change breaks, run each by name.

## Keep doing
- Keep the folder a driver starts in apart from the folder the approval rules judge by.
- Compare a turn's asks with and without a new flag at every dial, not only one dial.

## Stop doing
- Growing one PR until its smallest useful part cannot ship alone.

## Open
- The approval judge with write roots set, and the rest of issue #1231: PR #1108.
- A turn with write roots on Linux: TAM-144.
