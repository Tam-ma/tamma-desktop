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
JSON definition shipped with the app (`crates/tamma-workflows/flows/`), the same in Local, Lite
and Full, with an id and a version that every event records. Its three steps call primitives:
`repos.find` walks the folder, `repos.record` stores what it found, and `repos.report` tells the
person. The flow holds every default: depth 3, the skip list, 20 000 entries, 2 seconds, and
what happens to a repo that is gone. The code holds only the floors a flow can tighten but never
loosen: depth 6, 50 000 entries, 10 seconds, never follow a link, never leave the project folder,
never go inside a repo already found. A request above a floor gets the floor, and the output says
which limit stopped the scan. The flow runs after a project is added, when a project is opened
(skipped within 10 minutes of a finished run), and when the person asks.

Repos live in a new `project_repos` table (threads schema 7) with name, path, default branch and
remote URL. Paths and remote URLs stay in local tables and local replies: events and run outputs
carry names and counts only. A person can add a repo by path (it must be inside the project
folder; one outside is refused) or remove one (it stays out of later scans until added again).

## What we learned
A flow definition that only names primitives keeps the policy portable: the SaaS can run the same
file, and a test can read the defaults from the file instead of copying them.

An exhaustive `match` over stage kinds in a test is a guard worth keeping: adding a stage kind
made `workflow_policy_matrix.rs` fail to compile, which forced a decision on the new kind's
policy instead of a silent default.

Two worktree layouts are planned, and the reason belongs here. A single-repo run keeps
`<repo_id>/<workflow>` so nothing changes for the projects that exist today. A multi-repo run
needs its worktrees side by side under one folder, `runs/<workflow>/<name>/`, so an agent sees
the project's shape and relative paths between repos keep working.

## Open
- The SaaS port of shared local flows and of `project_repos` (Tam-ma/tamma).
- Chat: the model cannot yet start the flow or list repos (`chat-request` is declared, not wired).
- Worktree stage `run.worktrees.prepare` (next PR) and per-repo delivery (after it).
- Copy mode for projects without Git is #942, not part of this stack.
