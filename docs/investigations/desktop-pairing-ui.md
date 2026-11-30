# Investigation: Tamma Desktop Mobile Pairing & Devices UI

## Scope & Ownership
- Worktree: `/Users/mahmouddarwish/Code/TammaDesktop-mobile` (branch `feat/mobile-companion-live`).
- Owned paths: `apps/desktop/**` and `docs/investigations/desktop-pairing-ui.md`.
- Goal: Replace the placeholder `"Mobile pairing arrives with epic D7."` notice with a complete Settings → Devices experience backed by real `tammad` Saqr JSON-RPC methods, live DCB events, local/relay transport toggles, QR pairing with 5-minute countdown and 4-character SAS approval, paired device management with confirmed revocation, `tamma://pair` deep-link routing, WCAG AA/AAA theme compliance, EN/AR i18n, and Vitest + Rust unit tests.

---

## Codebase Evidence

### 1. Daemon Saqr JSON-RPC Methods & Wire Shapes
Source: `crates/tamma-saqr/src/service.rs`, `crates/tammad/src/ipc/saqr.rs`, `crates/tamma-saqr/src/qr.rs`, `crates/tamma-saqr/src/sas.rs`, `crates/tamma-saqr/src/error.rs`.

- **Method dispatch**: `crates/tammad/src/ipc/router.rs:493` routes `super::saqr::handles(m)` to `crates/tammad/src/ipc/saqr.rs:219-237`, which lazily opens `tamma_saqr::Saqr` (`saqr.rs:197-211`) and calls `Saqr::call(&method, raw)`.
- **Registered methods**: `crates/tamma-saqr/src/service.rs:193-211` and `441-469`:
  - `saqr.status` / `remote.status` (`service.rs:444, 509-562`):
    - Params: `{}`
    - Result: `{ protocol, hostId, signingFingerprint, noiseFingerprint, bundle, identityEpoch, routingEpoch, allowlistGeneration, routes: [{ kind, address, healthy, latencyMs, lastProbeMs }], activeRoute, routeGeneration, sessions, devices: { active, revoked, repairRequired, pending }, remotePty }`.
  - `saqr.host.bundle` (`service.rs:445`):
    - Params: `{}`
    - Result: `{ v, hostId, signingKey, noiseKey, signature }`.
  - `device.pair.start` (`service.rs:446, 628-683`):
    - Params: `{ ttlMs?: number }` (clamped to `10_000..=PAIRING_TTL_MS`, where `PAIRING_TTL_MS = 5 * 60_000` in `crates/tamma-saqr/src/qr.rs:17`).
    - Result: `{ invitationId, uri, expiresAt, ttlMs, hostId, signingFingerprint, noiseFingerprint, bundle }`.
    - `uri` format (`qr.rs:4, 74-94`): `tamma://pair?v=1&host=<hostId>&hfp=<b64url43>&nfp=<b64url43>&inv=<token>&exp=<unixMs>&r=<percent-encoded hints>`.
  - `device.pair.pending` (`service.rs:447, 878-899`):
    - Params: `{}` (also expires stale pending rows first via `expire_pending()`).
    - Result: `{ pending: [{ requestId, deviceId, label, platform, jktPrefix, sas, expiresAt, requestedAt }] }`.
  - `device.pair.approve` (`service.rs:448, 901-1031`):
    - Params: `{ requestId: string, sas?: string }`. If `sas` is passed and mismatches, the daemon transitions the request to `sas_mismatch`, emits `DEVICE.PAIRING.REJECTED` with `reason: "sas-mismatch"`, and returns `PAIRING.SAS_MISMATCH` (`error.rs:111`).
    - Result: `{ deviceId, status: "active", generation, label, allowlistGeneration, relay }`.
  - `device.pair.reject` (`service.rs:449, 1087-1118`):
    - Params: `{ requestId: string }`.
    - Result: `{ requestId, deviceId, status: "rejected" }`.
  - `device.list` (`service.rs:450, 1120-1144`, `device_json` at `306-323`):
    - Params: `{}`
    - Result: `{ devices: [{ deviceId, label, platform, jkt, noiseFingerprint, generation, status, approvedAt, revokedAt, lastSeenAt, envelopeEpoch, pushEnabled, repairRequired, activeSessions }] }`.
    - `status` values: `"active"`, `"revoked"`, `"repair_required"` (`service.rs:1844-1856`).
  - `device.revoke` (`service.rs:451, 1566-1621`):
    - Params: `{ deviceId: string }`.
    - Result: `{ deviceId, status: "revoked", generation, fencedGeneration, sessionsClosed, pushStopped, purgePlan }` (or `alreadyRevoked: true`).
- **SAS specification** (`crates/tamma-saqr/src/sas.rs:12-70`):
  - 4-character Crockford base32 string (`0123456789ABCDEFGHJKMNPQRSTVWXYZ`, excluding `I`, `L`, `O`, `U`), derived from SHA-256 over the canonical transcript.
- **Error codes** (`crates/tamma-saqr/src/error.rs:97-166`):
  - Prefixed with `SAQR.`, `PAIRING.`, `NOISE.`, `FRAME.`, `DPOP.`, `DEVICE.`, `ENVELOPE.`, `REMOTE.`, `BACKUP.`.

### 2. Mobile Transport Spec & Config Keys
Source: `docs/spec/MOBILE-TRANSPORT.md` (commit `689ace7`), `crates/tamma-threads/src/catalog.rs`, `apps/desktop/src/lib/stores/daemon.svelte.ts:196-220`.

- `docs/spec/MOBILE-TRANSPORT.md:5` confirms `device.pair.start {}` returns `uri`, `bundle`, `expiresAt` (Unix ms), and `invitationId`, advertising LAN WebSocket (`ws://<lan-ip>:<port>/saqr`) and Cloudflare relay (`wss://tamma-relay.tamma.workers.dev/v1/hosts/<signing-jwk-thumbprint>/connect`) route hints.
- `docs/spec/MOBILE-TRANSPORT.md:18` confirms only local IPC may call `device.pair.approve` after SAS comparison.
- Local daemon settings are stored under the `remote` config section (`crates/tamma-threads/src/config/mod.rs:31`) and served live by Astra's gateway via `remote.config.get` / `remote.config.set` (`crates/tammad/src/ipc/saqr.rs:34`, `crates/tammad/src/ipc/gateway/mod.rs:32-118`), which validates `relay.url`, writes `config.set_local { path: "remote", value: cfg }`, and immediately wakes `host.settings_changed.notify_one()` so the LAN listener and relay client reconfigure immediately:
  - `remote.lan.enabled` (boolean; default `false`, `bind: 0.0.0.0`, `port: 47321`) — allow phones on local network.
  - `remote.relay.enabled` (boolean; default `false`) — use Tamma relay when away.
  - `remote.relay.url` (string; default `"https://tamma-relay.tamma.workers.dev"`) — optional relay endpoint override.
  - The desktop store uses `remote_config_get` / `remote_config_set` as primary and falls back to `config_resolve` / `config_set_local` (`remote.lan.enabled`, `remote.relay.enabled`, `remote.relay.url`) if connected to an older daemon without `remote.config.*`.

### 3. Tauri Host Bridge & Event Plumbing
Source: `apps/desktop/src-tauri/src/daemon_ops.rs`, `apps/desktop/src-tauri/src/daemon_link.rs`, `apps/desktop/src/lib/ipc/tauri-transport.ts`, `apps/desktop/src/lib/stores/daemon.svelte.ts`, `apps/desktop/src/lib/stores/projection.ts`.

- **Closed typed RPC bridge (`daemon_ops.rs`)**:
  - `apps/desktop/src-tauri/src/daemon_ops.rs:71-551` defines `DaemonOp` with `#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]`.
  - None of `saqr.*`, `device.*`, or `remote.*` are currently in `DaemonOp` (only `device_session_resume` for D11 exists at line 485).
  - We must add narrow typed variants (`saqr_status`, `remote_status`, `saqr_host_bundle`, `device_pair_start`, `device_pair_pending`, `device_pair_approve`, `device_pair_reject`, `device_list`, `device_revoke`) to both `src-tauri/src/daemon_ops.rs` and `src/lib/ipc/daemon-ops.ts`.
  - `daemon_ops.rs:1876-1896` currently only surfaces `BRAIN_CODE_FAMILIES` (`ENTITLEMENT.`, `WORKFLOW.`, `CELL.`, `BRAIN.`) in `client_error()`. Adding `PAIRING.`, `DEVICE.`, `REMOTE.`, and `SAQR.` preserves structured Saqr error codes cleanly for the UI.
- **Single multiplexed event subscription (anti-leak rule #1)**:
  - `apps/desktop/src-tauri/src/daemon_link.rs:527-587` hydrates and opens a single `events.subscribe` against `tammad`, forwarding all committed DCB events on `tammad:events` (`BridgeEvent::Events`).
  - `apps/desktop/src/lib/ipc/tauri-transport.ts:15-27` is the ONLY file allowed to call `listen()` (enforced by `apps/desktop/src/lib/anti-leak.test.ts:93-98`).
  - `apps/desktop/src/lib/stores/daemon.svelte.ts:110` batches events into `applyBatch` → `applyStoredEvents` (`projection.ts:653-663`).
  - **Critical finding from reading `crates/tamma-saqr/src/service.rs:834-839`**:
    - `DEVICE.PAIRING.REQUESTED` emits `{ device_id, status: "pending", requestId, label, platform, jktPrefix, requestedAt }` — it intentionally omits `sas` and `expiresAt` because DCB events are content-free.
    - The 4-character `sas` and `expiresAt` are returned by `device.pair.pending` (`service.rs:886-895`).
    - Therefore, our event-driven design uses **zero polling loops**: `projection.ts` folds all `DEVICE.*` and `REMOTE.*` events (`DEVICE.PAIRING.REQUESTED`, `DEVICE.PAIRING.APPROVED`, `DEVICE.PAIRING.REJECTED`, `DEVICE.PAIRING.EXPIRED`, `DEVICE.SESSION.STARTED`, `DEVICE.ACCESS.REVOKED`, `DEVICE.ACCESS.RESTORED`, `REMOTE.ROUTE.SELECTED`, `REMOTE.INVITATION.CREATED`) into `DaemonState` and bumps a reactive signal / emits an effect on `DEVICE.PAIRING.REQUESTED` so the store triggers a single `device.pair.pending` fetch to obtain the SAS code immediately when a phone submits a pairing handshake.

### 4. Existing Settings Hub, Deep Links, Themes & i18n
- **Settings hub**: `apps/desktop/src/lib/components/settings/SettingsView.svelte:28-51` renders a 3-group sidebar (`Desktop`, `Tools`, `Optional account`) with search and arrow-key focus navigation.
  - Note: `apps/desktop/src/lib/components/__tests__/settings.test.ts:28-31` tests `providers` → `ArrowDown` → `general`. Placing `"devices"` in the `"Desktop"` group after `"projects"` (or `"notifications"`) preserves that test invariant while keeping Devices prominent in Settings.
  - `apps/desktop/src/lib/stores/ui.svelte.ts:17` defines `SettingsSection`. Adding `"devices"` integrates seamlessly with `SettingsView.svelte` and `CommandPalette.svelte`.
- **Deep link `pair` route**:
  - `apps/desktop/src-tauri/src/deep_link.rs:120-122, 420-429` parses `tamma://pair?session=<id>` into `DeepLinkRoute::Pair { session_id }`.
  - `apps/desktop/src/lib/app-effects.ts:81-83` currently shows `ui.notice = { level: "info", message: "Mobile pairing arrives with epic D7." }`.
  - Replacing this with `ui.openPairing(r.sessionId)` opens Settings → Devices directly (never toggling closed if already open) and triggers the pairing flow.
- **Themes & WCAG contrast gate**:
  - `apps/desktop/src/app.css:9-148` defines Quiet Studio 2.0 tokens across `dark` (`@theme`), `light` (`:root[data-theme="light"]` and `@media (prefers-color-scheme: light)`), and `high-contrast` (`:root[data-theme="high-contrast"]`).
  - `apps/desktop/src/lib/themes.test.ts:47-107` enforces >=4.5:1 text contrast and >=3:1 UI contrast in dark/light, and >=7:1 AAA contrast in high-contrast. Any new color token (such as SAS display surface/text/border) will be defined in all four theme blocks and gated in `themes.test.ts`.
- **i18n parity gate**:
  - `apps/desktop/src/lib/i18n/catalog.en.ts` and `catalog.ar.ts` must define identical keys, identical placeholders, and real Arabic translations (enforced by `apps/desktop/src/lib/i18n/i18n.test.ts:15-41`).

### 5. T3 Code Settings References
Source: `/Users/mahmouddarwish/Code/t3code/apps/web/src/components/settings/` and `ui/qr-code.tsx`.
- `settingsLayout.tsx:213-265, 313-583`: Grouped settings sections (`section` + header + bordered rounded container with divided rows, title/description on the left, control on the right).
- `ConnectDeviceApprovalSettings.tsx:67-182`: Pending approval rows showing monospace verification code with "Approve only if the device in front of you shows this code", Deny/Approve actions, paired device rows with name, approval date, and Revoke button, and clean empty state.
- `AuthorizedClientsSettings.tsx:408-587`: Inline QR panel with white quiet-zone container (`rounded-xl bg-white p-3`), countdown label, copyable URI, and device connection dot + metadata row.
- `RevokeConnectDeviceDialog.tsx:27-117`: Explicit `AlertDialog` confirmation before revoking device access.
- `ui/qr-code.tsx:22-81` & `packages/shared/src/qrCode.ts`: Uses Project Nayuki's MIT-licensed TypeScript QR Code generator (`QrCode.encodeText`, single SVG `<path>` with `shape-rendering="crispEdges"`). No QR library is currently in `pnpm-lock.yaml`; vendoring Nayuki's MIT-licensed generator under `apps/desktop/src/lib/devices/qrcodegen.ts` keeps zero external runtime dependencies, stays strictly within `apps/desktop/**`, avoids lockfile conflicts with parallel agents, and renders crisp SVGs cleanly in WebView and Vitest/jsdom.

---

## Implementation Plan

1. **Tauri & TS IPC (`apps/desktop/src-tauri/src/daemon_ops.rs`, `apps/desktop/src/lib/ipc/daemon-ops.ts`, `apps/desktop/src/test/fixtures/demo-ops.ts`)**:
   - Add the 9 typed Saqr/device ops + validation + Saqr error-code passthrough + Rust unit tests.
   - Add honest empty-state handlers in `demo-ops.ts` (never fake paired devices).
2. **Domain Model, Projection, Store & Effects (`apps/desktop/src/lib/devices/model.ts`, `apps/desktop/src/lib/ipc/types.ts`, `apps/desktop/src/lib/stores/reducer.ts`, `apps/desktop/src/lib/stores/projection.ts`, `apps/desktop/src/lib/stores/daemon.svelte.ts`, `apps/desktop/src/lib/stores/ui.svelte.ts`, `apps/desktop/src/lib/app-effects.ts`)**:
   - Define strongly-typed device, pending request, invitation, route, and remote transport settings interfaces and defensive normalizers.
   - Fold `DEVICE.*` and `REMOTE.*` events in `projection.ts`; emit a `device_pairing_requested` effect so the UI refreshes `device.pair.pending` once on demand without polling.
   - Wire `tamma://pair` deep-link route in `app-effects.ts` to `ui.openPairing(r.sessionId)`.
3. **QR Code Generator & SVG Component (`apps/desktop/src/lib/devices/qrcodegen.ts`, `apps/desktop/src/lib/components/settings/devices/QrCodeSvg.svelte`)**:
   - MIT-licensed Project Nayuki encoder + crisp SVG component with guaranteed `#000000` on `#ffffff` quiet zone across all themes.
4. **Settings → Devices UI (`apps/desktop/src/lib/components/settings/DevicesSettingsPanel.svelte`, `apps/desktop/src/lib/components/settings/SettingsView.svelte`, `apps/desktop/src/lib/components/shell/CommandPalette.svelte`)**:
   - Modeled on T3 Code's grouped settings layout and `ConnectDeviceApprovalSettings` / `AuthorizedClientsSettings`:
     - Access & transport section (`remote.lan.enabled`, `remote.relay.enabled`, `remote.relay.url` when relay is on, plus active route info).
     - Pair a phone flow (`device.pair.start`, QR code, 5-minute countdown, expiry & regenerate, URI copy).
     - Pending requests section with prominent 4-character SAS code display + Approve / Reject buttons.
     - Paired devices list (name, platform, paired date, last seen, active session status, repair-required badge, Revoke with `bits-ui` `AlertDialog` confirmation) and real empty state.
5. **Theme Tokens & i18n (`apps/desktop/src/app.css`, `apps/desktop/src/lib/themes.test.ts`, `apps/desktop/src/lib/i18n/catalog.en.ts`, `apps/desktop/src/lib/i18n/catalog.ar.ts`)**:
   - Add dedicated high-contrast-verified SAS display tokens (`sas-surface`, `sas-fg`, `sas-border`) in all 4 CSS theme blocks and enforce contrast ratios in `themes.test.ts`.
   - Add complete EN and AR catalog entries for every Devices / Pairing string.
6. **Tests & Gates**:
   - Unit tests: QR matrix encoding, normalizers, countdown formatting, reducer/projection for all `DEVICE.*` / `REMOTE.*` events, `pair` deep-link effect handling.
   - Component tests: empty state, toggles persisting `remote.lan.enabled` / `remote.relay.enabled` / `remote.relay.url`, QR + 5-min countdown + expiry, live `DEVICE.PAIRING.REQUESTED` → SAS display → Approve/Reject, paired device list + confirmed Revoke, and `tamma://pair` deep-link activation.
   - Gates: `cargo test` in `apps/desktop/src-tauri`, `pnpm typecheck`, `pnpm test`, `pnpm build` in `apps/desktop`.
