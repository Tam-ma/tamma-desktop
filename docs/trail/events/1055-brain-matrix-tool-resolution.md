---
schema: 1
kind: pr
pr: 1055
title: Resolve action matrix keys generically in Brain allowed_tools and publish machine-readable catalog
date: 2026-12-21
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added generic action-matrix key resolution for Brain step `allowed_tools` (`crates/tamma-workflows/src/brain_tools.rs`), per-part runtime channel scoping (`crates/tamma-providers/src/approvals.rs`, `crates/tammad/src/brain_exec.rs`), read-only `gh issue` / `gh pr` command-map forms with strict `owner/repo` and issue/PR reference validation (`crates/tamma-decide`), and the machine-readable catalog `crates/tamma-workflows/flows/brain-allowed-tools.v1.json` (`tamma.brain-allowed-tools.v1`, 53 supported actions and 316 `no_tool_yet` actions with explicit `reason` codes).

## What we learned
- "Strictest action wins" is right for choosing an approval level, but wrong for allowlist membership: multi-file `apply_patch` edits and compound shell commands can otherwise smuggle an unlisted lower-level action behind a listed high-level one. `Classified::part_action_ids` now carries every target/part action ID and `StepToolScope::permits_classified_call` checks all of them.
- `ReadPolicy::shell_decision`'s `#315` `legacy_reads` lowering overwrote already-level-0 classifications (such as `git.read`) to `fs.read` because `p.level <= read.level` held even when nothing needed lowering; guarding with `cls.level <= read.level` preserves exact action IDs.
- `tamma-decide` Phase B only matches matrix `Bash(...)` rules with `level >= 85`, and `tamma-mcp` only exposes 7 read-only tools without `TAMMA_AGENT_TOKEN`/`TAMMA_TURN_TOKEN`. Writing an exhaustive dial-100 approval test over every `supported` catalog entry caught every action that could not actually execute in a Brain step (always-human, token-gated MCP, fact-shadowed Phase B rules, and out-of-bounds actions).
- A permissive `Default` on a security scope type hides regressions in older unit tests; `StepToolScope::default()` now fails closed and legacy test fixtures opt in explicitly via `StepToolScope::legacy_unscoped_for_tests()`.

## Keep doing
- Back every machine-readable capability catalog with an exhaustive runtime test proving every `supported` entry actually passes the real approval path at high dial.
- Keep `gh -R/--repo` and issue/PR positional arguments restricted to `OWNER/REPO`, positive integers, or branch refs so host-prefixed values or URLs cannot open arbitrary network connections at read level.
