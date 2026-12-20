---
schema: 1
kind: pr
pr: 947
title: Find a project's repositories with a shared local flow
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
A project could hold only one repository: a folder with several repos (for example a web app
and an API side by side, with no Git at the top) was treated as one plain folder. This is the
first PR of the multi-repo stack. It finds and records a project's repositories; worktrees per
repo and delivery per repo follow in later PRs.

Finding repos is a flow, not code. `project.repos.discover` is the first shared local flow: a
JSON definition the host provides (owner ruling: definitions live only in the internal flows
repository, never in this one, not even as a fallback), the same in Local, Lite and Full, with an id and a version that every event records. Its three steps call primitives:
`repos.find` walks the folder, `repos.record` stores what it found, and `repos.report` tells the
person. The flow holds every setting: the depth, the skip list, the entry and time limits, and
what happens to a repo that is gone. The code holds only the floors a flow can tighten but never
loosen: depth 6, 50 000 entries, 10 seconds, never follow a link, never leave the project folder,
never go inside a repo already found. A request above a floor gets the floor, and the output says
which limit stopped the scan. Once the host provides the definition (#962's store reader; until
then discovery is off and every start says so), the flow runs after a project is added, when a
project is opened (skipped for a while after a finished run, as the definition says), and when
the person asks.

Repos live in a new `project_repos` table (threads schema 7) with name, path, default branch and
remote URL. Paths, remote URLs and names (which come from folders) stay in local tables and
local replies: events and run outputs carry counts and repository identities only. A person can
add a repo by path (it must be inside the project folder; one outside is refused) or remove one
(it stays out of later scans until added again).

The review of #947 found two blockers. On Windows, the search compared folders in two
canonical forms (`std::fs::canonicalize` gives `\\?\C:\...`; the repository identity uses
`tamma_core::paths::canonicalize`), so it found nothing and every add was refused. And
recording was a level-10 action: before the tutorial it parked a question, so a first-time
person adding a single-repo project got a new approval card. CI's
`the_kit_answers_real_approvals_but_never_desktop_cards` proved it (three approvals instead of
two). Recording is now level 0, Tamma's own bookkeeping, and a run already going answers every
trigger with its status. The other fixes made more of the search the flow's (whether to look
inside a found repository, how skip patterns treat letter case), let a bad definition turn off
only itself, start shared flows only through `workflow.shared.run`, clear the found folders when
a run ends, list a repository once at its main checkout, keep names (which come from folder
names) out of events, and start one run when two triggers come at once.

## What we learned
Two canonical forms of one path never compare equal on Windows. A feature that compares paths
uses one canonicalizer, and a test bans the other in its modules.

A step a first-time person sees is a behaviour change, even when the step "only asks". Tamma's
own bookkeeping belongs at level 0, like the repository check's own records.

A flow definition that only names primitives keeps the policy portable: the SaaS can run the same
file, and a test can read the defaults from the file instead of copying them.

An exhaustive `match` over stage kinds in a test is a guard worth keeping: adding a stage kind
made `workflow_policy_matrix.rs` fail to compile, which forced a decision on the new kind's
policy instead of a silent default.

A ban test that looks for one spelling misses the others. The canonicalizer ban now goes through
one lint (`tamma_core::paths::other_canonicalizers`) that finds a method call, any
`fs::canonicalize`, and a `use` that brings it in, and the lint has its own test.

A test helper that asks for "less than the floor" must be checked to be under the floor: the
helper asked for a 60 s deadline against a 10 s floor, and the test of "asking for less keeps
what was asked" failed only on CI. The test now asserts each bound of the ask is under its floor.

A test clock that moves a fixed step per look breaks as soon as the code looks at the clock
more often: the deadline checks added between a repository's Git reads made the first repo late
in the middle of being described, and the test, never run locally without a build slot, failed
only on CI. Deadline tests now hold the clock still for a counted number of looks and then jump,
and assert the look count, so a new look shows up as a test failure that names it.

A project without Git may not sit in a hidden folder, and tempfile names its folders
`.tmp…`: every fixture path is hidden. The repository-list tests added a plain folder there, and
were refused on their first CI run; the existing tests only ever added Git repositories, which
skip that check. A test that adds a plain folder makes it in a visible temporary folder, as
`git_init.rs` already did.

A rule that decides whether a run "counts" (the throttle) is policy, so it is a flow parameter
(`outcomes` on the trigger), not a hard-coded "no step failed".

Two worktree layouts are planned, and the reason belongs here. A single-repo run keeps
`<repo_id>/<workflow>` so nothing changes for the projects that exist today. A multi-repo run
needs its worktrees side by side under one folder, `runs/<workflow>/<name>/`, so an agent sees
the project's shape and relative paths between repos keep working.

Flow definitions are versioned `id@major.minor.patch` (owner rule) and name the engine they
need (`requires.engine`, `>=N` against `ENGINE_API_VERSION`). The loader reads the version and
the engine before anything else, so a definition for a newer engine is refused for that reason,
by name, even when it uses node kinds this engine cannot parse. A run pins the version it started
with in its input; its row keeps only the major, which is the contract. A version that does not
load turns the flow off rather than falling back to another version. Several versions loaded side
by side, the CI bump check, range resolution and the older-app guard are #962.

The store folds every `PROJECT.*` event into that project's read model, keyed by `project_id`
(snake case), and every `WORKFLOW.*` event into its run's, keyed by `workflow_id`. An event
without that key is refused and the daemon's sink drops it with a warning, so the discovery
events were never stored; the unit tests' in-memory sink never noticed. Only the event-contract
tests append to a real store: an event family that is new must be produced there. An event
about a definition (no run, no project) belongs in a family the store keeps no read model of
(`SHARED_FLOW.DEFINITION.DISABLED`).

A test that pins a list (the level-0 actions, the plain labels) fails only once the earlier
failures in the same job are fixed: run the whole crate's tests before calling a job's
failures known.

A review found the panel saying "No repositories found" when nothing had been searched: the reply
to opening a project was dropped because it named no run. An answer that says "nothing ran" is a
state to show, not one to skip. It also found that a provided folder could take a built-in
workflow's id and stop it from starting; the loader now refuses every id the engine defines.

"Opening a project" ran only when someone selected it. At startup the daemon's events make a
project active without a selection, so for a person with one project nothing ever opened: no
search and no repository check. The store now opens the active project once per app start, and
an empty list says "not searched yet" until a search has looked.

## Open
- Discovery is off in the app until #962's store reader hands the definition in: every start answers
  `flow_unavailable` and runs nothing. Until then "Add by path" is the only way to add a repository,
  and it takes absolute paths only (#981).
- The loader still accepts some things the format schema refuses (#978).
- The SaaS port of shared local flows and of `project_repos` (Tam-ma/tamma).
- Chat: the model cannot yet start the flow or list repos. The flow has no `chat-request`
  trigger until something fires it (TAM-128).
- Worktree stage `run.worktrees.prepare` (next PR) and per-repo delivery (after it).
- Copy mode for projects without Git is #942, not part of this stack.
- #962 W0 TODO: the run row's integer `definition_version` holds only the flow's major; the
  full `major.minor.patch` is pinned in the run's input. #962's version store replaces this.
