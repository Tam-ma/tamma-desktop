---
schema: 1
kind: pr
pr: 1115
title: Release gate that runs the shipped tammad against the live flow store before publishing
date: 2026-12-23
session: fea41aab-3fc0-4d04-ab6b-fb64e85d7b33
agent: claude-code
---

## What happened
v0.1.70 could plan nothing: its reader refused all 403 live prompts silently, and no release step ever started the app against the store. `tammad store-smoke` runs the shipped daemon on a fresh home against the store it would use, with the workflows' `ScriptedAgent` as the only agent. It fails unless the daemon's own first check takes a signed index and every file, every prompt is taken and matches its sha256, every flow meant for this version loads, and the first prompted turn of an `adl.plan` run gets exactly the app's rendering of the stage's own store text. `release.yml`'s `publish-release` needs the new `live-store-smoke` job (packaged binary, macOS and Linux). The same workflow runs daily against main, by hand, and on pull requests that touch the reader. Built on #1105, merged in before it landed.

## What we learned
- The live store has one flow (`project.repos.discover`). Planning is the built-in `adl.plan`, whose `plan` stage takes `architect/plan-system-design`, and research and ambiguity take no role prompt. The place to check is `AgentRequest::role_prompt`. A stage error doesn't end the run: it waits with an escalation task, so "stopped" means ended, or waiting with an open task.
- A daemon started from a test binary drops the flow store (`DaemonConfig::new` sets `flow_store: None` under a test harness). `DaemonConfig::hermetic` gives that same keychain-free config to a release binary, and the smoke sets `flow_store` itself.
- `publish-release` downloaded every artifact of the run into the release assets, so any new job that uploads logs would have shipped them. It now downloads `cli-*`, `desktop-*` and `shell-reader-*` only.
- A new workflow file can't be dispatched from a branch (404 until it's on the default branch). A `pull_request` path trigger runs it on the PR that adds it.

## Keep doing
- Gate a release on the shipped binary against the live service it reads, not on fixtures written from the reader's own code.
- Have the gate count independently what the reader took (taken + refused = listed, re-hash every text), so a silent drop shows up as a number.
