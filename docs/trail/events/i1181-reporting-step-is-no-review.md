---
schema: 1
kind: incident
issue: 1181
title: A reviewer step that declares a report is not a review
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
Desktop took every step with the role `reviewer` for a review. A step that only reports something then cleared the run's approval and was blocked with `review.missing_verdict`. Now the flow decides: a `reviewer` step whose flow declares a report of its own is a report, needs no verdict, and neither gives nor clears an approval. This holds for a reporting step of any role. A `reviewer` step that declares nothing is a review, as before.
- **Later steps:** a saved report under the role `reviewer` was also read as "the review" by a later change (`implementer`) or a re-review. Each saved row now records whether its step was a review (`KeptStep::review`), and the reports are skipped. Rows from an older version have no such mark and count as reviews.
- **What counts as declaring:** an empty or malformed `output.report` declares nothing, so such a `reviewer` step still needs its verdict.

## What we learned
- A role's name was used for two questions: what the step does now, and what its saved output is later. Fixing only the first left the second wrong.
- A child run gets copies of its parent's outputs, so a mark on a row must be copied too.
- A `repairer` step gets the change and the check output but no review, unless its flow names the review stage in `reads_stages`.

## Keep doing
- Take what a step is from what its flow declares, never from its role or stage name.
- Give a new field on a saved row a meaning for rows that lack it, and test that.

## Open
- A `reviewer` step whose `output_schema` has a name this Desktop does not know counts as a report. A newer server with a new review schema would then run without the verdict prompt, and the run would stop at `git_action.requires_approval` with no code that says why. Nothing is delivered without an approval.
