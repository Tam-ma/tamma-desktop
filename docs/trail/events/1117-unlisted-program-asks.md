---
schema: 1
kind: pr
pr: 1117
title: An unlisted program asks the person; an installed test tool never does
date: 2026-12-24
session: 1727747e-b904-47ba-ab4f-299dcb8578fe
agent: claude
---

## What happened
- A program the command map does not list goes to the person with no model call. That alone made tests ask in every project whose packages were installed before Tamma saw it: `node_modules/.bin/vitest`, `.venv/bin/pytest` and `vendor/bin/phpunit` are paths, and a dependency's file is never read into an allow.
- Such a path is now read as the program it is named for when it is the installed one: the project's manifest and lockfile declare its package, the installed package lists the program, and the agent did not write or change it. "Did not change it" is every file of the package being older than the run or written inside one of Tamma's own installs, or matching the install pin or the person's own checkout byte for byte.
- An app's own settings (`DATA_FILE="$TMPDIR/v.json"`, `PORT=3197`, `HOST=127.0.0.1`) no longer make a local run ask. The names are command-map data, and they count only in front of a run, test or server of the project.

## What we learned
- "Declared" is not "installed". The first version took a declared name as enough, so a file the agent wrote to `node_modules/.bin/vitest` ran as vitest. Ownership of the bytes needs its own proof.
- One "installed at" time is wrong once a run installs again: it moves past what the agent changed in between, and `pnpm install` leaves such a file alone. Each install keeps its own start and end instead.
- A folder's birth time proves nothing, because the agent can delete and make the folder again. Unix change time cannot be set by a program; Windows' times can, so there the pin and the person's copy are the stronger check.
- An answer kept for one decision (`looked_once`) needs everything the answer depends on in its key. Keyed by path alone, it leaked from the run's context into the scratch folder's.
- Replaying a saved run on the branch and on `main` side by side found what no test did: `git cat-file -t` asked the person because only the model used to clear it.
- A rule for every chat question also binds a question that has no card. After #1109 a reply that is not the first one is refused with "give them the card", and a step's held command has none, so one line from Tamma would have left the step waiting for good. The question is asked again in chat instead.

## Keep doing
- For every guard in a check that allows something, turn it off once and see a test fail.
- Replay a saved run on both sides before calling a rule change done.

## Open
- The Orchestrator rating an unknown program itself: #1178.
