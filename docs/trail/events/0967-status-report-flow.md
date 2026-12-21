---
schema: 1
kind: pr
pr: 967
title: Make the status answer's steps callable by a shared local flow
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
The owner ruled that #894's status answer becomes a shared local flow that Local, Lite and Full
all call (#957), reusing its code rather than rewriting it. This change makes its five steps
primitives (`status.*`) a definition can name, under the same `fs.read` action key as before.

It first shipped the definition and moved the callers to it. The owner then ruled that no
definition lives in a product repository, not even as a fallback. Until the app can read
definitions from the store, the switch would leave status questions without an answer, so it was
split in two: the steps here, the switch of the callers later. Status questions still run the
built-in `status-answer`.

Every limit is now a parameter with the old constant as its ceiling: rows per source, loop-backs
to gather, claims per section, characters per claim. The built-in flow uses the ceilings, so
nothing changed for it. A step whose parameters do not parse fails; the ceilings never stand in
for them. A limit past its ceiling or under its floor is refused when the flow loads, by name,
never clamped, and each step checks its limits again before it runs, so a stored run changed after
load fails and reads nothing. The floors are safety only (1 row a source, 1 claim, 1 character):
by the owner's rule, answer quality is the flow's, and the flows repository may hold minimums.

The status steps run once per flow, and a flow that answers a question (`status.classify`) must
set `each_start_runs` on every trigger. Every shared flow, not only those that read the folder,
runs only for a project the person has; an unknown or removed one is skipped as `no_project`.

The stale list names every item `status.fix_stale` will edit or ask about, whatever the claim
limit; the ones it only flags fill the room left, in the order they were gathered, and the rest
are counted.

`workflow.shared.run` replies with each step's counts (`steps`: numbers, flags and short codes,
scrubbed) and the scrubbed deliverable, never a step's raw output. Desktop's repository search
read the old `outputs`, so its "Scan again" and the discovery record now read `steps`.

The overview leaves out status runs by what they are (their graph), not by their id.

The definition format gained the deliverable step, whether a start needs the project's folder,
and the trigger rule `each_start_runs`. Without that rule a shared flow answers a start with the
run already going, which would give one person's question another question's answer.

Steps find each other by what they do, not by step id, and each primitive lists the ones it reads,
so the loader refuses a wrong order. Events carry the flow and the version the run pinned; a run
of the built-in flow leaves the version out.

A link in an answer is never cut by the flow's line length.

The first version also let the live router follow the flow's question length as soon as a
definition was provided. Review took it out: the router would have switched before the rest.

## What we learned
A rule that suits one shared flow (one run per project at a time) can be wrong for the next.
Make it a trigger rule the definition sets, not engine behaviour.

Moving a live path to something another system must provide is two changes: the new way first,
unused, then the switch once the other system delivers.

When a limit becomes a parameter, look at everything it cut: one length for claims and their
links was harmless until a flow could make it short.

A code-only half changes nothing live: look for every place that reads the new definition.

A reply carries counts and a scrubbed deliverable, never a step's raw output. When a reply
changes shape, search for its readers by the caller's name for it (`searchRepositories`), not only
by the op name.

Before asserting something is absent from a reply, assert it was there to leave out: the secret
test's question read no thread notes, so it passed without ever holding the secret.

## Open
- The switch: callers, the old ids' starts, a coded error for a skipped start, the question length
  (every limit read from one place). It waits for the definitions to reach the app.
- `workflow.start` does not check the project the same way (#1005); answers in Arabic (#1006).
- Lite and Full call it by id (TAM-128).
- Whether the status steps keep level 0 for every source is #968.
- The SaaS port, through the supervisor.
