---
schema: 1
kind: pr
pr: 1256
title: Flow routes are tested against a stand-in cell with real held flows
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
A flow's `routes` say where a run goes after a step's result or a person's choice. The cell takes the route; Desktop reports and passes answers on. `docs/spec/FLOW-ROUTES.md` says what each side does. `crates/tamma-brain-client/tests/flow_routes.rs` runs four real held flows and some small made-up ones through a stand-in that routes by the cell's rules.
- The product code came in the pull requests below this one (#1086, #1225, #1250, #1254, #1255). This one adds the spec and the tests.
- Only one case still needs #1110: a deadline lets an automatic `decline` through by its name. That case is a test of its own, ignored until then.

## What we learned
- Real flows found what made-up ones did not: a `commit` call that never counted as done, and a locked text used after an answer that was no approval.
- The stand-in follows the cell's code as read, not a live cell. Its header lists what it leaves out.
- A check that cannot fail proves nothing: Desktop records an approval only for the id `approve` here, and no flow in the test has one, so "no approval was recorded" was always true. A test's name must also say no more than it checks.

## Keep doing
- Take test flows from the flows repo, without their texts, and never name one in the code under test.
- Split off the one case that waits for another pull request, so the rest can go in.

## Open
- Answers marked `approves` (#1215), and a run that goes on after a restart (#1094).
