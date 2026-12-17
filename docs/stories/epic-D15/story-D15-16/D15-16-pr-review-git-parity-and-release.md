# Story D15-16: PR Review, Git Parity & Two-Phase Release/Ship Flows

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Local/Lite/Full:** `git-commit-push` (model-written message, partial hunks, Lite pack, unconditional secret-push refusal); `repo-hygiene` (Lite pack; Full hands tracked secret to `secret-leak-response`).
2. **Lite/Full:** `branch-sync` (conflict resolution on Desktop, escalating migrations/CI to human); `branch-cleanup` (branches + local worktrees); `pr-review-feedback`; `revert` & `backport` (human merge gates).
3. **Full:**
   - `pr-review`: external PR review (panel incl. performance & design-principles + `security-scan`) → submit approve/request-changes on forge (powers `pr-triage-sweep`).
   - `release`: **split into `prepare`** (blockers → semver → plan → notes/changelog → release PR merged; **zero** tags/releases/deploys) **and `publish`** (gate → tag + platform release → `artifact-publish` → deploy → announce), enabling safe `release-train` coordination.
   - `hotfix` (branch from prod tag → fix → fast review → patch `release` → deploy → `backport`) & `flag-rollout` (1%→10%→50%→100% with `sre` health & gate per step → `feature-flag(remove)`).

## Evidence & Contract Test (`CT-1b` Wave 4 Gate: 15/16 Local Parity)

- **Measurable result:** `CT-1b` advances executable Local → Lite → Full parity to 15/16 Local jobs; `pr-review` posts a typed forge review verdict; `release(prepare)` merges release PR with `tags_created == 0`, `releases_created == 0`, `deploys_started == 0`; `branch-sync` resolves non-migration conflict with green tests.
- **Failure cases:** `git-commit-push` attempting to push a secret, `branch-sync` auto-resolving a DB migration conflict without a human, `release(prepare)` creating any tag/release/deploy, or `pr-review` approving with a blocking security finding fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md)
