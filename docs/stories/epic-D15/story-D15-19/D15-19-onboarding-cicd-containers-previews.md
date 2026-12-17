# Story D15-19: Onboarding, CI/CD Pipelines, Containers, Artifacts & Preview Environments

**Wave:** 5 (DevOps, SRE & Infrastructure) · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **DevOps engineer setting up and maintaining builds, pipelines, and containers**,  
I want unified project onboarding across all tiers plus Full flows for CI/CD setup, CI optimization, toolchain upgrades, artifact signing/publishing, container images, and PR preview environments,  
So that every project gets fast, reproducible, scanned builds and deploys.

## Scope

- **`new-project` (Local · Lite · Full — unifies D14 `new-project` + SaaS `project-setup`):**
  - Local `adl.new-project` (`orchestrator` probes + local `repo-hygiene`); Lite `lite-new-project` (adds `tech_writer` starter `AGENTS.md` + branching); Full `new-project` (adds `devops` fresh-clone dev-setup check + CI check, zero weekly cron).
- **`pipeline-setup` (Full):** Design CI/CD pipeline (`devops`: build → test → scan → package → deploy per env) → PR → run on test commit (`tester`) → merge gate → re-check hosting coverage.
- **`ci-health` (Full):** Bring SaaS `ci-health` to Desktop cell; add `ci-only-debug` stage (CI vs. local env diff), call `revert` workflow instead of inline revert, and record main-branch coverage trend.
- **`ci-maintenance` (Full):** Measure CI durations & cache hits (`devops`) → edit CI / add format check → prove median duration drop (`tester`) → merge gate.
- **`toolchain-upgrade` (Full):** Detect runtime/SDK/CI image versions (`devops`) → bump & fix breakage (`devops`, `developer`) → verify CI green (`tester`) → PR.
- **`artifact-publish` (Full):** On release tag: reproducible build (`devops`) → scan (`pentester`) → sign & provenance (`devops`) → push to registry & record digest on release; `retention` mode prunes old undeployed artifacts.
- **`container-image` (Full):** Modes `write` / `slim` / `base-update`: baseline image size & CVEs → edit multi-stage non-root Dockerfile (`devops`) → build & image scan (`pentester`) → prove size & CVE delta (`tester`) → PR.
- **`preview-env` (Full):** PR opened/updated → deploy isolated env (`devops`) → smoke test (`tester`) → post URL (`orchestrator`); PR closed/merged → tear down (`devops`).

## Acceptance Criteria

1. `new-project` satisfies `Local < Lite < Full` purpose nesting with zero weekly cron schedules.
2. `ci-maintenance` and `container-image` attach computed before/after timing, size, and CVE delta proofs.
3. `artifact-publish` records signed artifact digests on the release and `retention` never deletes a currently deployed digest.
4. `preview-env` tears down the environment automatically on PR close or merge.

## Contract Test

- **`wave5_onboarding_cicd_containers_contract` (all 3 repos):** Asserts `new-project` nesting across Local/Lite/Full; tests `container-image` and `ci-maintenance` computed delta receipts; verifies `devops`/`pentester`/`tester` `executed_role` and `Studio` seed round-trip (`CT-6`).

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · D14-5
