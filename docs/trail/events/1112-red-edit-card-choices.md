---
schema: 1
kind: pr
pr: 1112
title: Red-edit card choices come from one list; refused reasons reach green and the person
date: 2026-12-23
session: 50e26aec-1b13-4ce0-a50c-f21fde7eef52
agent: claude-code
---

## What happened
In a 0.1.71 benchmark run (roombook move), green changed two existing tracked assertions and cited AC-5. Tamma's tracked-test guard refused the reason twice, and the run then waited at `red_tests_edited`. The card offered restore or stop. The chat note was a fixed string that still offered to have the change reviewed. `red_review` ran 3m23s after the first restore.

The guard's refusal came from `reason_clause_for_target`. When more than one existing test changed, it kept only the sentences that named the test. The reason cited AC-5 in one sentence and named both tests in the next, so neither test's clause held a requirement ID. Three of the four reasons were refused that way. The accepted one happened to put AC-5 and the test names in the same sentence.

Now:
- A sentence that names no changed test counts for the whole change.
- The note and the card question are built from the wait's final options, and give the refusal's first line (names only).
- The refusal becomes green's next revision note, not "edited without a stated reason".

## What we learned
The sentence rule was only about wording. A reason that cited AC-5 and named a test in the same sentence passed, and the same facts split across two sentences failed. The safety floor is the per-test relevance check, the weakening checks, the base-fail run and `red_review`, and all of them still run. The refusal did reach green through "Notes from the previous step", but after the agent's own notes. The revision note said the opposite ("edited without a stated reason"), so green kept giving the same kind of reason.

The supervisor added a rule: a change to existing tracked tests that is backed by an acceptance criterion is restored at most once without a review. Each refused change's key (`tracked_change_key`) is kept in `Facts::refused_tracked_edits`. The key is a hash of what the edited test blocks now hold, never of the reason's wording. If the same change comes back citing a known criterion by its ID and naming each changed test, the citation-relevance check is skipped and the change goes to the base run and `red_review`. The weakening checks still run first. A restore the Orchestrator chooses follows a refusal, so the same rule covers it.

In `red_review`, `validate_assertion_decisions` skips the relevance heuristic only for a repeated change, and only for an assertion of a test its reason names, when the reviewer's decision cites a criterion that reason cites (by an ID the requirements have). The checks for missing decisions, refused decisions and unknown IDs stay. If the review refuses a repeated change, the decision goes straight to the person. Their card names the criterion and the tests, and they may approve the change or restore the tests. There is no third automatic attempt. If the person approves exactly the change shown on that card (same hash), it is accepted without a second `red_review`. Its weakening checks and base run already passed before the review. Any other hash still goes through the review, and so does an approval that isn't the person's own; the Orchestrator may not approve it at all. Without this rule, the same heuristic refusing again inside the review would have brought back the restore loop by another route.

The review then tightened it. Only a criterion-backed repeat goes to review and the person's card: one whose reason cites a known criterion by its ID and names each changed test (`RepeatedChange`). A repeat with any other reason is judged as a first offer, so an additive edit resent as "tidier" can no longer reach a card offering approval. How often a change is restored is now a flow bound, `bounds.max_tracked_restores` (engine 4, default 1, ceiling 3), so the key is recorded once per restore. Only an answer the driver marked as the person's accepts the floor card. An unmarked one goes to the review. The red-edit card's options and the sentence naming them both come from `RedEditChoices`, so the sentence has no empty-list or empty-label arms. The note an attempt reads after a refusal has its own wording when no reason was given. Brain runs don't get the card: the receipt fields stay local, and the closed-value signal is proposed in tamma#868.

Refusal messages now carry the plain reason on line 1, and the instructions or quoted lines for the agent on the lines after it. Only line 1 goes to the person.

## Keep doing
Build any choice text a person reads from the same options list the card renders, after every filter has run.
