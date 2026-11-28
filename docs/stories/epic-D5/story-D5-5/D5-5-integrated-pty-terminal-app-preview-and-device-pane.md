# Story D5-5: Integrated PTY Terminal, App Preview & Device Pane

Status: drafted

## User Story

As a **developer testing autonomous changes without leaving TammaDesktop**,
I want a worktree-bound xterm.js PTY drawer, an embedded App Preview with daemon-owned dev-server port discovery and a live/replay mini-player, and an iOS/Android Device Simulator pane,
So that I can run, inspect and interact with the exact workflow's app while terminal output, ports, screenshots, input and process ownership remain secure, reconnectable and bounded.

## Priority

P1 — These panes complete the inner-loop development experience after core shell/canvas/review surfaces. They are high-value integrations but depend on native PTY/process/device capabilities and must degrade honestly where a runtime is unavailable.

## Scope

- Implement the **collapsible Right Pane (`⌘⇧B`)** hosting **Reading Room / Lawh Decisions**, **Persistent `wry` App Preview / Browser**, **60fps iOS/Android Device Simulator**, **Turn-Scoped Diff / PR**, and **Worktree PTY Terminal** — with **Auto-open** (user-toggleable; automatically slides open when `orc` publishes a Lawh decision, boots a Browser preview, or launches a Simulator) and an **`Open Externally ↗`** action on every tab (default browser, native `Simulator.app`, forge PR, or external terminal).
- Implement Unix PTY/Windows ConPTY sessions bound to registered workflow worktrees, xterm.js rendering, reconnect/resize/writer leases and bounded scrollback.
- Implement governed dev-server lifecycle, child-process-tree port discovery, isolated embedded preview navigation and a live/checkpoint mini-player.
- Implement installed iOS Simulator/Android Emulator discovery and controlled app/session/log/screenshot/input panes through native host adapters.
- Add process/device ownership, detach/stop semantics, resource limits, privacy and platform-availability diagnostics.

Out of scope: bundling Xcode/Android SDKs or simulator runtimes, arbitrary host port scanning, exposing a privileged browser to app content, remote mobile PTY protocol internals (D7), and faking unavailable devices/previews with static success screenshots.

## Acceptance Criteria

1. **PTY sessions are bound to the exact worktree.** Creating a terminal requires a registered project/workflow/worktree and validates its canonical cwd. Unix uses a native PTY and Windows uses ConPTY with the user's configured shell/profile through a governed explicit create action. Launch environment is curated/sanitized, initial dimensions and shell integration are correct, and the original user checkout cannot be replaced by an arbitrary frontend path/command.
2. **Terminal streaming is compatible, bounded and reconnectable.** xterm.js supports Unicode, colors, alternate screen, bracketed paste, resize, scrollback and canvas/WebGL-with-fallback rendering. Daemon output uses ordered chunks/cursors and per-session 5k-line/8 MiB caps with truncation markers/backpressure; reconnect resumes available scrollback without duplicate input/output. Closing the pane unsubscribes, not kills, the session.
3. **Terminal ownership and process cleanup are explicit.** Local/remote input uses the daemon's single-writer lease with clear takeover/expiry; observers cannot inject keystrokes. Raw keystrokes are never emitted into DCB/log telemetry. Detach/close leaves the shell alive; explicit terminate/kill targets only the daemon-owned process group/tree after identity/fencing checks, reports still-running children and never signals an unrelated reused PID.
4. **Dev-server discovery proves port ownership.** A project-defined governed command starts in the workflow worktree with sanitized environment and bounded logs. `tammad` discovers listening loopback ports from the owned child process tree, corroborates output hints with live socket/process ownership/liveness, handles multiple ports/frameworks/collisions/restarts and labels host/port/observation state. It never scans/exposes unrelated machine services or claims a URL is ready merely because stdout matched a regex.
5. **Collapsible Right Pane auto-opens cleanly, offers `Open Externally ↗`, and keeps App Preview isolated.** The Right Pane (`⌘⇧B`) hosts tabbed **Lawh / Reading Room**, **Browser / App Preview**, **iOS/Android Simulator**, and **Diff / PR** surfaces; it supports a persisted **Auto-open** toggle (default ON: automatically opens when `orc` publishes a Lawh decision, starts a preview, or boots a Simulator) and an **`Open Externally ↗`** button on every tab (opening Lawh/Preview URLs in the default browser, Simulator in native `Simulator.app`, or PR on the forge through the native broker). Users can start/stop/restart dev servers, select a discovered server/port/path, reload/back/forward, and choose responsive viewport presets/zoom. App content runs in a separately isolated unprivileged webview/origin/profile without Tauri privileged IPC/keychain/fs/shell access; unavailable/crashed servers show real status/logs.
6. **The mini-player distinguishes live and replay.** Live mode mirrors the selected preview into a compact resizable/focusable player with connection state and controls. Replay mode plays user-enabled captured screenshot/input checkpoints with timestamp/turn/workflow IDs, play/pause/seek/speed and Return Live; frames/input are bounded local blobs/events and replay never re-executes app/dev-server/device actions. Missing capture support/frames produces an honest empty/unsupported state rather than a fabricated animation.
7. **Device discovery and availability are truthful.** Native adapters enumerate installed runtimes/devices and capabilities. iOS Simulator is offered only on supported macOS hosts with Xcode/runtime tooling; Android Emulator is offered only with a compatible installed SDK/emulator/runtime. Linux/Windows iOS, missing SDKs, no booted device, unsupported architecture and failed tooling display actionable unavailable/error states and never silently download huge toolchains or report a fake device.
8. **Device app/session controls work within explicit ownership.** For a selected workflow/build artifact/device, users can install/launch/relaunch/stop the app, send deep links, rotate/resize, view bounded logs and capture/stream screenshots, and send tap/text/key input only while holding the pane's writer/control lease. Artifact/device IDs and commands are validated native arguments, stale sessions are fenced, closing detaches rather than killing the simulator, and explicit shutdown affects only the selected owned device/app according to the displayed action.
9. **Privacy, accessibility and resource budgets hold across panes.** Terminal/device/preview content and screenshots are excluded from generic native notifications and broad analytics; secret-like log patterns are redacted where feasible without claiming perfect terminal secrecy. Keyboard/F6 access, focus-visible controls, accessible labels, reduced-motion replay and input-focus safeguards prevent accidental keystroke routing. Inactive panes unsubscribe/throttle streams, inactive capture is bounded, and representative PTY/preview/device sessions meet D5-6 frame/memory/CPU gates without breaking Desktop idle budget after close.
10. **Real platform E2E passes or explicitly reports capability absence.** Packaged tests exercise interactive PTY echo/resize/reconnect/process-tree cleanup on macOS/Windows/Linux, actual owned test dev servers/port restart/preview isolation, mini-player live/capture/replay, and iOS/Android app smoke on appropriately provisioned runners. Unsupported host/runtime tests verify the exact unavailable path; no simulator/device work is simulated as successful in unit-only evidence.

## Dependencies

- **Prerequisite:** D2 `tamma-pty`, process groups/ConPTY, Git worktrees, dev-server supervisor/port discovery and blob/cursor streaming; D5-1 secure native WebViews; D4-5 action governance.
- **Integration:** D5-3 selection/status, D5-6 rendering/performance/keyboard infrastructure; D7 remote single-writer terminal/device semantics when enabled.
- **External platform capability:** Installed Xcode/iOS runtimes or Android SDK/emulator and provisioned CI hardware for corresponding real smoke tests.

## Estimated Effort

8–10 days

## Dev Notes

- Terminal input is intentionally not an auditable prompt transcript. Record session/control/process lifecycle and bounded output blobs, not raw keystrokes in events.
- Port discovery must use process ownership plus socket/liveness checks. Framework output regexes are hints, not proof.
- Preview content is potentially hostile project code. It must not inherit the main Tauri application's capabilities, origin, cookies or navigation authority.
- Screenshot replay is a historical view like DCB time travel: it never resubmits input to the live app/device.
- Device support is capability-matrix based. A compile-time cross-platform shell does not make iOS simulation available on Windows/Linux.
