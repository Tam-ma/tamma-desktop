---
schema: 1
kind: pr
pr: 1070
title: Register project-management, ux-accessibility, and ux-design skills
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Registered `project-management`, `ux-accessibility`, and `ux-design` in `crates/tamma-workflows/src/skills.rs` with embedded skill prompts (`crates/tamma-workflows/prompts/skills/*.md`) and versioned output schemas (`skill.project-management.v1`, `skill.ux-accessibility.v1`, `skill.ux-design.v1`), unblocking Brain `provider_turn` steps that attach those skills without adding any new canonical Settings roles. Added exhaustive `CanonicalRole::ALL` role-set assertions in `skills.rs` and `DaemonExecutor` prompt-body + `executed_role` attachment assertions in `crates/tammad/src/brain_exec/tests/full_cycle_tools.rs`.

## What we learned
Cross-model review caught excess role grants on the first draft (such as permitting review-panel or bookkeeping roles that do not attach the skill) and showed that checking only the generated `Attached skill:` header misses empty or missing markdown bodies. Asserting exact allowed-role sets across `CanonicalRole::ALL` and checking distinctive body snippets in `DaemonExecutor` tests keeps skill permissions tight and regression-proof.

## Keep doing
- Verify exact canonical role permissions for every new skill against `docs/spec/FLOW-CATALOG.md` and assert the full `CanonicalRole::ALL` matrix in unit tests.
