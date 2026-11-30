# Investigation: Providers Settings Architecture (T3 Code Reference vs. Tamma Desktop)

Date: 2026-11-30
Scope: Rebuild **Settings → Providers** in Tamma Desktop on the T3 Code provider-instance model, backed by real CLI detection and interactive terminal sign-in, with zero API-key management or fake/demo state.

---

## 1. Product Rule

Tamma Desktop runs agents through the **user's own CLI subscriptions** (Claude Code, Codex, Gemini CLI, Cursor Agent, OpenCode, Pi, Antigravity). Tamma Desktop **manages providers** — it does **not** manage API keys, credentials, or "connections". Sign-in happens through each CLI's own login command (for example `claude auth login`, `codex login`, `gemini`, `cursor-agent login`, `opencode auth login`), launched inside an interactive terminal from the app. A paid Tamma AI account is optional and never replaces local providers; users without a Tamma account configure and run providers locally without restriction.

---

## 2. How T3 Code Models, Detects, Authenticates, and Displays Providers

All references below cite exact `file:line` locations in the sibling `t3code` repository.

### 2.1 Provider Instance Data Model & Persistence

* **Instance identity & config schema** — `t3code/packages/contracts/src/providerInstance.ts:7-24,75-108`:
  * `ProviderDriverKind` and `ProviderInstanceId` are branded slugs validated against `/^[a-zA-Z][a-zA-Z0-9_-]*$/` (max 64 chars) (`providerInstance.ts:7-23`).
  * `ProviderInstanceConfig` (`providerInstance.ts:75-83`) stores:
    * `driver: ProviderDriverKind`
    * `displayName?: string`
    * `accentColor?: string`
    * `environment?: ProviderInstanceEnvironmentVariable[]`
    * `enabled?: boolean`
    * `config?: unknown` (driver-specific settings such as `binaryPath`, `homePath`, `customModels`; unknown-driver envelopes round-trip verbatim)
  * Mutations use a discriminated union `ProviderInstanceMutation` with `"create" | "upsert" | "remove"` (`providerInstance.ts:85-101`).
  * Default slot IDs equal the driver kind via `defaultInstanceIdForDriver` (`providerInstance.ts:107-108`).
* **Live probed snapshot (`ServerProvider`)** — `t3code/packages/contracts/src/server.ts:230-306`:
  * Carries `instanceId`, `driver`, `displayName`, `accentColor`, `enabled`, `installed: boolean`, `version: string | null`, `status` (`ready` | `warning` | `error` | `disabled`), `auth: ServerProviderAuth` (`status`: `authenticated` | `unauthenticated` | `unknown`, `type`, `label`, `email`), `setup: { canAuthenticate, canInstall, documentationUrl? }`, `checkedAt`, `message`, `models: ServerProviderModel[]`, `versionAdvisory`, `compatibilityAdvisory`.
* **Model preferences** — `t3code/packages/contracts/src/settings.ts:359-374`:
  * `favorites`: array of `{ provider: ProviderInstanceId, model: string }`.
  * `providerModelPreferences`: record keyed by `ProviderInstanceId` holding `{ hiddenModels: string[], modelOrder: string[] }`.
* **Server settings container & persistence** — `t3code/packages/contracts/src/settings.ts:1570-1572` and `t3code/apps/server/src/serverSettings.ts:79-141,187-252,787-920`:
  * `ServerSettings.providerInstances` is a `Record<ProviderInstanceId, ProviderInstanceConfig>` defaulting to `{}` (`settings.ts:1570-1572`).
  * Persisted to `settings.json` on disk via atomic writes (`writeFileStringAtomically`, `serverSettings.ts:46`) and loaded/decoded on startup (`serverSettings.ts:787-826`).
  * `applyProviderInstanceMutation` applies create/upsert/remove (`serverSettings.ts:187-198`), with create rejecting duplicate IDs (`serverSettings.ts:234-252`).
* **Driver client registry** — `t3code/packages/client-runtime/src/providerClients.ts:30-60` (re-exported via `t3code/apps/web/src/components/settings/providerDriverMeta.ts:1`):
  * Lists all known driver definitions (`codex`, `claudeAgent`, `cursor`, `grok`, `fx`, `opencode`, `antigravity`, `kiro`, `muse`, `pi`, `acpRegistry`), their labels, model families, and settings schemas.

### 2.2 Install, Version, and Auth Detection per Driver

* **Shared probing & Windows/PATH shim resolution**:
  * `t3code/packages/shared/src/shell.ts:79-117,967-1058`:
    * `resolveSpawnExecutableWithNode` (`shell.ts:79-117`) scans `PATH` with platform `PATHEXT` extensions on Windows (`.EXE`, `.CMD`, `.BAT`, `.COM`) and checks `X_OK` on POSIX.
    * `resolveKnownWindowsCliDirs` (`shell.ts:1045-1058`) adds `%APPDATA%\npm`, `%LOCALAPPDATA%\Programs\nodejs`, `%LOCALAPPDATA%\Volta\bin`, `%LOCALAPPDATA%\pnpm`, `%USERPROFILE%\.local\bin`, `%USERPROFILE%\.bun\bin`, `%USERPROFILE%\scoop\shims`.
    * `resolveSpawnCommand` (`shell.ts:967-1036`) resolves `.cmd`/`.bat` shims and invokes them with Windows shell escaping (`escapeWindowsShellArg`, `shell.ts:59-65`) when not bypassing npm shims.
  * `t3code/packages/provider-core/src/server/snapshotProbe.ts:26-43,124-181`:
    * Sets `MISE_OFFLINE=1` (`snapshotProbe.ts:124-126`) so background probes never trigger shim downloads.
    * Detects Windows command-not-found exit code `9009` and localized stderr patterns (`snapshotProbe.ts:26-43`).
    * `parseGenericCliVersion` extracts semver via `/\bv?(\d+\.\d+\.\d+)\b/` (`snapshotProbe.ts:169-173`); `parseCliVersionResult` only accepts exit code `0` (`snapshotProbe.ts:176-181`).
  * Off-thread Windows spawn with `windowsHide: true` prevents console flashes (`t3code/apps/server/src/provider/ClaudeProvider.ts:264-269`).
* **Claude Code (`claudeAgent`)** — `t3code/apps/server/src/provider/ClaudeProvider.ts:706-911` & `Drivers/ClaudeDriver.ts:121-298`:
  * Runs `claude --version` (20 s timeout) to determine `installed` and `version` (`ClaudeProvider.ts:706-778`).
  * Probes capabilities/auth via SDK init (capturing `email`, `subscriptionType`, `tokenSource`, `apiKeySource`, `models`); `claudeAuthStatus` marks `unauthenticated` when `tokenSource === "none"` and no account fields exist (`ClaudeProvider.ts:214-228,834-857`), directing the user to `claude auth login`.
  * Per-instance isolation via `CLAUDE_CONFIG_DIR` (`Drivers/ClaudeDriver.ts:141-159`).
* **Codex (`codex`)** — `t3code/apps/server/src/provider/CodexProvider.ts:752-865,972-1190` & `Drivers/CodexDriver.ts:188-284`:
  * Primary probe connects to `codex app-server`, reads version from `initialize.userAgent` (`CodexProvider.ts:756-757`), calls `account/read` for auth status/plan/email (`CodexProvider.ts:759-767,972-1010`), and falls back to `codex --version` (`CodexProvider.ts:830-865`) matching `/(?:^|\s)v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?=\s|$)/u` (`CodexProvider.ts:149`).
  * When unauthenticated and `requiresOpenaiAuth` is true, reports `unauthenticated` and guides to `codex login` (`CodexProvider.ts:999-1007`).
  * Watches `auth.json` inside `CODEX_HOME` (`Drivers/CodexDriver.ts:405-414`) to refresh snapshots after CLI login/logout.
* **OpenCode (`opencode`)** — `t3code/packages/provider-opencode/src/server/versionProbe.ts:59-93` & `status.ts:773-964`:
  * Runs `opencode --version` (10 s timeout) and classifies v1/v2 semver (`versionProbe.ts:31-38,59-93`).
  * Queries OpenCode server/SDK inventory (`providerList.connected` + models) to report connected status (`status.ts:881-961`).
* **Cursor (`cursor`)** — `t3code/packages/provider-cursor/src/server/status.ts:253-320`:
  * T3 Code uses `@cursor/sdk` with browser/token catalog checks (`status.ts:277-308`); Tamma Desktop instead runs the local `cursor-agent` CLI (`--version`, `status`, `login`), staying 100% CLI-based with no API keys.
* **Status presentation mapping** — `t3code/apps/web/src/components/settings/providerStatus.ts:10-137`:
  * Maps `ServerProvider` into five status keys (`ready`, `warning`, `error`, `disabled`, `neutral`) and human-readable `{ headline, detail }` (`Not found`, `Not authenticated`, `Authenticated · <method>`, `Needs attention`, `Unavailable`, `Disabled`, `Available`).
  * Formats version labels with `getProviderVersionLabel` (prefixing `v` on digit-leading semver strings, `providerStatus.ts:129-137`).

### 2.3 Provider Settings Panel & Instance Card

* **Master/detail split layout** — `t3code/apps/web/src/components/settings/ProviderSettingsPanel.tsx:1027-1146`:
  * Header with **Add provider** (`+`) button, **Refresh status** button, and relative `Checked X ago` timestamp (`ProviderSettingsPanel.tsx:183-223,1030-1084`).
  * Left column (`17rem` wide on desktop): list of provider instance rows (`mode="list"`) + trailing `+ Add provider` row (`ProviderSettingsPanel.tsx:1107-1127`).
  * Right column: detail editor (`mode="editor"`) for the selected instance (`ProviderSettingsPanel.tsx:1129-1144`).
* **Instance card (`mode="list"` and `mode="editor"`)** — `t3code/apps/web/src/components/settings/ProviderInstanceCard.tsx:1173-1515`:
  * List row (`1173-1256`): icon + accent badge, display name, version `<code>`, status dot + summary headline, and enabled `<Switch>` toggle.
  * Editor (`1359-1515`):
    * Header with icon, display name, version badge, and delete (trash) button (`1258-1288,1361`).
    * **Status** row (`1362`): status dot + headline/detail (`Authenticated as …`, `Not found`, etc.).
    * **Display name** row (`1363-1391`): inline `ProviderAccentColorPicker` + editable display name input.
    * **Setup / Authentication** section (`1394-1425`): embeds `ProviderAuthenticationSection` (or `ProviderSetupSection`).
    * **Runtime** section (`1442-1451`): driver fields such as binary path (`ProviderSettingsForm`).
    * **Models** section (`1487-1514`): embeds `ProviderModelsSection`.
* **Accent color picker** — `t3code/apps/web/src/components/settings/ProviderAccentColorPicker.tsx:14-237`:
  * Inline color swatch trigger (`+` when unset, colored swatch when set), popover with color picker, custom `#rrggbb` hex input, and **Clear color** button.

### 2.4 Add-Provider Wizard Steps

* **Step definitions & navigation logic** — `t3code/apps/web/src/components/settings/AddProviderInstanceDialog.logic.ts:13-23,72-124` and `AddProviderInstanceWizardSteps.tsx:24-51`:
  * Standard wizard steps: `Provider` (0) → `Identity` (1) → `Config` (2); sign-in variant: `Provider` (0) → `Identity` (1) → `Sign in` (2) (`AddProviderInstanceDialog.logic.ts:13-22`).
  * `resolveWizardNavigation` blocks advancing past Identity if `instanceIdError` is non-null, and blocks past prerequisite step if selection fails (`AddProviderInstanceDialog.logic.ts:72-109`).
* **Dialog implementation** — `t3code/apps/web/src/components/settings/AddProviderInstanceDialog.tsx:79-93,158-452,455-800`:
  * Step 0 (**Provider**): 2-column radio card grid of featured drivers + collapsible **Show more** for additional drivers (`AddProviderInstanceDialog.tsx:497-531`), with a multiple-accounts note (`MultipleAccountsNote`, line 508).
  * Step 1 (**Identity**): Label (`displayName`), auto-derived collision-safe `Instance ID` validated against `/^[a-zA-Z][a-zA-Z0-9_-]*$/` (max 64 chars) (`AddProviderInstanceDialog.tsx:69,79-93,227-241,658-721`), and `ProviderAccentColorPicker` (`722-733`).
  * Step 2 (**Config / Sign in**): driver config fields (e.g., binary path) and, for interactive sign-in flows (`ProviderWizardAuthenticationStep.tsx:13-103`), creates the instance and renders `ProviderAuthenticationSection` with **Skip for now** / **Done** footer (`ProviderWizardAuthenticationStep.tsx:91-100`).

### 2.5 CLI Login in a Terminal

* **Auth flow state machine** — `t3code/packages/provider-core/src/server/providerAuthFlow.ts:60-541` & `t3code/packages/contracts/src/providerSetup.ts:34-92,115-137`:
  * `ProviderAuthState` transitions `idle → starting → waiting → verifying → succeeded | failed | cancelled`.
  * `ProviderAuthInteraction` includes `{ type: "terminal", id, output, outputOffset }`, `{ type: "browser", id, url, requiresConsent }`, and `{ type: "deviceCode", id, url, userCode }` (`providerSetup.ts:34-53`).
  * `ProviderAuthResponse` sends `{ type: "terminal", data, binary?, size?: { cols, rows } }` (`providerSetup.ts:73-84`).
* **Server-side PTY login runner** — `t3code/packages/provider-acp-registry/src/server/auth.ts:183-254`:
  * Spawns the CLI command inside a real PTY (`cols: 80, rows: 24`, isolated `env`, `cwd`), streams output into a bounded 16 KiB transcript with monotonic `outputOffset`, forwards user input and resize events back to the PTY, cleans up on cancel/exit, and fails if exit code !== 0.
* **Frontend terminal & auth controls** — `t3code/apps/web/src/components/settings/ProviderAuthenticationSection.tsx:34-520` & `ProviderAuthTerminal.tsx:9-82`:
  * `ProviderAuthenticationSection` shows current sign-in status, **Sign in** / **Change account** / **Retry sign-in** / **Cancel** / **Sign out** buttons (`ProviderAuthenticationSection.tsx:290-357`), optional verification URL (`Open browser` + `Copy sign-in link`, lines 232-278) and device code (`369-379`), and embeds `ProviderAuthTerminal` when `interaction.type === "terminal"` (`380-435`).
  * `ProviderAuthTerminal` streams incremental output via `outputOffset` delta tracking (`ProviderAuthTerminal.tsx:26-32`), forwards keystrokes/resize back via `onResponse` (`39-42`), and opens clicked `https?://` links externally (`45-50`).

### 2.6 Listing, Ordering, Favoriting, Hiding, and Custom Models

* **Model merging** — `t3code/apps/web/src/components/settings/ProviderInstanceCard.tsx:184-209`:
  * `deriveProviderModelsForDisplay` merges live/discovered models with user-saved `customModels` (deduplicating custom entries whose slug already appears in discovered models).
* **Model list UI** — `t3code/apps/web/src/components/settings/ProviderModelsSection.tsx:69-103,126-488,490-690`:
  * Groups models in three sections: **Favorites**, **All** (visible), and **Hidden from picker** (`groupModelsForDisplay`, lines 69-88; group headers, lines 415-423).
  * Shows filter input when `models.length > 8` (`FILTER_THRESHOLD = 8`, lines 31, 171, 341-351).
  * Bulk **Disable all / Enable all** button for built-in models (`nextHiddenModelsForBulkToggle`, lines 90-103, 353-367).
  * Per-row controls (`ProviderModelRow`, lines 490-690): favorite star toggle, model name + monospace slug, up/down reorder buttons within group, remove button for custom models, and picker visibility `<Switch>`.
  * Inline **Add custom model** input with duplicate & length validation (`200-244,447-485`).

---

## 3. Current Tamma Desktop State (Providers, Keys, Connections)

### 3.1 Frontend Files Touching Providers / Keys / Connections

| File (repo-relative) | Lines | Current Behavior |
|---|---|---|
| `apps/desktop/src/lib/components/settings/ProvidersSettingsPanel.svelte` | 1–723 | **Violates product rule.** Includes API-key catalog entries (`anthropicApi`, `openaiApi`, `openrouter`), local HTTP servers (`ollama`, `lmstudio`), inline API-key `<input type="password">` & env-var binding (`520–563, 654–675`), `provider_account_credential_set` calls (`332–374`), flat card list instead of T3 Code master/detail, no real binary/version/auth detection, no binary path override, no enabled toggle, no accent color picker, no model management, no embedded CLI login terminal. |
| `apps/desktop/src/lib/components/settings/SettingsView.svelte` | 16, 37–43, 143–144 | Mounts `<ProvidersSettingsPanel />` inside `ui.settingsSection === "providers"`. *(Not owned by this task.)* |
| `apps/desktop/src/lib/components/usage/ProviderSetup.svelte` | 1–150 | Legacy Wave 13D setup drawer used by `AccountDrawer.svelte:77` (Usage/Limits tab). Calls `provider_setup_check`, `provider_login_start`/`status`, `provider_models_refresh` with text-only device-code/URL polling (no interactive terminal). |
| `apps/desktop/src/lib/usage/provider-setup.ts` | 1–192 | Normalizers (`normalizeSetup`, `normalizeLogin`, `safeVerificationUri`, `safeUserCode`) for Wave 13D daemon payloads. |
| `apps/desktop/src/lib/components/usage/AccountDrawer.svelte` | 12, 77 | Embeds `<ProviderSetup instanceId={account.id} />` in the Usage & Limits slide-over drawer. |
| `apps/desktop/src/lib/ipc/daemon-ops.ts` | 37–62, 119 | Declares `DaemonOp` union variants for `provider_account_list`, `provider_account_register` (with `base_url`, `credential`), `provider_account_remove`, `provider_account_credential_set`, `provider_account_signout`, `provider_setup_check`, `provider_login_*`, `provider_models_refresh`, plus `pty_*` (missing `provider_account_update`, `provider_detect`, `provider_login_terminal_start`, `pty_kill`). |
| `apps/desktop/src/lib/stores/ui.svelte.ts` | 19–78 | Persists local UI settings in `localStorage` under `tamma.desktop.layout.v1` using a defensive `safeStorage()` + `sanitize()` pattern. |
| `apps/desktop/src/lib/welcome/discovery.ts` | 22–80 | Defines `PROVIDER_CLIS` (8 CLI harnesses) and derives onboarding readiness from `daemon.state.accounts`. |
| `apps/desktop/src/lib/components/dock/TerminalPane.svelte` | 1–198 | Polls `pty_read` with cursor `{ epoch, offset }`, decodes base64 output (`decodeB64`), strips ANSI (`stripAnsi`), acquires single-writer lease (`pty_lease_acquire`), and sends input via `pty_write`. |
| `apps/desktop/src/lib/components/__tests__/settings.test.ts` | 1–47 | Smoke-tests Settings hub opening `providers-settings` and sidebar search. *(Modified by parallel agent; preserve `data-testid="providers-settings"`.)* |
| `apps/desktop/src/test/fixtures/demo-providers.ts` | 1–374 | Test-only fixture moved by parallel agent out of production `lib/ipc/`. Production bundle uses `NativeTransport` / `OfflineTransport` only (`apps/desktop/src/lib/ipc/select.ts:39-139`). |

### 3.2 Tauri Host (`apps/desktop/src-tauri/src/`)

| File | Lines | Current Behavior |
|---|---|---|
| `apps/desktop/src-tauri/src/daemon_ops.rs` | 175–230, 1014–1141 | Validates and maps `DaemonOp` variants (`ProviderAccountList`, `ProviderAccountRegister`, `ProviderAccountRemove`, `ProviderAccountCredentialSet`, `ProviderAccountSignout`, `ProviderSetupCheck`, `ProviderLoginStart/Status/Cancel`, `ProviderModelsRefresh`, `PtyList/Spawn/Read/Write/Resize/LeaseAcquire/LeaseRelease`). Missing: `ProviderAccountUpdate`, `ProviderDetect`, `ProviderLoginTerminalStart`, `PtyKill`, and `accent_color` / `binary` fields on `ProviderAccountRegister`. |
| `apps/desktop/src-tauri/src/lib.rs` | 30–49 | Registers Tauri invoke commands (`shell_info`, `daemon_status`, …, `daemon_ops::daemon_call`). No direct provider CLI detection commands yet. |
| `apps/desktop/src-tauri/src/daemon_link.rs` | 224–226 | Already demonstrates the Windows `CREATE_NO_WINDOW = 0x0800_0000` pattern for spawning `tammad` without flashing a console window. |

### 3.3 Daemon & Provider Crates (`crates/tamma-providers/`, `crates/tammad/`)

| File | Lines | Current Behavior |
|---|---|---|
| `crates/tamma-providers/src/ids.rs` | 16–253 | Defines `ProviderInstanceId` (`[A-Za-z0-9][A-Za-z0-9_-]{0,63}`, case-folded uniqueness) and `DriverKind` (`ClaudeAgent`, `Codex`, `Antigravity`, `OpenCode`, `Cursor`, `Gemini`, `Pi`, `AcpRegistry`, HTTP/local drivers, `Unknown`), plus `profile_env_var()` (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_HOME`). |
| `crates/tamma-providers/src/registry.rs` | 52–279 | `ProviderInstance` already has `instance_id`, `driver`, `display_name`, `account_label`, `plan`, `billing`, `accent_color: Option<String>`, `enabled: bool`, `models: Vec<String>`, `config: Value`, `env`, `config_generation`, `state`. **Missing:** an `update()` mutation to edit `display_name`, `enabled`, `accent_color`, `models`, and `config.binary`. |
| `crates/tamma-providers/src/profiles.rs` | 1–198 | Creates owner-only isolated per-instance profiles under `TAMMA_HOME/providers/<instance-id>/` with `home`, `xdg/*`, `tmp`, and `driver-home`. |
| `crates/tamma-providers/src/launch_env.rs` | 16–240 | Builds an allowlisted child environment per instance (`PATH`, `PATHEXT`, `COMSPEC`, `SYSTEMROOT`, etc. + isolated `HOME`/`XDG_*`/`CLAUDE_CONFIG_DIR`/`CODEX_HOME`/`GEMINI_HOME`). |
| `crates/tamma-providers/src/drivers/harness.rs` | 58–162, 370–517 | Maps driver to default binary (`claude`, `codex`, `antigravity-acp`, `gemini`, `opencode`, `cursor-agent`, `pi`), allows `config.binary` absolute override, runs `--version` via `run_bounded`. **Gaps:** `run_bounded` calls `Command::new(program)` directly without Windows `.cmd`/`.exe` shim resolution, without expanding common CLI install directories, and without `CREATE_NO_WINDOW` on Windows! |
| `crates/tamma-providers/src/setup.rs` | 108–264, 672–792 | Defines `default_login_args` (`claude auth login`, `codex login`, `opencode auth login`, `cursor login` — missing `gemini`), `default_status_args` (`claude auth status`, `codex login status`, `cursor status`), `interpret_status` (JSON `loggedIn` + text patterns), and `run_cli_login` (non-PTY `stdin(Stdio::null())`, no Windows shim resolution, no `CREATE_NO_WINDOW`). |
| `crates/tamma-providers/src/hub.rs` | 1136–1168, 1351–1579, 2755–2965 | Persists `HubState` atomically to `TAMMA_HOME/providers/state.json` via `persist::write_atomic`. Exposes `register`, `list`, `remove`, `sign_out`, `status`, `setup_check`, `login_start/status/cancel`, `models_refresh`. **Missing:** `update`, `detect`, and `login_terminal_launch` (preparing isolated argv+env+cwd for `tamma-pty`). |
| `crates/tammad/src/ipc/providers.rs` | 159–241 | Dispatches `provider.*` JSON-RPC methods against `ProviderHub` (also has access to `state.pty: Arc<PtySupervisor>` via `ServerState`). |
| `crates/tammad/src/ipc/terminal.rs` | 217–351 | Full daemon-owned Unix PTY / Windows ConPTY supervisor (`pty.spawn`, `pty.read`, `pty.write`, `pty.resize`, `pty.lease.acquire`, `pty.lease.release`, `pty.kill`, `pty.remove`). |

---

## 4. Exact Implementation Plan (Change, Delete, Add)

### 4.1 Daemon & Shared Provider Detection (`crates/tamma-providers/`, `crates/tammad/`)

* **Add `crates/tamma-providers/src/detect.rs`** (exported from `crates/tamma-providers/src/lib.rs`):
  * Real PATH + Windows shim resolver (`resolve_executable`): scans `PATH` (augmented with common macOS/Linux/Windows CLI install locations like `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.bun/bin`, `%APPDATA%\npm`, `%LOCALAPPDATA%\Programs\nodejs`, `%LOCALAPPDATA%\pnpm`, `%LOCALAPPDATA%\Volta\bin`, `%USERPROFILE%\scoop\shims`), honors `PATHEXT` (`.EXE`, `.CMD`, `.BAT`, `.COM`) on Windows, checks executable bit on Unix, and supports `~/` home expansion on binary overrides.
  * `build_command_no_window(program, args)`: applies Windows `CREATE_NO_WINDOW` (`0x0800_0000`) on `cfg(windows)` and wraps `.cmd`/`.bat` shims via `COMSPEC` (`cmd.exe /D /S /C`) so shims execute cleanly without flashing a console window.
  * `parse_cli_version(stdout, stderr, exit_success)`: extracts semver (`\bv?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)\b`), returning `None` on non-zero exit codes.
  * `detect_driver(driver, binary_override, env, cwd)`: resolves binary path, runs bounded `--version` with `MISE_OFFLINE=1`, runs quiet auth check per driver (`claude auth status`, `codex login status`, `cursor-agent status`, `opencode auth list`, or Gemini OAuth credential file check in profile/home), returns structured `DriverDetection` (`driver`, `binary_name`, `binary_path`, `installed`, `version`, `auth_state`, `auth_method`, `auth_email`, `auth_detail`, `login_command`, `checked_at_ms`).
  * Unit tests covering PATH resolution, `.cmd`/`.exe` shim priority, `~` expansion, semver parsing, auth status interpretation, and non-zero version rejection.
* **Change `crates/tamma-providers/src/drivers/harness.rs` & `setup.rs`**:
  * Route `run_bounded` and `run_cli_login` through `detect::build_command_no_window` + `detect::resolve_executable` so Windows shims and `CREATE_NO_WINDOW` apply everywhere.
  * Add `gemini` to `default_login_args` (empty args → launches `gemini` interactive login) and `cursor-agent` alias fallback (`agent`).
  * Allow `config.binary` to expand leading `~/` before absolute validation.
* **Change `crates/tamma-providers/src/registry.rs` & `hub.rs`**:
  * Add `InstanceUpdateSpec` and `Registry::update` + `ProviderHub::update` (`provider.account.update`) to persist edits to `display_name`, `enabled`, `accent_color`, `models`, and `config.binary` (with optimistic `expected_generation`).
  * Add `ProviderHub::detect` (`provider.detect`) to probe any driver (or an existing instance inside its isolated profile) using `detect::detect_driver`.
  * Add `ProviderHub::login_terminal_launch` to prepare `{ cwd, argv, env }` for running an instance's official CLI login inside its isolated profile.
* **Change `crates/tammad/src/ipc/providers.rs`**:
  * Wire `provider.account.update`, `provider.detect`, and `provider.account.login.terminal` (spawns the CLI's login command inside `state.pty` using `PtySupervisor`, returning `{ terminal, command, instance_id }` so the UI can drive interactive login over existing `pty.*` RPCs).

### 4.2 Tauri Native Host (`apps/desktop/src-tauri/src/`)

* **Add `apps/desktop/src-tauri/src/providers.rs`** (registered in `apps/desktop/src-tauri/src/lib.rs`):
  * Standalone host-side CLI detection (`detect_provider`, `detect_providers` Tauri commands) implementing the same real PATH + Windows `.cmd`/`.exe` shim resolution, `CREATE_NO_WINDOW` (`0x0800_0000`), `--version` parsing, and quiet auth status check. This ensures real local detection works directly through Tauri even before a provider instance is registered in `tammad` (e.g., during the Add Provider wizard or when inspecting installed CLIs).
  * Comprehensive unit tests in `providers.rs`.
* **Change `apps/desktop/src-tauri/src/daemon_ops.rs`**:
  * Add `ProviderAccountUpdate`, `ProviderDetect`, `ProviderLoginTerminalStart`, and `PtyKill` to `DaemonOp` and `plan()`.
  * Support optional `accent_color`, `enabled`, and `binary` (mapped into `config.binary`) on `ProviderAccountRegister`.
  * Keep existing `ProviderAccountCredentialSet` variant in `daemon_ops.rs` only for backwards-compatible Rust tests if needed, or verify nothing outside our scope needs it — and **never** expose or invoke it from the Providers UI.
* **Change `apps/desktop/src/lib/ipc/daemon-ops.ts`**:
  * Mirror the new `DaemonOp` variants (`provider_account_update`, `provider_detect`, `provider_login_terminal_start`, `pty_kill`) and `accent_color` / `enabled` / `binary` fields on `provider_account_register`.

### 4.3 Svelte Providers Settings UI (`apps/desktop/src/lib/components/settings/`)

* **Rewrite `apps/desktop/src/lib/components/settings/ProvidersSettingsPanel.svelte`** (deleting all API-key inputs, `anthropicApi`/`openaiApi`/`openrouter`/`ollama`/`lmstudio` entries, `draftApiKey`/`draftEnvVar`/`editApiKey`/`editEnvVar`, `provider_account_credential_set` calls, and BYOK/key-storage copy).
* **Add modular files under `apps/desktop/src/lib/components/settings/providers/`**:
  * `providerDriverMeta.ts` — CLI driver catalog (`claudeAgent`, `codex`, `gemini`, `cursor`, `opencode`, featured; `pi`, `antigravity`, under "Show more"), default binary names, login commands, default model placeholders, and docs links. Zero API-key drivers.
  * `providerStatus.ts` — Pure status derivation (`getProviderStatusKey`, `getProviderSummary`, `getProviderVersionLabel`, `normalizeDetection`, `normalizeInstance`), modeled directly on T3 Code's `providerStatus.ts`.
  * `providerStore.svelte.ts` — Local settings persistence (`localStorage` key `tamma.desktop.providers.v1`, matching `UiStore`'s `safeStorage()` pattern) for per-instance model preferences (`hiddenModels`, `favoriteModels`, `modelOrder`, `customModels`) and cached instance settings synced with `tammad`'s `TAMMA_HOME/providers/state.json`. Never stores secrets or fake/demo instances.
  * `ProvidersSettingsPanel.logic.ts` — Pure panel logic (row ordering, instance ID derivation & validation, status reconciliation, model grouping/filtering/reordering/bulk-toggle) modeled on T3 Code's `.logic.ts` files.
  * `AddProviderInstanceDialog.logic.ts` — Pure 3-step wizard navigation (`Provider → Setup & Identity → Sign in`), draft management, and validation.
  * `ProviderAccentColorPicker.svelte` — Popover swatch palette + custom `#rrggbb` hex input + clear button.
  * `ProviderAuthTerminal.svelte` — Embedded interactive terminal bound to a daemon PTY (`provider_login_terminal_start` + `pty_lease_acquire` + `pty_read` + `pty_write` + `pty_kill`), showing live CLI output, clickable verification URLs (`open_externally`), device code badge, keystroke/line input, Enter/Ctrl-C controls, and automatic status re-check on exit.
  * `ProviderAuthenticationSection.svelte` — Real sign-in status, **Sign in in terminal** / **Change account** / **Re-check** / **Sign out** actions, embedding `ProviderAuthTerminal.svelte`.
  * `ProviderModelsSection.svelte` — Live/discovered + custom model list with Refresh models, search filter (> 8 models), Favorites / All / Hidden groups, favorite star, move up/down, hide/show switch, bulk Disable/Enable all, and Add/Remove custom model.
  * `ProviderInstanceCard.svelte` — Renders both `mode="list"` (sidebar card with icon/accent, name, version, status dot/headline, enabled switch) and `mode="editor"` (Status, Display name + accent color, Authentication, Runtime binary path with auto-detected placeholder + Detect button, Models, and Remove with confirmation).
  * `AddProviderInstanceWizardSteps.svelte` — Accessible 3-step breadcrumb bar (`Provider` → `Setup & Identity` → `Sign in`).
  * `AddProviderInstanceDialog.svelte` — Modal wizard (`bits-ui` Dialog): Step 1 pick driver (with live detected badges & multiple-account note) → Step 2 auto-detect binary + optional path override + label/instance ID/accent color → Step 3 create instance & run CLI login in `ProviderAuthTerminal` (or Done / Skip).
  * **Tests** under `apps/desktop/src/lib/components/settings/providers/`:
    * `ProvidersSettingsPanel.logic.test.ts`
    * `AddProviderInstanceDialog.logic.test.ts`
    * `providerStatus.test.ts`
    * `ProvidersSettingsPanel.test.ts` (component tests covering list/editor rendering, real detection display, add-provider wizard flow, multiple instances of one driver, accent color, models, remove, and verifying zero API-key inputs/copy).

### 4.4 T3 Code Behaviors Intentionally Not Copied (and Why)

1. **Multi-environment device tabs / SSH / T3 Connect remote hosts & RBAC scopes** (`ProviderSettingsPanel.tsx:351-558`): Tamma Desktop connects to the user's single local `tammad` daemon; multi-host environment switching and remote permission scopes do not apply.
2. **Enterprise Managed Policy locks** (`useManagedPolicy`, `ManagedControl`): Tamma Desktop has no enterprise policy lock subsystem.
3. **API-key environment variable editors & 1Password/SecretProvider references** (`ProviderEnvironmentSection`, `SecretSourceInput` in `ProviderInstanceCard.tsx:287-612`): Explicitly forbidden by Tamma Desktop's product rule — Tamma Desktop manages CLI subscription providers and never collects, stores, or manages API keys or secrets in Settings → Providers.
4. **ACP Registry online catalog search & managed binary downloader / auto-updater** (`AcpRegistrySearchStep`, `ProviderSetupSection` download progress, `updateProvider`): Tamma Desktop launches the user's own installed CLIs and does not ship a binary download/auto-update manager in this pass.
5. **T3 Managed ChatGPT OAuth token broker** (`CodexSetupSection`, `CodexManagedProvider`): Tamma Desktop relies strictly on the user's own `codex login` CLI flow (ToS-safe; Tamma never touches OAuth tokens).
6. **Ghostty WASM terminal surface** (`ProviderAuthTerminal.tsx:4,36`): Tamma Desktop does not bundle Ghostty WASM; instead, `ProviderAuthTerminal.svelte` drives `tammad`'s real Unix PTY / Windows ConPTY (`tamma-pty`) with ANSI-stripped live terminal output, URL/device-code extraction, and interactive input/control keys.
