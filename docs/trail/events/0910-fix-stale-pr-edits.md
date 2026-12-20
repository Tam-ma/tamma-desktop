---
schema: 1
kind: pr
pr: 910
title: fix-stale updates stale PR descriptions and labels, only on pull requests Tamma created
date: 2026-12-19
session: b62783f7-0459-486e-a2f9-329f023d53d7
agent: claude-code
---

## What happened

status-answer's fix-stale step now edits a stale line of a PR description
(`forge.pr.edit`, level 60) or swaps a stale label (`forge.pr.label`, level 55)
through the workflow action gate. It still flags other authors' PRs, docs and
anything it cannot edit safely. `gather` does not yet set an edit target, so in
production every item is still flagged.

Round 2 of review found three gaps, now fixed:
- The ownership check accepted any `forge.pr.create` receipt for the number,
  including one where lookup-before-create adopted an open PR that someone else
  had opened on the same head and base (`reconciled: true`). A level-60 edit
  could then rewrite a PR Tamma never opened.
- The key (account, repo, number) also matched a PR with the same number in a
  recreated repository.
- A label swap whose removal was refused after the add stayed final
  `edit_failed`, so it kept both labels.

## What we learned

`reconciled` on a create receipt means "found one open on these branches", not
"Tamma made it". It is not ownership evidence. A real create whose reply was
lost is also settled with `reconciled: true`, so the check now fails safe and
flags it rather than editing. Ownership now needs both an unreconciled receipt
with the same head and base, and a live PR whose author is the bound account's
login. Only GitHub maps a PR author today; other forges leave it empty, so
their edits are refused.

A partly applied multi-step write (add, then remove) has to be retryable, not
final. Re-running converges because each step reads first and skips what is
already done.

## Keep doing

Write each authorship test against the fake forge's real author and branches,
and revert each check alone to see which test catches it.
A retry path needs a test of its second pass too: the fake refuses N times,
and the test shows the retry ends in a final flag with no third attempt.

## Open

A live PR reader that sets `target` in `gather` is still a follow-up.
