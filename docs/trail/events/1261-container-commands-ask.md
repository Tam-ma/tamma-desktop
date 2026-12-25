---
schema: 1
kind: pr
pr: 1261
title: Container commands Tamma can't fully read ask the person
date: 2026-12-25
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Tamma now reads a container command's words against a short list of known subcommands and options.
A command it can't read in full is marked `container.unread` and counts as the riskiest container
action, `container.run.host` (95), or as what the rules make it above that. No model is asked about
it. Every compose command is one of them for now. A command it reads in full is decided as before.
The card has its own words for both cases.

## What we learned
- The mark belongs where the matcher has already split the call into parts: wrappers, `sh -c` and
  loops are taken off there, so a quoted word in `grep docker` is never mistaken for a command.
- A part's reason `rule` doesn't always mean a matrix rule settled it: a part the reader could not
  take apart (`shell.opaque`) can carry it too. Check the action as well.
- A mark that sets a level has to go on before the highest part decides the call, or the call keeps
  the lower level.
- A call can hold more than the container. Something else Tamma did not read beside it asks the
  person at every dial.

## Keep doing
- List what is known to be read, and let everything else ask.

## Open
- Reading simple compose files, so a plain one can run without a card.
