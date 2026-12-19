---
schema: 1
kind: pr
pr: 897
title: List every account that cannot run and fail over at once on billing refusals
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

With every provider out of usage the chat told the person to check their
provider connection, because the turn view carried no account list. Separately,
a Claude account with a past-due payment answered at once with a 403 and an
organization error code, which was classified unknown. The account stayed
active, the sibling-subscription guard kept the work on it, and the
requirements stage failed 3 times in about 3 seconds and paused silently until
the 15-minute step timeout. Refusals are now classified as cannot-run or
sign-in-expired, the account is set aside at once, and the turn view lists each
account with its reason. The PR went through several review rounds and added
schema migration 19.

## What we learned

Unknown is the dangerous class for a refusal: it keeps the account in rotation
and hides the failure. Classifying bare stderr was the main review target.
Lines from other tools (gh, git, npm, test runners) and words such as "payment
declined" or "not logged in" must never set an account aside, so stderr is read
only in a CLI's own error shape, and the loose fallback accepts only limits,
context overflow or a full disk.

A pause must hold across restarts and must not be undone by the next drive of
the run, so the streak counters and the pause deadline are stored. Every
Continue lifts Tamma's own stops, whoever sends it, and a billing refusal
lapses after 15 minutes so one turn can retry.

CodeQL treats an error built by `no_account()` as account data and flags any
assert or log that prints it (cleartext logging, in four test files and the
engine). Account lists stay out of logs and assert messages. Build the failing
case first for each class: billing refusal, sibling guard, expiry, recheck.
