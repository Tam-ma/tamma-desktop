# Implementation Plan — Story D5-1: Tauri 2 Native Shell, Tray, Keychain & Updater

## Scope & Deliverable

Deliver the signed Tauri 2/React application host for macOS, Windows and Linux with secure typed IPC, single-instance/deep-link routing, shared daemon bootstrap and detach-on-close lifecycle, native menu/tray/notifications, OS-keychain brokering, signed staged updates/version leases, and resource/latency instrumentation. Include packaged three-OS lifecycle/update/security/performance tests; workspace surfaces land in later stories.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-1/D5-1-tauri-2-native-shell-tray-keychain-and-updater.md` — acceptance criteria and lifecycle/security boundaries.
- `docs/architecture/SYSTEM-DESIGN.md` — ADR-D1, native host layout, security, resource budgets and version leases.
- `docs/spec/PRODUCT-SPEC.md` — ≤180 MiB/≤40 MiB, cold-open and event-latency targets.
- D1-1 endpoint/bootstrap/protocol/version contracts and D1-5 deep-link/handoff route requirements.
- D2 daemon supervision/backup/migration and D3/D7 keychain/OAuth/pairing integration boundaries.
- Tauri 2 version/capability/updater/signing configuration already selected in the workspace manifests; confirm versions before adding plugins or dependencies.

## Design Decisions

- **D1 — Native host is a narrow broker, not a second backend.** Tauri commands route structured requests to `tammad` or OS services. Business/workflow/document logic stays in daemon; frontend receives DTOs/streams only.
- **D2 — UI process lifetime and daemon lifetime are independent.** Close/Quit UI detach. A separate daemon-stop command reports active work, requires confirmation/policy and drains safely. Tray availability never determines workflow survival.
- **D3 — One instance, one canonical endpoint.** Tauri single-instance forwarding handles app/deep-link invocations; D1-1 lock-recheck bootstrap handles daemon startup shared with CLI. No app-specific `TAMMA_HOME` or database connection.
- **D4 — Least-privilege Tauri capabilities and CSP.** Local bundled assets are default; no generic shell/fs/keychain access or arbitrary remote navigation. Preview content uses D5-5's isolated unprivileged path, not expanded global CSP.
- **D5 — Secrets terminate in native/daemon secret services.** Secure prompts may be native-hosted, but renderer receives completion/reference only. Generic Tauri command logging strips args/results by default for secret-bearing methods.
- **D6 — Update authentication and installation are separate stages.** Verify signature/hash/platform/channel/version and fully stage before scheduling. Preserve running version leases; UI restart and daemon migration are different update plans with explicit recovery points.
- **D7 — Resource telemetry reports the whole tree and components.** Native sampler attributes RSS to Tauri host, WebView/renderer/GPU children, `tammad`, TS bridge and provider processes. The ≤180 MiB gate includes all Desktop+daemon children under defined idle conditions; provider CLIs are separate metrics, not silently omitted from diagnostics.

## Implementation Steps

1. **Scaffold/confirm the Tauri 2 workspace host.** Use the workspace's selected Tauri/React/Vite versions and test tooling; define app ID, windows, typed command boundary, local asset loading, CSP/capability allowlist and WebView prerequisite diagnostics. Run a minimal packaged smoke before adding features.
2. **Implement single-instance and protocol registration.** Forward second-instance argv/URLs over Tauri single-instance IPC, register `tamma://` per installer/OS, validate with D1-5 parser, and route only allowed new/workflow/inbox/pair requests. Prevent privileged remote navigation.
3. **Integrate shared daemon client/supervisor.** Reuse `TAMMA_HOME`, endpoint ACL, lock-recheck spawn, health/protocol/migration status, reconnect/snapshot and receipts. Add native process/version-lease discovery and status UI; verify simultaneous CLI/Desktop cold starts.
4. **Implement window/UI/daemon lifecycle state machine.** Model launch/ready/background/close/reopen/Quit UI/daemon drain/stop/failure. Destroy or hide windows according to validated settings, unsubscribe active streams, retain daemon work, and restore state via cursor/snapshot. Add explicit busy/drain/force-policy confirmations only where required.
5. **Implement native menus/tray/notifications.** Add menu commands/focus/keyboard hooks, generic status tray, decision/workflow notification preferences and dedupe IDs, deep-link click routing, and Linux capability fallback. Keep content generic and user privacy controls persistent.
6. **Implement keychain/secure-auth broker.** Wire daemon/native Rust keychain APIs for macOS/Windows/Linux, secure OAuth/device/hidden-input windows, opaque credential references, cancellation/retry and secret-free diagnostics. Remove any renderer direct-secret/plugin path.
7. **Configure signing and installers.** Add macOS signing/notarization, Windows Authenticode, supported Linux package/update signing, architecture/channel metadata and installed version manifest. CI uses protected signing materials without exposing them to frontend/build logs; local dev uses clearly non-release signatures.
8. **Implement signed staged updater.** Poll configured channel non-blockingly, verify update signature/hash/size/version/platform, download resumably into staging, and prevent downgrade/replay. Build UI-only vs daemon-update plans, coordinate workflow-safe restart/backup/migration/reconnect, and preserve/restore previous lease on failure.
9. **Add native resource/latency telemetry.** Sample process-tree RSS/CPU and daemon/TS/provider components; measure cold-open milestones, project-list interactive, IPC commit-to-render markers and update resource behavior. Persist bounded redacted diagnostics and expose status/diagnostics drawer data.
10. **Harden renderer/native boundary.** Audit every capability/command argument/result, navigation/window-open handler, log/crash path, blob URL and deep link; add fuzz/injection/secret-canary tests and ensure no raw environment/token enters frontend state.
11. **Run packaged cross-platform verification.** Execute frontend/Rust fmt/clippy/test/typecheck/lint/build, installer/sign/update smoke, lifecycle/tray/notification/deep-link/keychain E2E, crash/migration/rollback tests and controlled performance baselines on macOS/Windows/Linux. Inspect final artifacts/process trees rather than testing only development mode.

## Data/Schemas

```text
DesktopLifecycleState =
  starting | connecting | ready | background | closing |
  detached | daemon_draining | daemon_stopping | failed

DesktopInstallationManifest {
  appVersion, daemonVersion, protocolMin, protocolMax,
  channel, platform, architecture, appLeasePath, daemonLeasePath,
  installId, previousLeasePath?, updatePublicKeyId
}

DesktopUpdatePlan {
  updateId, kind: ui_only | daemon_coordinated,
  fromVersion, toVersion, artifactSha256, artifactBytes,
  stagedAt, activeWorkflowIds, requiresBackup, requiresMigration,
  state: verified | staged | awaiting_safe_restart | applying | completed | failed | rolled_back
}

DesktopResourceSample {
  observedAt, totalDesktopDaemonRssBytes,
  components: [{ kind: tauri|webview|gpu|tammad|ts_bridge|provider,
                 processId, rssBytes, cpuPercent }]
}
```

Window bounds/preferences contain no message/prompt/secret content and may live in daemon config projection. Update/private signing keys never appear in app state; only public key IDs/metadata ship. Installation manifests and leases are native-owned, not renderer-writable.

## Events

- `DESKTOP.INSTANCE.STARTED|FORWARDED|READY|CLOSED|QUIT` — app instance/version/window lifecycle, no workflow stop implication.
- `DAEMON.BOOTSTRAP.*`, `DAEMON.DRAIN.REQUESTED|STOPPED|FAILED` — shared daemon state, active workflow count and safe reason.
- `DESKTOP.NOTIFICATION.REQUESTED|SENT|DEDUPLICATED|OPENED` — generic kind/event/workflow ID and preference state.
- `UPDATE.CHECKED|VERIFIED|STAGED|APPLYING|COMPLETED|FAILED|ROLLED_BACK` — channel/version/hash/plan/recovery, no signing secret.
- `SECRET.REAUTH.COMPLETED|FAILED` uses existing provider/integration events with opaque references only.
- `DESKTOP.ROUTE.*` and `SESSION.*` remain D1-5 canonical.

## TDD Test Plan

- **Lifecycle state-machine tests** — close last window, Quit UI, reopen, daemon drain/stop/cancel/failure, active workflows/decisions survive UI exit, stream cleanup and snapshot reattach.
- **Concurrency/process integration** — second app forward, simultaneous CLI/Desktop cold start against temp home, one daemon/database writer, protocol mismatch and stale endpoint recovery.
- **Capability/security static and runtime tests** — minimum Tauri ACL/CSP, arbitrary command/fs/keychain calls denied, remote navigation rejected, deep-link/argv injection, blob URL boundaries and canary secrets absent from renderer/log/crash/notification.
- **Native menu/tray/notification tests** — platform-supported commands/status/preferences/dedupe/click route and Linux unsupported fallback; no prompt/code payload in native notifications.
- **Keychain E2E** — macOS Keychain, Windows Credential Manager, Linux Secret Service test backends; OAuth/device/hidden-input cancellation/retry, opaque renderer result and no secret process args/Tauri logs.
- **Signature/installer matrix** — valid signed package, untrusted/invalid signature, wrong platform/architecture/channel, downgrade/replay, truncated/hash-mismatched artifact, partial staging and no in-use overwrite.
- **Update E2E** — UI-only while workflow runs, daemon coordinated checkpoint/backup/migration/reconnect, active workflow continuity, migration failure rollback, old/new CLI protocol handling and usable previous lease.
- **Performance harness** — defined idle/warm-up state, full process-tree RSS ≤180 MiB and daemon ≤40 MiB, cold-open ≤1 s p95, committed-event-to-render ≤50 ms p95; publish component metrics and fail controlled regressions on each OS.
- **Packaged smoke** — actual installer/app rather than dev server for all core lifecycle/deep-link/update tests; standard frontend/Rust/workspace checks pass.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — secure three-OS Tauri shell | Steps 1, 10 | Packaged WebView smoke + capability/CSP audit |
| 2 — one app/daemon/shared state | Steps 2–3 | Second-instance and CLI/Desktop concurrency integration |
| 3 — detach-on-close/explicit stop | Step 4 | Lifecycle state-machine + running-workflow survival E2E |
| 4 — native menu/tray/notifications | Step 5 | OS feature/dedupe/deep-link/privacy/fallback tests |
| 5 — keychain outside WebView | Steps 6, 10 | Three-OS secret-flow and renderer/log leak tests |
| 6 — authenticated installers/updates | Steps 7–8 | Signature/platform/hash/downgrade/tamper matrix |
| 7 — safe version-lease update/recovery | Step 8 | UI/daemon update, workflow continuity and rollback E2E |
| 8 — validated single-instance deep links | Step 2 | Route/injection/confirmation/single-instance tests |
| 9 — enforced performance budgets | Step 9 | Three-OS packaged process-tree/latency harness |
| 10 — packaged lifecycle/security quality | Step 11 | Full three-OS E2E and standard build/test checks |

## Risks & Mitigations

- **Closing the app kills autonomous work.** Mitigation: explicit independent UI/daemon state machines, separate labels/commands and real running-workflow close/quit tests.
- **WebView children push idle RSS over budget unnoticed.** Mitigation: whole-tree native sampling with component attribution on packaged builds, defined idle conditions and per-OS regression gates.
- **Updater replaces a running daemon or corrupts migrated state.** Mitigation: version leases, staging, coordinated backup/checkpoint/migration and rollback E2E; never overwrite active binaries.
- **Tauri capabilities expose shell/fs/keychain to compromised renderer content.** Mitigation: narrow typed commands, restrictive CSP/local assets, no generic plugins, security scans and adversarial deep-link/content tests.
- **Signing/update credentials leak in CI.** Mitigation: protected platform signing jobs, no frontend access, redacted logs and test signing isolated from release identities.
- **Linux tray/notifications/updaters vary by environment.** Mitigation: enumerate supported package/desktop combinations, capability detection and honest fallback rather than silent no-op success.
- **Cold-open tests pass only on a warm development server.** Mitigation: measure signed installed artifacts after controlled cold start, record p95 and component timings on controlled CI hosts.
