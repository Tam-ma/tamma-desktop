# Desktop settings, contrast and shell investigation

Baseline commit `a32140d`. Line numbers below refer to this revision.

## Contrast before changes

Tailwind reads the theme directly from apps/desktop/src/app.css:9, with explicit light overrides at :42 and system light at :71. The body paints an opaque background at :157. apps/desktop/src-tauri/tauri.conf.json:14 defines a conventional window. Neither the configuration nor shell setup requests Mica, acrylic or a transparent webview. The same sRGB ratios therefore apply on Windows. These are computed CSS values, not a hardware screenshot.

T3 Code apps/web/src/index.css:1117 uses zinc-25 behind zinc-900, muted zinc-500 (:1136), zinc-200 borders and a solid primary ring (:1153–1155). Its dark palette delegates canvas and muted foreground to app-theme variables (:1327, :1350). Tamma's focus rule at app.css:169 instead dilutes the accent to 55%. Buttons at :270–286 use a filled accent or danger background.

Each cell is foreground-to-background luminance contrast after sRGB compositing. Body text and button labels need 4.5. Borders and focus need 3. Hover and active columns use the overlay on the raised surface.

### Dark

| Token | chrome | bg | surface | surface-2 | raised | pop | hover | active |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| fg | 18.67 | 17.65 | 16.18 | 14.32 | 12.27 | 15.45 | 9.42 | 7.89 |
| muted | 13.38 | 12.65 | 11.60 | 10.26 | 8.80 | 11.07 | 6.75 | 5.66 |
| faint | 9.28 | 8.77 | 8.04 | 7.12 | 6.10 | 7.68 | 4.68 | 3.92 |
| dim | 7.35 | 6.95 | 6.37 | 5.64 | 4.83 | 6.08 | 3.71 | 3.11 |
| accent | 5.97 | 5.64 | 5.17 | 4.58 | 3.92 | 4.94 | 3.01 | 2.52 |
| accent-2 | 10.40 | 9.83 | 9.01 | 7.97 | 6.83 | 8.60 | 5.25 | 4.39 |
| steer | 10.56 | 9.98 | 9.15 | 8.10 | 6.94 | 8.74 | 5.33 | 4.46 |
| ok | 10.23 | 9.67 | 8.86 | 7.84 | 6.72 | 8.46 | 5.16 | 4.32 |
| warn | 11.78 | 11.13 | 10.20 | 9.03 | 7.74 | 9.74 | 5.94 | 4.98 |
| danger | 7.30 | 6.90 | 6.33 | 5.60 | 4.80 | 6.04 | 3.68 | 3.09 |
| info | 7.73 | 7.31 | 6.70 | 5.93 | 5.08 | 6.40 | 3.90 | 3.27 |
| border | 1.59 | 1.66 | 1.71 | 1.73 | 1.71 | 1.72 | 1.64 | 1.58 |
| border-strong | 2.42 | 2.49 | 2.53 | 2.50 | 2.42 | 2.52 | 2.23 | 2.09 |
| meter | 1.65 | 1.72 | 1.77 | 1.79 | 1.77 | 1.78 | 1.69 | 1.63 |
| focus | 2.54 | 2.54 | 2.48 | 2.35 | 2.17 | 2.43 | 1.87 | 1.69 |

Filled button label ratios are primary 3.29, primary hover 2.83, steer 9.43, danger 2.69.

### Light

| Token | chrome | bg | surface | surface-2 | raised | pop | hover | active |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| fg | 15.08 | 16.67 | 17.85 | 15.63 | 14.27 | 17.85 | 12.82 | 11.82 |
| muted | 8.74 | 9.67 | 10.35 | 9.06 | 8.28 | 10.35 | 7.43 | 6.85 |
| faint | 5.39 | 5.96 | 6.39 | 5.59 | 5.10 | 6.39 | 4.58 | 4.23 |
| dim | 4.25 | 4.70 | 5.04 | 4.41 | 4.03 | 5.04 | 3.62 | 3.33 |
| accent | 5.18 | 5.73 | 6.14 | 5.37 | 4.90 | 6.14 | 4.40 | 4.06 |
| accent-2 | 6.46 | 7.14 | 7.65 | 6.70 | 6.12 | 7.65 | 5.49 | 5.06 |
| steer | 4.62 | 5.11 | 5.47 | 4.79 | 4.38 | 5.47 | 3.93 | 3.62 |
| ok | 4.63 | 5.12 | 5.48 | 4.80 | 4.38 | 5.48 | 3.94 | 3.63 |
| warn | 4.24 | 4.69 | 5.02 | 4.40 | 4.01 | 5.02 | 3.60 | 3.32 |
| danger | 5.31 | 5.87 | 6.29 | 5.50 | 5.02 | 6.29 | 4.51 | 4.16 |
| info | 5.66 | 6.26 | 6.70 | 5.87 | 5.36 | 6.70 | 4.81 | 4.44 |
| border | 1.33 | 1.34 | 1.34 | 1.33 | 1.33 | 1.34 | 1.32 | 1.32 |
| border-strong | 1.66 | 1.68 | 1.69 | 1.67 | 1.66 | 1.69 | 1.64 | 1.63 |
| meter | 1.25 | 1.25 | 1.25 | 1.25 | 1.25 | 1.25 | 1.24 | 1.24 |
| focus | 2.33 | 2.42 | 2.49 | 2.36 | 2.28 | 2.49 | 2.18 | 2.10 |

Filled button label ratios are primary 6.14, primary hover 7.06, steer 5.47, danger 6.29.

## Native menu and shortcuts

apps/desktop/src-tauri/src/shell.rs:104 attaches a context menu to the tray on all platforms. Its action items specify no accelerators (:39). The top-level menu at :121 is macOS-only, but Menu::default plus the Tamma submenu includes more than app and editing commands. Windows and Linux have no explicit top-level menu here. apps/desktop/src/App.svelte:71 listens on the window and lib/keybindings.ts:29 maps Ctrl/Cmd and F6 independently of the menu. WebView editing shortcuts on Windows use native editing. On macOS preserve platform edit selectors and the hide and quit commands.

## Settings navigation

T3 Code groups Preferences, Agents, Code, Connections and More in apps/web/src/components/settings/settingsSearch.ts:132, indexes searchable settings at :242, renders its sidebar in SettingsSidebarNav.tsx:133, handles keyboard navigation in settingsSectionNavigation.ts:6 and renders sections, rows and the content pane in settingsLayout.tsx:213, :313 and :620.

apps/desktop/src/lib/components/settings/SettingsView.svelte:33 already groups providers, routing, connectors, appearance, shortcuts and optional account settings. Its search at :88 matches labels and keywords and its content pane at :141 mounts existing panels. Target local navigation starts with Providers, Appearance, Projects & Worktrees, Notifications, Advanced and About, with existing tools retained and optional account settings last.

## Fake-data inventory before changes

The native and offline selection in apps/desktop/src/lib/ipc/select.ts:140 no longer imports the fixture transport. Residual bundled branches include the Lawh content origin and welcome discovery. Desktop component tests still import the simulator from the application IPC directory. Android CompanionViewModel.kt:45 and iOS TammaApp.swift:13 actually initialize mobile apps with fabricated state. Lawh also names a real document subsystem. Only project fixtures with that name represent fake projects.

The following index lists matched lines for demo terminology, named fake projects and mobile preview factories in tracked sources, including non-runtime mentions. Desktop application modules are bundle candidates, mobile sources belong to their respective apps, test paths are test inputs, and documentation, lockfile strings and release demonstration narratives do not ship as app logic.

- `README.md:227`
- `apps/android/README.md:66, 67`
- `apps/android/app/src/main/kotlin/app/tamma/companion/ui/CompanionViewModel.kt:45, 48, 49, 50, 51, 52, 148`
- `apps/android/app/src/main/kotlin/app/tamma/companion/ui/DemoHost.kt:44, 48, 65`
- `apps/android/app/src/main/kotlin/app/tamma/companion/ui/screens/QuotasScreen.kt:15, 24, 27, 37, 38, 44`
- `apps/android/app/src/main/kotlin/app/tamma/companion/ui/screens/SettingsScreen.kt:45`
- `apps/desktop/README.md:9, 54, 55, 56`
- `apps/desktop/src-tauri/src/daemon_ops.rs:1883`
- `apps/desktop/src-tauri/src/ipc.rs:249`
- `apps/desktop/src/lib/components/__tests__/App.test.ts:5, 16`
- `apps/desktop/src/lib/components/__tests__/flows.test.ts:1, 8, 13, 172`
- `apps/desktop/src/lib/components/__tests__/settings.test.ts:5, 9`
- `apps/desktop/src/lib/components/__tests__/wave10b.test.ts:2, 14, 20`
- `apps/desktop/src/lib/components/__tests__/wave13d.test.ts:2, 11, 69, 86`
- `apps/desktop/src/lib/components/__tests__/wave14c.test.ts:2, 13, 54, 70`
- `apps/desktop/src/lib/components/__tests__/wave16b.test.ts:2, 14, 70, 107`
- `apps/desktop/src/lib/components/__tests__/wave8a.test.ts:1, 10, 16`
- `apps/desktop/src/lib/config/assist.ts:2`
- `apps/desktop/src/lib/config/studio.ts:5, 50`
- `apps/desktop/src/lib/inspect/inspect.test.ts:1, 8, 9, 16, 58, 165, 166`
- `apps/desktop/src/lib/ipc/daemon-ops.ts:5`
- `apps/desktop/src/lib/ipc/demo-brain.ts:2, 3, 4, 7, 16, 34, 46, 47, 48, 50, 53, 58, 60, 75, 76, 82, 90, 95, 102, 108, 113, 117, 145, 149, 181, 184, 185, 194`
- `apps/desktop/src/lib/ipc/demo-connectors.ts:2, 6, 20, 33, 34, 46, 47, 59, 68, 69, 74, 89, 105, 143, 161`
- `apps/desktop/src/lib/ipc/demo-data.ts:2, 32, 33, 63, 75, 87, 262, 406, 407, 408`
- `apps/desktop/src/lib/ipc/demo-history.ts:2, 70, 112, 122`
- `apps/desktop/src/lib/ipc/demo-ops.ts:2, 5, 11, 12, 13, 16, 17, 20, 41, 42, 52, 53, 54, 65, 66, 67, 70, 75, 81, 165, 170, 176, 183, 186, 187, 188, 190, 194, 231, 253, 258, 263, 265, 370, 476, 490, 491, 540`
- `apps/desktop/src/lib/ipc/demo-providers.ts:2, 5, 6, 33, 48, 61, 70, 72, 73, 74, 186, 212, 246, 298, 303, 311, 317, 342, 348, 353, 365, 369`
- `apps/desktop/src/lib/ipc/demo-transport.test.ts:3, 6, 17, 18, 28, 36, 47, 57, 63`
- `apps/desktop/src/lib/ipc/demo-transport.ts:2, 6, 21, 22, 56, 73, 74, 80, 82, 84, 86, 87, 96, 102, 106, 155, 156, 366`
- `apps/desktop/src/lib/ipc/select.test.ts:58`
- `apps/desktop/src/lib/ipc/select.ts:34`
- `apps/desktop/src/lib/ipc/transport.ts:8, 9`
- `apps/desktop/src/lib/ipc/types.ts:6, 479, 514`
- `apps/desktop/src/lib/lawh/frame.ts:16, 17, 21, 24, 29`
- `apps/desktop/src/lib/stores/daemon.svelte.ts:58`
- `apps/desktop/src/lib/stores/daemon.test.ts:4, 19, 69, 84, 108`
- `apps/desktop/src/lib/stores/projection.test.ts:40`
- `apps/desktop/src/lib/stores/projection.ts:563`
- `apps/desktop/src/lib/stores/reducer.test.ts:2, 10, 19`
- `apps/desktop/src/lib/stores/reducer.ts:85`
- `apps/desktop/src/lib/usage/model.ts:77`
- `apps/desktop/src/lib/usage/usage.test.ts:6, 7, 8, 155, 156, 191`
- `apps/desktop/src/lib/wave10b.test.ts:10, 11, 12, 53, 55, 81, 87, 88, 89, 93, 94, 104, 110, 113, 121, 123, 124, 141, 148, 155, 164, 167, 179, 181`
- `apps/desktop/src/lib/welcome/discovery.ts:37`
- `apps/ios/Sources/TammaApp/TammaApp.swift:13`
- `apps/ios/Sources/TammaUI/PreviewData.swift:4, 6`
- `apps/ios/Tests/TammaTests/PlatformTests.swift:91, 92`
- `crates/tamma-computer-use/src/audit.rs:51`
- `crates/tamma-computer-use/src/browser/fake.rs:1`
- `crates/tamma-computer-use/src/computer/fake.rs:1`
- `crates/tamma-computer-use/src/device/fake.rs:1`
- `crates/tamma-connectors/src/testing/linear.rs:11, 13, 119, 200`
- `crates/tamma-connectors/src/testing/mod.rs:25, 257, 304`
- `crates/tamma-connectors/tests/common/mod.rs:208`
- `crates/tamma-connectors/tests/event_contract.rs:79, 83, 88, 113`
- `crates/tamma-connectors/tests/trackers.rs:24, 31, 35, 44, 48, 50, 51, 52, 57, 61, 65, 68, 69, 73, 78, 80, 87, 110, 115, 125, 131, 134, 136, 137, 148, 156, 164, 170, 191, 206, 236, 250, 264, 272, 277, 291, 293, 296, 304, 312, 314, 316, 330, 331, 333, 340, 343, 352`
- `crates/tamma-threads/src/config/builtin.rs:117`
- `crates/tamma-workflows/src/documents/mod.rs:4`
- `crates/tammad/tests/connectors.rs:1, 148, 314, 323, 330, 333, 337, 344, 352, 357, 369, 376, 397, 418, 420, 424, 435, 438, 442`
- `crates/tammad/tests/lawh.rs:1, 127`
- `crates/tammad/tests/native_runtime.rs:1`
- `crates/tammad/tests/saqr.rs:1, 23, 70, 134`
- `crates/tammad/tests/threads.rs:1, 179, 222, 244, 489`
- `docs/architecture/EVENT-SOURCING-AND-WORKFLOWS.md:90`
- `docs/architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md:19, 187`
- `docs/architecture/READING-ROOM-AND-DECISION-SERVER.md:111`
- `docs/architecture/SYSTEM-DESIGN.md:103, 106`
- `docs/design/DESKTOP-UI-UX-DESIGN.md:59`
- `docs/design/MOBILE-COMPANION-UX-DESIGN.md:149`
- `docs/spec/PRODUCT-SPEC.md:36, 42, 113, 129, 135`
- `docs/stories/epic-D1/README.md:47`
- `docs/stories/epic-D10/README.md:18`
- `docs/stories/epic-D10/story-D10-4/D10-4-local-tammad-reading-room-and-17-doc-html-publishers.md:21`
- `docs/stories/epic-D10/story-D10-4/implementation-plan.md:5, 60`
- `docs/stories/epic-D11/README.md:16`
- `docs/stories/epic-D2/README.md:17`
- `docs/stories/epic-D2/story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md:7`
- `docs/stories/epic-D3/README.md:18`
- `docs/stories/epic-D3/story-D3-2/implementation-plan.md:50`
- `docs/stories/epic-D4/README.md:7`
- `docs/stories/epic-D4/story-D4-1/D4-1-local-typed-work-documents-registry-and-validators.md:18, 64`
- `docs/stories/epic-D4/story-D4-3/D4-3-local-adl-autonomous-workflow-catalog.md:64`
- `docs/stories/epic-D8/README.md:16`
- `docs/stories/epic-D9/README.md:15`
- `packages/document-contracts/package.json:4`
- `packages/document-contracts/src/documents/registry.ts:26`
- `pnpm-lock.yaml:1297`

## Implemented checks

- Dark minimum neutral-surface contrast is 5.47 (accent on active) for text, 3.58 (border on active) for UI boundaries and 5.47 (accent on active) for focus.
- Light minimum neutral-surface contrast is 5.48 (dim on active) for text, 3.60 (border on active) for UI boundaries and 7.37 (accent on active) for focus.

The theme test reads the actual CSS and checks all eight surfaces, button labels, tinted status controls, and system-light parity. The native menu regression test runs on the Windows and Linux Rust CI targets. Desktop component tests cover filtered navigation and keyboard focus. Production daemon builds omit the connector and native-backend test fixtures through Cargo feature selection. The Android app reports an offline workstation and iOS constructs an empty companion store at launch.
