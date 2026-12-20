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

The second review found three more gaps. A failed save inside a burst of saves was folded
into a success, so it showed `ok`; failed saves now have their own fold key and are never
folded. The baseline had been edited by hand, so it did not match what the guard generates
(848 gaps instead of 842); it is now regenerated with `ACT_SITES_BLESS=1`. And a folder
standing at the copy's name let the upgrade run with no copy kept; the hub now refuses to
open when it cannot write the copy.

After main gained #909, the branch no longer built: the Overview imported `isWorkRole` from
the settings roles, which this PR renamed to `isRole`. The Overview now reads roles through
`canonicalRoleOf`, which maps the former names "Writer" and "Chat" to their canonical roles.
A tracker assignee named for a role is Tamma's agent, except "Support", "DevOps", "SRE" and
"DBA", which teams often give a shared human account, and "Lead", which stood for two roles.
Those stay people.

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

When several events fold into one, the fold key decides what can be merged. If success and
failure share a key, the folded event shows only the latest status, and a failure is lost.
Put the status in the key, and test both the key and the status by mutating each one.

Never edit `act-sites.v1.json` by hand. The guard also counts sites in functions that call a
recording helper, so a hand edit misses sites the guard marks "(event via helper)". Bless
it, run `scripts/act-sites-table.py`, and diff the result.

A rename that compiles on its own branch can still break code that lands on main meanwhile.
Before renaming a shared export, grep main for its users, and decide what each one means
under the new names instead of adding an alias.

A read-only providers folder cannot test a failed hub write: opening the hub sets that
folder back to 0700. Put a non-empty folder where the file goes instead. A check for "the
copy exists" must ask for a file (`is_file`), or a folder at that name counts as the copy.

## Keep doing

Run the full test suite of every changed crate before pushing, with `--no-fail-fast`, so one
failing binary does not hide the rest.

## Open

Every tier lists the same roles until the flows that only Lite or Full run arrive (D15-4).
Review-seat roles (verdict path, author exclusion, review recording) and Architect clarify
arrive with the triage seats in D15-2.
