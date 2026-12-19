---
schema: 1
kind: pr
pr: 899
title: Pin the sandbox launcher interface the test-platform kit relies on
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The external benchmark kit reads the launcher config under the state root
during a Claude turn and re-runs `tammad tamma-sandbox-exec` with its own copy
to prove the write-roots limit holds. A unit test now pins the folder name, the
JSON field shapes, that a kit-written copy still loads and that the kit's
argument list parses. No behaviour changed.

## What we learned

The failure mode was silent: if a config field or exec argument changed, the kit
would record Claude results as unproven with no error anywhere. A contract with
another repository needs a test in this one, with doc comments on the types
saying to tell the test-platform thread before editing the test. The kit copy
carries only the contract fields plus an unknown key, so the test also pins
tolerant parsing. The path helpers it uses had to be gated to Unix like the
const they depend on, which a later commit fixed.
