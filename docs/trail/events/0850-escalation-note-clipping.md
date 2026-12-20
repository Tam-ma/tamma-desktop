---
schema: 1
kind: pr
pr: 850
title: Clip escalation notes on sentence or word boundaries, never mid-word
date: 2026-12-17
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

In a benchmark run on the roombook-move task, a 404-character coding escalation detail was cut at 400 characters mid-word ("...No files chan. Tamma AI decides how the work goes on..."). `escalation_note` in `devruns/driver.rs` called `clip(text, 400)`, which takes the first 400 characters and then always appended the trailing "Tamma AI decides..." sentence. The new `clip_prose(text, max)` prefers a sentence boundary in the upper half of the budget, otherwise cuts on a word boundary and adds an ellipsis, falling back to a character cut only for a single unspaced token longer than the budget. It avoids a double period and falls back to the reason-code note when the detail is only whitespace. 3 commits, 5 files.

## What we learned

A character budget is not a safe cut point for text people read. Review added two requirements: walk Unicode extended grapheme clusters (the `unicode-segmentation` crate) so combining marks, emoji skin-tone modifiers and flag pairs are never split, while the scalar-character budget stays a ceiling; and recognise non-ASCII sentence terminators (؟ ۔ 。 ！ ？ ।) both when choosing the boundary and when joining the trailing sentence, trimming Arabic and CJK clause punctuation before an ellipsis. The test uses the exact 404-character benchmark text.
