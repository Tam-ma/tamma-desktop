---
schema: 1
kind: pr
pr: 866
title: Auto-detect a package.json server script for visual_verify
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In benchmark run u41f (roombook-move) `visual_verify` served `public/`
statically with no backend. All 3 screen checks failed on 404 for the API and
JSON parse errors, and one extra 114 s rework round followed. The PR detects a
`dev`, `start` or `preview` script, picks the package manager from the
lockfile, and starts it on an ephemeral loopback port.

## What we learned

Running a project's own script is a shell run, not a preview: the first draft
gated it as confirmed `preview.run` (35), but it must sit at the unconfirmed
`shell.run` level (85) so the default dial asks. Approval is bound to a
fingerprint of what decides the command, and four review rounds grew that
fingerprint (workspace flags, wrappers, env files, pnpm-workspace.yaml,
package manager config) until the decision was to hash only the command
definition and say so in the prompt, not hash app source. Require UI
evidence so backend-only projects skip cleanly, accept a logged URL only if
the process tree owns the listener, and share one startup budget across
candidates. New network sites must be listed in ACT-SITES: the free-port
pick binds a listener but opens no connection.
