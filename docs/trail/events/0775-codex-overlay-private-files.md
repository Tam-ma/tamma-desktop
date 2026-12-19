---
schema: 1
kind: pr
pr: 775
title: Share more of the Codex home between accounts, keep the rest private
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The Codex shadow-home overlay now shares sessions, archived_sessions,
shell_snapshots, skills, plugins and thread-writer-locks across accounts. An
empty local thread-writer-locks folder is replaced with the shared link;
a non-empty one is left alone. models_cache.json and auth.json.lock join
auth.json and auth.lock as files that are never linked between accounts.

## What we learned

The first commit also shared sqlite, mcp-oauth-locks and worktrees, matching
the PR title. A later commit moved them back to account-private, and a test now
asserts they are not linked. The merged code is narrower than the title and
the summary text, so trust the test, not the description. Per-account model
catalogs differ by plan, so any file that carries them must stay private. The new
remove_dir call is an act site: it had to be blessed in the act-sites spec
and the generated table regenerated after each merge from main.
