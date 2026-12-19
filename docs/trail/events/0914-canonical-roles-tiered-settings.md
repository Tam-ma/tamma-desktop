---
schema: 1
kind: pr
pr: 914
title: 15 canonical roles, tier-filtered Roles settings and the legacy-role upgrade
date: 2026-12-19
session: 81d182b8-a9fa-4d79-8db8-9c7c3df81fa4
agent: claude-code
---

## What happened

D15-1 widens the wire role to the 15 canonical roles and adds `executed_role` to receipts.
Settings → Roles now lists only the roles the active tier's implemented flows run AI turns
as (CT-2). On upgrade, rankings saved under older role names move to the canonical roles
once.

The first review found that the move lost data when several older steps became one role
(implementer, debugger and repairer became developer). Later orders only appended unseen
accounts, so their order and rules were dropped: a debugger deny on an account was lifted.
The merge now never loosens a rule. Deny lists are unioned, and only roles (and models)
both orders allowed stay allowed; when they share none, the account serves nothing. The
older orders are kept in state and shown on the Roles page until the person saves. Before
the first move, `providers/state.json` is copied once to `state.pre-roles-canonical.json`.

CI then failed twice for reasons the local runs had not covered. First, `issue_intake`
expected the step label "Research (lead)": `researcher` is now its own role, so the label
is "Research (researcher)". Second, the act-sites guard failed: moving `write_atomic`'s body
into a new `write_bytes_atomic` turned five listed gap sites into four new, unlisted ones.
Those writes now record `ACT.STATE.WRITTEN` (foldable, keyed by path). A rename failure
that also leaves the temporary file behind now reports both errors instead of dropping the
removal's error.

## What we learned

The act-sites baseline is keyed by function name and line text. Moving code into a new
helper, even unchanged, removes a listed gap and adds new sites, so the guard fails as if
new writes had appeared. Run `cargo test -p tamma-store --test act_sites` after any
refactor that moves file, process, network or database calls, not only after adding one.

A step label built from `recorded_role` changes whenever the role table does. A test that
pins a label like "Research (lead)" is really pinning the role mapping.

`cargo test -p tamma-workflows --tests` takes more than 30 minutes on this machine
(`visual_verify` alone is about 10). A background run hit the 30-minute limit and had to be
finished binary by binary; give it a 2-hour limit.

## Keep doing

Run the full test suite of every changed crate before pushing, with `--no-fail-fast`, so one
failing binary does not hide the rest.

## Open

Every tier lists the same roles until the flows that only Lite or Full run arrive (D15-4).
Review-seat roles (verdict path, author exclusion, review recording) and Architect clarify
arrive with the triage seats in D15-2.
