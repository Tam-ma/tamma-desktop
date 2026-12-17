# Story D15-19: Onboarding, CI/CD, Containers, Artifacts & Preview Environments

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`new-project` (Local/Lite/Full — unifies D14 `new-project` + SaaS `project-setup`):** Local `adl.new-project` (probes + hygiene); Lite `lite-new-project` (+ `tech_writer` starter `AGENTS.md` + branching); Full `new-project` (+ `devops` fresh-clone dev-setup & CI check; zero weekly cron).
2. **`pipeline-setup`, `ci-health`, `ci-maintenance`, `toolchain-upgrade` (Full):** Design & verify CI/CD PR (`pipeline-setup`); add `ci-only-debug`, `revert` call, and main coverage trend (`ci-health`); prove median CI duration drop (`ci-maintenance`); runtime/CI image upgrade PR (`toolchain-upgrade`).
3. **`artifact-publish`, `container-image`, `preview-env` (Full):** Reproducible build → `pentester` scan → sign & push digest + `retention` cleanup (`artifact-publish`); `write`/`slim`/`base-update` Dockerfile with size & CVE delta (`container-image`); per-PR preview deploy, smoke, URL post, and auto-teardown on close (`preview-env`).

## Evidence & Contract Test (`CT-1b` Full Local Parity: 16/16)

- **Measurable result:** `CT-1b` now asserts **16/16** Local jobs have executable Lite and Full counterparts; `ci-maintenance` & `container-image` report computed before/after timing/size/CVE deltas; `artifact-publish` records signed digest; `preview-env` confirms teardown on PR close.
- **Failure cases:** Any weekly cron created by `new-project`, `artifact-publish(retention)` deleting a currently deployed digest, `container-image` shipping a root user or unreduced CVEs, or `preview-env` leaking a closed PR's environment fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · D14-5 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
