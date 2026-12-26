---
schema: 1
kind: pr
pr: 1140
title: The choice that ends a run says "Stop this run", not "Cancel"
date: 2026-12-23
agent: claude-code
---

## What happened
Decision cards labelled the `abort` choice "Cancel" («إلغاء»), the same word as the card's
own Cancel button at the top. The label came from three places. The Desktop i18n key
`devruns.choice.abort` feeds DevRunCard. The English labels Tamma AI sends are shown as
they are by BrainWaitCard. The daemon's own `WaitChoice` labels ("Stop", "Stop the run",
"Cancel the run") reach the chat's `Choices:` line. All three now say "Stop this run" /
«إيقاف هذا التشغيل». The chat's `Choices:` line (`format_wait_chat_note`) also shows
`ABORT_LABEL` for `abort`, so a server-labelled wait reads the same as its card. Option ids
and behaviour are unchanged.

## What we learned
- DevRunCard ignores the daemon's option labels and reads only ids plus i18n. BrainWaitCard
  is the opposite: it shows the server's label. So a word change in one place never reaches
  every card.
- Flow definitions in Tam-ma/flows carry no option labels. The remote `abort` labels come
  from server code: Tam-ma/tamma BrainCell policies and tamma-brain `engine.rs`. The
  `expected/` files only record what that code produces.

## Keep doing
- Tests for user-facing words spell the words out instead of reading the catalog, so a
  catalog edit that brings the old word back fails.

## Open
- The server's English `abort` labels ("Cancel request", "Cancel the run", "Stop this
  work", "Stop triage", "Stop the run") still differ from each other. Desktop overrides
  them on its cards; aligning them is SaaS work for the supervisor.
