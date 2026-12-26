<!-- agent-trail:begin (written by `trail init --agent`; edit outside the markers) -->

## The agent trail

**MANDATORY — BEFORE CHANGING ANYTHING:** Run `trail recall "<words about your task>"` at the
start of every session, and run it again whenever your work moves into a new area. Do not edit
files or propose changes before checking the trail's lessons.

This repository keeps what coding-agent sessions learned in its trail (`.trail.toml`,
https://github.com/Hamza-Labs-Core/agent-trail). Don't read `docs/trail/current.md` whole (on a large trail that costs tens
of thousands of tokens); query it with `trail recall` instead:

```bash
trail recall                                  # what the lessons cover
trail recall "<a few words about the task>"   # the lessons that bear on it, best first
trail recall --all "<words>"                  # every event, not only the summary
```

It ranks the newest snapshot's lessons and the events since it, and prints only the best
matches with their citations (`#634` is `docs/trail/events/0634-*.md`). Run it on a
branch that's up to date with `origin/main`, and try a second phrasing: it matches words,
not meaning.

**For each pull request you merge, write its event** in that pull request, before it merges:
`docs/trail/events/NNNN-slug.md`, named for the PR's number (zero-padded). Write what only this
session knows, not what the diff shows:

```markdown
---
schema: 1
kind: pr                # pr | incident | decision | correction | release | migration
pr: 634
title: One line on what changed
date: 2026-11-04
session: <this session's id>
agent: <the agent: claude-code, codex, cursor, ...>
---

## What happened
The change, the root cause, the numbers (required).

## What we learned
The gotcha, the wrong first guess and why, what a tool or the code really does.

## Keep doing
## Stop doing
## Open
What is left, with its issue number.
```

Leave out a section with nothing in it. Something learned after the merge goes in a second
event (`NNNN-after-merge.md`) in a trail-only pull request; work with no pull request is named
`iNNNN-slug.md` (an issue) or `dYYYYMMDD-slug.md` (a day). Events are
append-only: a later fix is a `kind: correction` event with `corrects:`. Use real PR, issue and
sha numbers only; never write secrets; state decisions neutrally, without quoting anyone.

**Check before you push:** `trail check`. **Before you finish:** `trail remind` lists merged
pull requests with no event and tags with no snapshot.

**After a `vX.Y.Z` tag**, a session builds its snapshot:
`trail skeleton --tag vX.Y.Z > docs/trail/snapshots/vX.Y.Z.md`. Fold each new
event the skeleton lists into Keep doing, Stop doing, What we learned and Open, citing it
(`#634`, `i649`, `d20261104-slug`; `issue #649` names an issue without
citing it); leave `Missing events` and `Index` as printed; copy it to `docs/trail/current.md`; run
`trail check`; merge it as a trail-only pull request.

**Keep the snapshot compressed.** Its four lesson sections must fit `snapshots.budget`
(default 40000 characters); `trail check` fails while the newest snapshot is over it, and
`trail size <file>` shows each section. To compress, aim for about three quarters of the
budget:
- start with the groups `trail dupes <file>` prints and merge them;
- merge items that say the same thing, keeping a citation or two;
- generalize several specific items into the rule and its best example;
- cut each item to one or two concrete sentences;
- drop what a newer event made untrue and Open items that are done.

The events keep everything, so a dropped lesson is still found by `trail recall --all`. Work
one section at a time: `trail section <file> "<name>" > part.md`, rewrite `part.md`, then
`trail section <file> "<name>" --set part.md`. If you can run subagents, give each one a
section (or a chunk of a large one, or a batch of about 30 events for a rebuild), and give
each a character target and its own output file.

`trail` is the agent-trail CLI: `uv tool install git+https://github.com/Hamza-Labs-Core/agent-trail@v0` (or
`uvx --from git+https://github.com/Hamza-Labs-Core/agent-trail@v0 trail ...`). If `trail recall` is an unknown
command, the installed copy is too old: `uv tool install --force git+https://github.com/Hamza-Labs-Core/agent-trail@v0`.

<!-- agent-trail:end -->

## Benchmark rules

Before any benchmark work (running, judging, adding tasks, reporting results), read
`docs/trail/events/d20261216-benchmark-rules.md`. It holds the owner's rules: levels, gated
runs, UI runs only for Tamma, the task types, the 5-test suite and the model sweep.

## Flows

Before designing, changing or documenting a flow, or how Desktop shows one, read
`docs/guides/flows.md` in [Tam-ma/tamma](https://github.com/Tam-ma/tamma/blob/main/docs/guides/flows.md).
Run views that draw a flow follow it: one level per map, and a sub-flow is one box.
