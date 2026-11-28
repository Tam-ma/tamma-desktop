# Native Browser, Devices, Computer-Use, and CLI

Status: proposed · [Epic D11](../stories/epic-D11/README.md)

## Runtime ownership

Desktop hosts native surfaces and visible consent. A user-session broker owns view, capture and input handles. Rust `tammad` owns authenticated IPC, Action Catalog admission, the Autonomy Dial and durable Dynamic Consistency Boundary (DCB) events. Media travels over a bounded session-scoped stream outside command IPC. Every request binds a thread, target, session generation and action ID. `orc` and all sub-threads discover the same tools. Each invocation rechecks authority, and a parent’s grant confers no automatic access on a child. [Daemon and event contracts](EVENT-SOURCING-AND-WORKFLOWS.md) · [Orchestrator](ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)

## Dual-mode browser

The Browser split pane mounts a native child WebView through `wry`. Tauri 2 uses its multi-WebView host. GPUI creates the child on demand and releases it when the pane closes. The shell owns UI-thread lifecycle, bounds, z-order, scale, focus and input handoff. Linux uses the GTK container path with compositor-specific support verified before release. [wry builder](https://docs.rs/wry/latest/wry/struct.WebViewBuilder.html)

Validated profile IDs resolve under `~/.tamma/browser-profiles/<profileId>/`. `default` and `work` persist sign-ins and cookies across restart. Passkey reuse depends on OS credential mediation and site support and requires a per-engine release check. `ephemeral` uses a disposable store with no durable session data. Enforce owner-only permissions, reject path escapes and synchronize profile open/delete. macOS maps each persistent ID to an OS-managed persistent `WKWebsiteDataStore` identifier and keeps mapping metadata under the profile root. Windows binds the WebView2 `user_data_folder` to the profile directory. Linux binds a WebKitGTK `WebsiteDataManager` and cookie storage to it. Native integration may require backend extensions. [wry context](https://docs.rs/wry/latest/wry/struct.WebContext.html)

The untrusted Lawh Reading Room always has a separate nonpersistent WebView and an opaque-origin artifact frame. Block cookie intake and emission, ambient credentials, network escapes, browser-profile access, privileged IPC and native bridges. Trusted review controls remain outside the artifact frame. Report sandbox capability failures and block the affected reader backend. [Reading Room isolation](READING-ROOM-AND-DECISION-SERVER.md)

Pop out the URL to Chrome, Arc or Safari in one click. The user may separately authorize attachment to one tab where supported, for installed extensions, password manager UI or existing sessions. Use CDP for supported Chromium debug profiles with a local endpoint, or an explicitly enabled tab-scoped extension bridge for existing profiles where supported. Safari uses a supported extension or WebDriver mode with its own capability limits. Chrome restricts remote-debugging flags for its default profile. Pop-out transfers the URL only. The browser handles sign-in and password manager surfaces directly with the person. [Chrome remote-debugging policy](https://developer.chrome.com/blog/remote-debugging-port)

`preview_*` discovers capabilities and supports accessibility snapshot refs, click, type, select, screenshots, filtered console and network logs, viewport presets, dark/light override and recording where supported. Refs expire on navigation or document replacement. The broker enforces tab, origin and action scope, strips credentials from telemetry, masks sensitive fields, and requires a fresh grant for scope changes. Recording is visible, opt-in and subject to retention. Report unsupported operations per backend.

## Embedded iOS and Android devices

A pane presents hardware-decoded or local GPU-imported frames. A bounded latest-frame queue drops stale frames. Frame metadata carries device generation, orientation, dimensions and timestamps. Translate pointer, swipe and keyboard events only against current geometry and send typed deep links to the selected device. Input follows a single controller lease. A handoff to a human pauses agent input before control changes hands.

| Platform | Capture and transport | Input and lifecycle |
|---|---|---|
| iOS on local macOS | CoreSimulator and `xcrun simctl` for lifecycle, ScreenCaptureKit filtered to the selected Simulator window, IOSurface to GPU, 60 fps target | Device-scoped input adapter for translated gestures and keys, `simctl` for supported lifecycle and deep links, one-click pop-out to Simulator.app |
| iOS on remote Mac | Same capture in the remote signed-in GUI session via authenticated SSH, with pinned host identity and compressed frames | Remote helper verifies simulator identity and permission, loss of SSH ends control and invalidates refs |
| Android on macOS, Windows and Linux | Headless `emulator -no-window` or authorized USB/Wi-Fi handset, pinned scrcpy H.264/AV1 negotiated over local adb transport | Serial-bound scrcpy input, typed adb operations for lifecycle and deep links |

ScreenCaptureKit requires a capturable window and Screen Recording permission. Validate iOS gesture injection through a supported adapter on the targeted Xcode versions. When the window is unavailable or input is unsupported, report the reason and offer human pop-out. Benchmark iOS at 60 fps and Android at 60–120 fps where supported. Target Android local glass-to-glass latency below 30 ms on a qualified device; report input-to-visible and SSH latency separately. [Apple capture sample](https://developer.apple.com/documentation/screencapturekit/capturing-screen-content-in-macos) · [scrcpy video options](https://github.com/Genymobile/scrcpy/blob/master/doc/video.md)

`device_*` supports list, open, snapshot, tap, swipe, type, deep link, screenshot, recording and handoff through one host/device-bound session model. Pin the selected device before launching or sending input. Disconnect, rotation, replacement and capture denial invalidate affected frame references. Record only on request with a visible indicator and clear ownership.

## Governed native OS and Xcode computer-use

`crates/tamma-computer-use/` uses semantic `ax-ref=...` handles first and target-window vision when semantic coverage is insufficient. Refs bind session, window and snapshot generation. Pixel input requires a fresh approved-window frame and a current focus, bounds and hit-test check. Fail closed on overlays, focus races, secure fields, unavailable hooks or inability to identify the target. Never acquire or act on password managers, secure OS prompts or unlisted windows.

| Platform | Accessibility | Capture and input |
|---|---|---|
| macOS | AXUIElement | ScreenCaptureKit and CGEvent |
| Windows | IUIAutomation | Windows Graphics Capture and SendInput |
| Linux | AT-SPI2 | XDG ScreenCast/RemoteDesktop portals with PipeWire and compositor-managed input |

The broker grants explicit, expiring per-app/per-window leases with visible active-control borders. Human mouse movement pauses queued input immediately and requires explicit resume after scope revalidation. The global `⌘⇧Esc` kill switch on macOS, with platform equivalent on Windows/Linux, revokes control, flushes queues and releases synthetic pressed state. A lease binds process instance, window, controller, allowed actions and a monotonic expiry. Native permissions remain user-mediated. Hosts lacking a reliable kill, pause or capture boundary withhold control. Human takeover, observer loss, app restart, lock and broker loss invalidate or pause leases. The Autonomy Dial may require more approvals; it never overrides hard restrictions.

Before effects record admission in the DCB log and recheck live policy and lease generation immediately at dispatch. Record grants, denials, dispatches, outcomes, pauses and revocations with thread and action correlation. Store redacted metadata, with scoped and expiring media references when authorized. After a crash, uncertain GUI effects require reconciliation and fresh consent. Replay never injects input.

The Xcode adapter prefers typed `xcodebuild`, `xcrun simctl` and SwiftPM calls for build, test, simulator lifecycle and diagnostics. Discover Xcode MCP capabilities and apply the same workspace and governance rules. Use governed AX for Xcode Previews and native IDE interactions where structured commands lack coverage. Bind project, workspace, scheme, destination and build log. Show signing changes and credential dialogs to the human; permitted non-secret dialogs use normal lease rules with an explicit grant for any new window. Terminal, script and tool entry points cannot inherit OS input authority.

The Lawh decision selects the default among explicit leases, confirmation for each mutating GUI action, and isolated VM/container desktop only. Hard app exclusions, per-target authority, pause, kill and audit apply to every enabled mode.

## Pure-Rust CLI and TUI

`crates/tamma-cli/` uses `clap` and `ratatui`. Ship a single native executable with `tammad` compiled in and a daemon entry mode; retain legacy daemon invocation through installer aliases where required. The native CLI/TUI needs zero Node.js. The optional legacy provider/engine bridge is a separate migration decision. The TypeScript/Ink client is the alternative pending Lawh selection.

Preserve `init`, `start`, `status`, `inbox`, `dial`, `accounts`, `threads`, `cost`, `pair`, `replay` and `desktop`, including existing flags, output schemas, exit status, config discovery and redirects established by parity fixtures. Use authenticated socket/named-pipe IPC and cursor-based subscriptions. Help and parsing avoid daemon boot. Read-only replay reads durable history. Restore terminal state on errors and exits. Measure <15 ms cold startup and ~10 MiB peak CLI RSS on documented reference hardware with repeated standalone and daemon-attached runs. Measure daemon bootstrap separately.

## Release evidence

Qualify both proposed shell hosts for native child geometry and Reading Room isolation before selecting a default. Exercise restart/profile separation, unsupported external attachment, remote disconnect, focus races, secret dialogs, emergency revocation and reconnect. Check CLI compatibility with existing configuration and daemon history. Report measured metrics per platform, backend and workload alongside each story’s traceability matrix.
