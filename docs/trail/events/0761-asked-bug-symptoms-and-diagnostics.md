---
schema: 1
kind: pr
pr: 761
title: exact_to_show skips quoted bug symptoms and diagnostic observations
date: 2026-12-20
session: adopt-761
agent: claude-code
---

## What happened
A bug report listed its symptoms under a lead-in ("the Monday rush goes wrong a few times a
week:") and quoted what the program says now ("no such booking"), and a "What we checked:"
line quoted a log key (`store.write.slow`). The exact-strings check asked the run to prove
the page shows those strings, though they are the bug as it is, not what the change shows.
#761 adds two skips beside `reports_the_failure`: a bullet under a lead that names a failure
(and asks nothing), and a line that starts with a diagnostic prefix ("What we checked:",
"Symptoms:", ...). An asking word in the item ("should say `Room not found` instead")
still makes it an ask.

Adopted after its session ended. Merged with main only (#763, which also edits `asked.rs`,
had not landed), re-applied beside main's `reports_the_failure`; the two copies of the
asking-word list became one constant.

## Open
- Update this branch again after #763 merges: both add to `asked.rs`.
