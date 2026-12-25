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
already blocks. Chrome's automatic `/favicon.ico` request is left out when the replaced page is
known to have declared no such icon.

The order is made certain by the test server, which answers the icon only once the next page runs,
and in a scripted browser by the events themselves. No test uses a clock for it.

## What we learned
- Chrome does not report every request it started. A request without an end is a result to look
  for, not one to forget.
- A second request for the same URL in the server's log can belong to the next page. In the CI log
  that was the clue: Chrome doesn't ask again for an icon whose result it has.

## Keep doing
- Run a new test against the source from before a suspected change. It settles who caused a failure.

## Stop doing
- Clearing what is in flight at a navigation without asking who still needs the answer.

## Open
- If the replaced page could not be read before it was gone, what it declared is unknown and its
  missing `/favicon.ico` blocks, as unknown icons do elsewhere. A page without an icon that
  redirects at once could be blocked that way. It did not happen in 7 runs of the test for it.
- A page that declares `/favicon.ico` only after it was last read, and leaves before the answer, is
  taken for one that declares none.
- An icon Chrome had not requested yet when the page moved on is still not checked.
- The static preview server's own icons are skipped here too (issue #1208).
