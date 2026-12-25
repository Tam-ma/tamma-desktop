---
schema: 1
kind: incident
issue: 1215
title: The option a flow marks as approving decides what a yes is
date: 2026-12-25
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
Desktop told a yes from a no by the option's name. A flow's own no (`skip`, `keep`) was refused when the bound text could not be shown, and its own yes (`post`, `go`) recorded no approval, so the approved action could ask again. An approving option called `edit` would even have passed without the text. Servers mark the approving option since engine 24 (`approves: true`, Tam-ma/tamma#892). Desktop now reads it, and one rule decides both cases. The rules are in `docs/spec/FLOW-ROUTES.md`, "Which answers are a yes".

A question without any marked option keeps the older rule by name, because its server or flow may be from before the mark.

## What we learned
- "Not marked" means two things: no approval when another option is marked, and nothing at all when none is.
- A check that a test fails without the rule must first show that the rule was really off. The first such run here changed no code, so its passes said nothing.

## Keep doing
- Take the meaning of an answer from the server's mark, never from its name.

## Open
- An automatic `decline` is still accepted by name until #1110 is merged.
