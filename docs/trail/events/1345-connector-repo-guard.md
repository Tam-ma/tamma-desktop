---
schema: 1
kind: pr
pr: 1345
title: Central pre-network repository guard in tamma-connectors
date: 2026-12-28
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added a central pre-network repository guard in `crates/tamma-connectors/src/service/repo_guard.rs` enforced at compile time via a private `RepoGuardProof` token required by `Connectors::with_api`. Stored user-confirmed project repositories (`project_confirmed_repos`) and per-run consent records (`run_repo_consents`) in `connectors.sqlite` (schema v3), added `connector.project_repo.confirm`, `connector.project_repo.get`, and `connector.repo_consent.record`, disabled automatic HTTP redirects (`redirect::Policy::none()`) with `CONNECTOR.REPO.REDIRECT` on `3xx`, filtered GitHub Projects v2 reads/writes by item repository, restricted `connector.account.resources`, `connector.project_repo.confirm`, and `connector.repo_consent.record` to Desktop user-session peers in `tammad`, and added fake-GitHub zero-request + source-level contract tests (`crates/tamma-connectors/tests/repo_guard.rs`).

## What we learned
- Requiring an unforgeable `RepoGuardProof` parameter on `Connectors::with_api` turns any missing repository guard on a new forge read or write path into a compile error rather than a silent runtime oversight.
- Disabling automatic redirects (`redirect::Policy::none()`) on `HttpsTransport` prevents silently following same-origin repository rename or transfer redirects (`301`/`307`/`308`).
- Existing integration tests that called forge/issue/sync RPCs without a confirmed project repository immediately failed closed with `CONNECTOR.REPO.CONSENT_REQUIRED`, confirming default-deny behavior across all paths.

## Keep doing
- Gate every outbound connector path through `Connectors::with_api` with `RepoGuardProof`, and keep the source-level contract test asserting that `NonRepoService::` stays restricted to non-repository adapters.
- Enforce Desktop user-session capability in `tammad` for account resource discovery, project repository confirmation, and per-run consent recording.
