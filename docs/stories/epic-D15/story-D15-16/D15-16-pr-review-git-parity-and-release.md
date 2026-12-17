# Story D15-16: PR Review, Git Parity & Release/Ship Flows

**Wave:** 4 (Review, Ship, Security & Support) · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer reviewing code, managing branches, and shipping releases**,  
I want git/PR parity across tiers plus flows for external PR review, reverts, backports, hotfixes, releases, and feature-flag rollouts,  
So that shipping and review work end-to-end without manual git gymnastics or platform gaps.

## Scope

- **Local · Lite · Full:**
  - `git-commit-push`: add model-written commit message (`developer`), partial-hunk staging, Lite pack entry; keep hard pre-commit secret guard.
  - `repo-hygiene`: add Lite pack entry; on `secret-tracked-rotate` in Full, hand off to `secret-leak-response`.
- **Lite · Full:**
  - `branch-sync`: bring SaaS `branch-sync` to Lite/Full Desktop with conflict resolution (`developer`, escalating migrations/CI config to human instead of aborting).
  - `branch-cleanup`: unify SaaS `branch-cleanup` + Desktop worktree pruning under one job.
  - `pr-review-feedback`: classify review threads (`reviewer`) → fix (`developer`) → verify/panel → reply & re-request (`orchestrator`).
  - `revert` & `backport`: culprit SHA (or `bisect`) → revert/cherry-pick → conflict fix → PR → CI → human merge gate.
- **Full:**
  - `pr-review`: external PR review (growing `code-review-panel` + Story 41-17A `diff-review` + allowlisted `pr-triage-sweep` schedule) with performance & design-principles lenses + `security-scan` → **submit** approve/request-changes on the forge.
  - `hotfix`: branch from prod tag → fix → fast review (`reviewer`, `pentester`) → patch `release` → `deployment-pipeline` → `backport` to main.
  - `release`: bring SaaS `release` to Desktop cell + wire `artifact-publish` and release announcement (`tech_writer`).
  - `flag-rollout`: 1% → 10% → 50% → 100% ramp (`devops`) with `sre` health check and gate per step → `feature-flag(remove)`.

## Acceptance Criteria

1. `pr-review` reviews external PRs Tamma did not author and submits an explicit approve or request-changes review on the forge (plus powers `pr-triage-sweep`).
2. `branch-sync` resolves non-migration conflicts cleanly on Desktop and escalates migrations/CI config to a person.
3. `git-commit-push` writes a structured commit message and supports partial hunks while keeping secret-push refusal unconditional.
4. `hotfix`, `revert`, `backport`, `release`, and `flag-rollout` enforce human approval gates before prod/merge effects.

## Contract Test

- **`wave4_review_git_ship_contract` (all 3 repos):** Verifies `CT-1` nesting for `git-commit-push` & `repo-hygiene` (Local/Lite/Full) and `branch-sync`/`pr-review-feedback`/`revert`/`backport` (Lite/Full); asserts `pr-review` submits a typed forge verdict and checks `executed_role` across all 11 flows.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md)
