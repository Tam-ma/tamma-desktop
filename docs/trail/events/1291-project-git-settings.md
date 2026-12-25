---
schema: 1
kind: pr
pr: 1291
title: A project's own Git settings need the person's yes, and an open question holds back its work
date: 2026-12-25
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
Every Git command Tamma runs reads the settings first and leaves out programs that only the
project's own settings name. A step that needs one stops and asks on the project page. The answer
is the person's and covers exactly the settings and files that were shown. #1290 is in the same
change: while a question about a piece of work is open, nothing else starts or resumes it.

## What we learned
- A yes has to carry the list it was given for. The review found that a yes counted for more than
  the page had shown.
- A change to a shared runner reaches every caller. Running each Git subcommand once on the old and
  the new version, and comparing the results, found needless stops that the focused tests missed.
- A test that shows a program would start needs plain Git, not the runner that keeps it from
  starting.
- Focused tests passed while the full suite had ten failures. Run the full suite before the review
  is counted as the last step.

## Keep doing
- Compare the new version with the released one on an ordinary project, call by call.
- Name in the question what a yes covers, and refuse everything else.
