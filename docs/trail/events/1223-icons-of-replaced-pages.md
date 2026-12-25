---
schema: 1
kind: pr
pr: 1223
title: An icon whose page moved on before the answer is checked by the backend
date: 2026-12-24
session: dc679a80-3f80-4dec-8e37-0e061eab297e
agent: claude-code
---

## What happened
`headless_declared_icon_navigating_away_before_collection_blocks` failed once on Linux CI (job
159806705142) after #1206 had gone in: page one declared a missing `/favicon.ico` and the check
passed (issue #1222). #1206 did not cause it. The new real-Chrome test fails the same way with the
source from before it (605e5fb23).

When another document replaces a page whose icon request is in flight, Chrome reports nothing more
about that request: no response, no failure, no console error. The backend forgot it at the same
moment. Chrome then requested `/favicon.ico` for the next page by itself, and that page declares no
icon, so its 404 was rightly ignored.

The backend now keeps such requests, with the document that sent them, and requests each once when
the console is read. A missing icon is logged under the replaced document, which `visual_verify`
already blocks. A `/favicon.ico` request is left out unless the replaced page is known to have
declared it, because Chrome sends that one by itself.

The first version also blocked a `/favicon.ico` of a page that was never read. The review found two
orders in which that blames a good page that has no icon and redirects at once: the page is replaced
in the same batch of events as its load (after a click), or between its load and the read (in
`navigate`). Both are now tests, and both failed with the first version.

The order is made certain by the test server, which answers the icon only once the next page runs,
and in a scripted browser by the events themselves. No test uses a clock for it.

## What we learned
- Chrome does not report every request it started. A request without an end is a result to look
  for, not one to forget.
- A second request for the same URL in the server's log can belong to the next page. In the CI log
  that was the clue: Chrome doesn't ask again for an icon whose result it has.

- "Unknown, so block" is not always the safe side. Pages that redirect at once are common and are
  often never read, so here it would have blocked good pages at random.

## Keep doing
- Run a new test against the source from before a suspected change. It settles who caused a failure.

## Stop doing
- Clearing what is in flight at a navigation without asking who still needs the answer.

## Open
- A page that declares a missing `/favicon.ico`, was never read (or not since it declared it) and
  leaves before the answer still passes, as before. An icon at any other URL is caught.
- An icon Chrome had not requested yet when the page moved on is still not checked.
- The static preview server's own icons are skipped here too (issue #1208).
