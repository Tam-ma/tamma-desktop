# Story D15-19: Onboarding, CI/CD, Containers, Artifacts & Preview Environments

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`new-project` (Local/Lite/Full — unifies D14 `new-project` + SaaS `project-setup`):** Local `adl.new-project` (probes + hygiene); Lite `lite-new-project` (+ `tech_writer` starter `AGENTS.md` + branching); Full `new-project` (+ `devops` fresh-clone dev-setup & CI check; zero weekly cron).
2. **`pipeline-setup`, `ci-health`, `ci-maintenance`, `toolchain-upgrade` (Full):** Design & verify CI/CD PR (`pipeline-setup`); add `ci-only-debug`, `revert` call, and main coverage trend (`ci-health`); prove median CI duration drop (`ci-maintenance`); runtime/CI image upgrade PR (`toolchain-upgrade`).
3. **`artifact-publish`, `container-image`, `preview-env` (Full):** Reproducible build → `pentester` scan → sign & push digest + `retention` cleanup (`artifact-publish`); `write`/`slim`/`base-update` Dockerfile with size & CVE delta (`container-image`); per-PR preview deploy, smoke, URL post, and auto-teardown on close (`preview-env`).

## Evidence & Contract Test (`CT-1b` 100% Local-Assigned Parity)

| Job | Measurable result | Failure case |
|---|---|---|
| `new-project` | Local probes + hygiene; Lite adds `AGENTS.md` + branching; Full adds `devops` fresh-clone dev-setup & CI check with zero weekly cron | Creating any weekly cron or missing starter setup on Lite/Full |
| `pipeline-setup` | CI/CD pipeline PR passes live test run on forge | Merging an unverified pipeline config that fails first CI run |
| `ci-health` | Failed main build triggers `ci-only-debug` / `revert` path and records main coverage trend | Ignoring red main build or fabricating coverage trend |
| `ci-maintenance` | Computed before/after median CI duration delta shows measurable speedup with green tests | Claiming speedup without measured before/after timings or disabling tests |
| `toolchain-upgrade` | Runtime/CI image upgrade PR builds and passes full test matrix | Merging upgrade with skipped matrix jobs or broken lockfile |
| `artifact-publish` | Reproducible build passes `pentester` scan, signs & pushes digest; `retention` prunes only unreferenced old digests | Publishing unsigned/unscanned artifact or deleting a currently deployed digest |
| `container-image` | `write`/`slim`/`base-update` Dockerfile emits computed image-size and CVE deltas, non-root user | Shipping a root user, unreduced critical CVEs, or missing size/CVE proof |
| `preview-env` | Per-PR preview deploys, passes smoke, posts URL, and tears down cleanly on PR close | Leaking preview resources after PR close or skipping smoke check |

Also runs **`CT-1b`** confirming **100%** of Local-assigned jobs (baseline 17/17 incl. `status-answer`) have executable Lite and Full counterparts.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · D14-5 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
