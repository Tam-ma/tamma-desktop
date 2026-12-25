---
schema: 1
kind: pr
pr: 1253
title: The merge question says which visual checks did not run or finish
date: 2026-12-24
session: 38a2adcd-6577-4d02-a746-121883902134
agent: claude-code
---

## What happened
The merge card's body was one fixed sentence, whatever the visual check had found out. A click-through that never ran was only in the reviewer's notes (#1233). A turn Tamma refused to start came back as "The provider did not complete the reply.", the same as a turn that ran and failed.

Now the card adds one plain sentence per result: what was left unchecked, and why. The words come from a stored code (`flow_skipped_code`), never from the stored reason, which can hold paths and provider messages. A turn that never started has the code `turn_not_started` and is called a fault in Tamma on the card, in the check's summary and in the log. The merge is not held.

## What we learned
- `ErrorKind::Unsupported` is a driver's refusal before any effect, so it is what tells "never started" from "failed". `HubChat` dropped it; it now marks the error's `data` with `not_started`.
- The error's `reason` stayed as it was, because the chat and the runs store it.
- Not every hub error means "not started": a result thrown away because the account was removed comes after the turn ran. Only a refused request and a busy key are marked.

## Keep doing
Say nothing on the card when there was nothing to check, or when the person turned the check off.

## Open
- A failed save or an unsealed data folder in the hub also stops a turn before it starts. The hub reports it as an internal error, the same as one after a turn, so it reads "the AI stopped before it answered".
- Whether a missing check should hold the merge is a separate decision.
