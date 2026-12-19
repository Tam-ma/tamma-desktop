# Story D15-16: PR Review, Git Parity & Two-Phase Release/Ship Flows

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Local/Lite/Full:** `git-commit-push` (model-written message, partial hunks, Lite pack, unconditional secret-push refusal); `repo-hygiene` (Lite pack; Full hands tracked secret to `secret-leak-response`).
2. **Lite/Full:** `branch-sync` (conflict resolution on Desktop, escalating migrations/CI to human); `branch-cleanup` (branches + local worktrees); `pr-review-feedback`; `revert` & `backport` (human merge gates).
3. **Full:**
   - `pr-review`: external PR review (panel incl. performance & design-principles + `security-scan`) → submit approve/request-changes on forge (powers `pr-triage-sweep`).
   - `release`: **split into `prepare`** (blockers → semver → plan → notes/changelog → release PR merged with **auto-deploy suppressed** so merging produces **zero** tags, releases, or deploys) **and `publish`** (human gate → tag + platform release → `artifact-publish` → single `deployment-pipeline` → announce), enabling safe `release-train` coordination.
   - `hotfix` (branch from prod tag → fix → fast review → patch `release(prepare)` → human gate → `release(publish)` [single deploy, no duplicate post-release deploy] → `backport`) & `flag-rollout` (1%→10%→50%→100% with `sre` health & gate per step → `feature-flag(remove)`).

## Evidence & Contract Test (`CT-1b` Wave 4 Baseline Local Parity)

| Job | Measurable result | Failure case |
|---|---|---|
| `git-commit-push` | Model-authored commit pushed on Local/Lite/Full with secret scan pass | Attempting to push a secret or bypassing secret refusal |
| `repo-hygiene` | Stale/untracked/ignore report applied on Local/Lite/Full; tracked secret hands off to `secret-leak-response` on Full | Silently deleting tracked secret without triggering `secret-leak-response` |
| `branch-sync` | Non-migration conflict resolved on Desktop with green tests | Auto-resolving a DB migration or CI conflict without human approval |
| `branch-cleanup` | Merged branches and stale local worktrees pruned cleanly | Deleting an unmerged branch or active worktree without force confirm |
| `pr-review-feedback` | Review comments addressed, re-tested, pushed, threads replied | Resolving review threads without pushing fixes or running tests |
| `revert` | Clean revert PR created and merged only after human gate | Merging revert without human approval or leaving broken build |
| `backport` | Cherry-pick applied to target release branch with human merge gate | Pushing backport directly without tests or human approval |
| `pr-review` | Typed forge verdict (approve/request-changes) from specialist panel + `security-scan` | Approving a PR with a blocking security or test finding |
| `release` | `prepare` merges release PR with `tags == 0`, `releases == 0`, `deploys == 0`; approved `publish` runs **exactly 1** deploy | `prepare` triggering an automatic deploy on PR merge, rejection producing any tag/release/deploy, or approval running >1 deploy |
| `hotfix` | Patch `release(prepare)` → human gate → `release(publish)` (**exactly 1** deploy, zero deploys on reject) → `backport` PR | Running a duplicate `deployment-pipeline` after `release(publish)` or deploying on rejected gate |
| `flag-rollout` | 1%→10%→50%→100% steps each record `sre` health + human gate → `feature-flag(remove)` | Advancing rollout step on failing health check or skipping gate |

Also advances **`CT-1b`** executable Local → Lite → Full parity for all Wave 0–4 Local-assigned jobs (baseline 16/17 incl. `status-answer`).

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md)
