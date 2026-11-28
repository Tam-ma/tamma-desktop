# Story D5-1: Tauri 2 Native Shell, Tray, Keychain & Updater

Status: drafted

## User Story

As a **single-machine developer installing TammaDesktop**,
I want a signed Tauri 2 app on macOS, Windows, and Linux that supervises/connects to `tammad`, detaches on close, integrates native menus/tray/notifications/keychain/deep links, and updates safely,
So that I get a fast low-memory native workspace without manually managing the daemon or risking running workflows and credentials during app lifecycle/update operations.

## Priority

P0 — This is the installable, secure Desktop foundation and the host for every D5 surface and D1-5 handoff. Lifecycle or updater mistakes can stop work, duplicate daemons, or compromise user trust.

## Scope

- Build the **Tauri 2 native host + Svelte 5 (Runes) frontend shell** (`bits-ui` v1+, `shadcn-svelte` v1+, `paneforge` v1+, `@tanstack/svelte-virtual`, Tailwind v4, `tauri-specta`) for macOS, Windows, Linux with single-instance routing and `tamma://` registration.
- Implement a **singleton multiplexed Rust→Svelte 5 IPC store** with 16 ms/30fps event batching (zero per-component orphan `listen()` leaks) and mandatory virtualized list architecture.
- Implement shared daemon discovery/bootstrap/supervision, detach-on-close, explicit stop semantics, native menu/tray/notifications, and secure keychain brokering.
- Add signed installers, update-signature verification, staged updates, version leases, coordinated daemon restart/migration and rollback reporting.
- Instrument cold-open, full-process-tree idle RSS, local IPC/render latency, and WebView security baselines.

Out of scope: workspace project/inbox/canvas features (D5-2+), mobile pairing cryptography (D7), provider account internals (D3), and requiring a system-wide privileged background service.

## Acceptance Criteria

1. **The Tauri 2 + Svelte 5 shell runs on all target OSes.** Signed development/release hosts load the local Svelte 5 bundle in WKWebView, WebView2 and WebKitGTK, apply a restrictive CSP/capability allowlist, expose only typed `tauri-specta` commands + one singleton multiplexed event stream (16 ms batching, zero uncleaned per-component `listen()` calls), and provide no generic frontend filesystem/shell/keychain plugin. Unsupported WebView/runtime prerequisites produce actionable installation diagnostics.
2. **One app instance and one daemon are shared.** Launching a second app/deep link forwards to the existing instance. Desktop uses D1-1 endpoint/bootstrap/protocol logic, participates in concurrent startup locking, and never starts a second daemon or opens SQLite. CLI and Desktop concurrently converge on the same `TAMMA_HOME`, database and daemon instance.
3. **Close/quit detaches without stopping work.** Closing the last window destroys or hides the WebView according to validated lifecycle settings while workflows/providers/approvals continue in `tammad`. Quitting the Desktop UI likewise does not imply daemon stop. **Stop Tamma daemon** is a separate confirmed, governed, drain-aware action with honest busy-workflow reporting; reopening reattaches from snapshot/cursor.
4. **Native menu, tray and notifications are useful and safe.** Menus expose Open, New Workflow, Inbox, Command Palette, Settings, Open in terminal, Quit UI and daemon controls where supported. Tray status distinguishes active/waiting/decision/error without leaking prompt/code content. Native notifications are user-configurable, deduplicated by decision/workflow event ID, and click through validated deep links to the exact surface; unsupported tray/Linux environments get an honest fallback.
5. **Keychain operations remain outside the WebView.** OS Keychain, Windows Credential Manager and Linux Secret Service access is implemented through daemon/native Rust services. Desktop secure-entry/OAuth windows pass credentials through an approved privileged channel directly to the secret service; frontend JavaScript receives only opaque references/status, and no secret appears in Tauri IPC logs, URLs, renderer state, notifications or crash reports.
6. **Installers and updates are authenticated.** macOS app/installer is code-signed/notarized, Windows installer/app is Authenticode-signed, and Linux packages/update metadata use supported package/update signatures. Tauri update artifacts also verify the configured update-signature public key, version/channel, platform, hash and size before staging. Missing/invalid signatures, rollback attacks, wrong architecture and partial downloads fail closed without changing the running installation.
7. **Updates preserve running state and version leases.** Downloads/staging do not overwrite binaries in use by Desktop, CLI, daemon or provider leases. UI-only updates restart the shell safely; daemon updates coordinate checkpoint/drain, verified state backup/migration and protocol-compatible reconnect. Failure/rollback leaves a usable previous version and explicit status; active workflows are never silently killed or duplicated.
8. **Deep links use single-instance validated routing.** OS `tamma://` registration forwards new/workflow/inbox/pair routes to the existing app and D1-5 parser. External new links open confirmation rather than execute; no URL can load remote privileged frontend content, invoke shell/keychain, or include credentials.
9. **Performance budgets are measured release gates.** After defined warm-up/idle conditions, the full Desktop process tree—including WebView/renderers and `tammad`, excluding separately reported external provider CLIs—uses ≤180 MiB idle RSS; daemon-only idle remains ≤40 MiB; cold open to interactive project list is ≤1.0 s p95; committed daemon-event-to-render is ≤50 ms p95. CI records each process/component separately on all three OS families and fails regressions against controlled baselines.
10. **Packaged lifecycle/update E2E passes.** Real signed-test/notarized-release smoke covers cold start with stopped/running daemon, CLI concurrency, close/reopen/quit/stop, tray/notification/deep link, secure credential flow, update success/tamper/rollback, migration failure and reconnect. Standard frontend/Rust checks pass with no high-severity Tauri capability/CSP violations.

## Dependencies

- **Prerequisite:** D1-1 client/bootstrap/version-lease contracts; D2 daemon/store/process supervision; D5 workspace frontend/build conventions.
- **Integration:** D1-5 deep links/handoff and D3/D7 secure provider/device credential flows.
- **Feeds:** Every D5 surface and signed release distribution.

## Estimated Effort

7–9 days

## Dev Notes

- Distinguish **Quit UI** from **Stop daemon** in labels and telemetry. A user should never have to infer whether autonomous work will continue.
- Idle RSS needs a reproducible condition: project list open, no active turn/terminal/preview/device stream, caches warmed, and provider processes excluded but separately reported. Do not average away WebView child processes.
- Code signing and update-manifest signing solve different threats; require both where the platform supports them.
- Native notifications contain generic status only. The full prompt/diff remains behind local same-user IPC after the app opens.
- Linux desktop variability is real: gate signing/install/update behavior per supported package format and degrade tray/notification features honestly rather than declaring unsupported desktops fully equivalent.
