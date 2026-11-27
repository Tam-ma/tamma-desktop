# Implementation Plan — Story D5-5: Integrated PTY Terminal, App Preview & Device Pane

## Scope & Deliverable

Deliver worktree-bound Unix PTY/Windows ConPTY drawer sessions with xterm.js and writer leases; governed dev-server lifecycle and ownership-proved port discovery; isolated embedded App Preview and live/checkpoint mini-player; and capability-detected iOS/Android simulator pane with validated app/session/log/screenshot/input controls. Include reconnect/backpressure/process cleanup, privacy/accessibility/resource gates and real platform-provisioned E2E.

## Pre-Reading

- `docs/stories/epic-D5/story-D5-5/D5-5-integrated-pty-terminal-app-preview-and-device-pane.md` — acceptance criteria, ownership and availability rules.
- D2 `tamma-pty`/ConPTY, process groups, worktree registry, dev-server process/port discovery, sequence streams and 5k-line/8 MiB blob limits.
- D5-1 Tauri capabilities/multi-webview security/native external broker and D5-6 frame/resource/keyboard harness.
- D4-5 process/effect governance and D7 remote single-writer leases if remote control is enabled.
- Workspace xterm.js/renderer/addon versions and native device-host bridge dependencies confirmed in manifests before implementation.
- Supported Xcode/iOS and Android SDK/emulator command/tool contracts and CI capability matrix; do not assume runtimes exist on every host.

## Design Decisions

- **D1 — Daemon owns every execution resource; panes are attachments.** PTY/device/dev-server processes have daemon IDs, generation/fencing tokens and process/device identity. Closing a pane detaches; explicit stop/terminate acts only on the selected owned resource.
- **D2 — Terminal input and output have different audit rules.** Ordered output chunks/scrollback are capped blobs/cursors. Keystrokes are ephemeral writer-session input and never broad DCB/log content; lifecycle/control operations are audited.
- **D3 — Port discovery is ownership + liveness, not regex-only.** Native socket/process-tree inventory finds candidate listeners owned by the dev-server tree; output hints aid selection; loopback HTTP/TCP liveness confirms readiness. Other host services are invisible/unavailable to the pane.
- **D4 — App content gets a separate unprivileged browsing context.** No main-window Tauri IPC/capability inheritance, shared credentials or arbitrary navigation. Each workflow preview gets isolated storage/origin policy and allowlisted native external navigation.
- **D5 — Mini-player replay is captured media, not execution.** Opt-in turn/checkpoint screenshots and normalized input metadata are immutable historical frames. Seek/play changes only renderer playback; live controls are disabled until Return Live and current attachment/generation validation.
- **D6 — Device adapters expose capabilities before controls.** Discovery returns platform/runtime/device/status/unavailable reason. Frontend renders controls only from real capabilities; native adapters use direct validated arguments and generation fencing, never frontend-provided shell strings.
- **D7 — Inactive panes throttle/detach heavy work.** Unsubscribe terminal/device streams, stop screenshot capture/player timers, and preserve process state. Reopen uses snapshots/cursors. Resource budget returns to idle after pane close, even if external execution continues in daemon.

## Implementation Steps

1. **Define session/capability/stream contracts.** Add PTY create/attach/input/resize/writer/detach/terminate, dev-server/port DTOs, preview session/navigation/capture/frame, device capability/session/input/log/screenshot and common generation/cursor/error schemas.
2. **Implement native PTY lifecycle.** Bind canonical worktree/cwd and governed shell profile, curated env, Unix PTY/ConPTY creation, process-group identity/fencing, dimensions and detach/terminate/graceful-kill escalation. Verify only owned trees are signaled.
3. **Build terminal streaming and drawer UI.** Integrate selected xterm.js renderer/addons, ordered chunk/cursor/backpressure, 5k-line/8 MiB scrollback/truncation, reconnect/snapshot, resize, Unicode/alt-screen/bracketed paste, canvas/WebGL fallback and keyboard-safe writer lease/takeover indicators. Add tabs/restoration and explicit close-vs-terminate actions.
4. **Implement dev-server supervisor and discovery.** Add governed project-defined start/stop/restart in worktree, bounded logs/env/port hints, child-tree socket ownership and loopback liveness probing, multi-port selection/collision/restart generations and accurate ready/failed/stale status. Exclude unrelated listeners.
5. **Implement isolated App Preview.** Create separate unprivileged webview/origin/profile per workflow, restricted navigation/origin/path validation, start/stop/reload/back/forward/viewport/zoom controls, safe external broker, crash/unavailable/logs states and cleanup of isolated storage according to retention policy. Add no privileged bridge to app content.
6. **Implement mini-player live/capture/replay.** Add compact player controls, live attachment, opt-in bounded screenshot/input checkpoint capture tied to turn IDs, frame/index storage, play/pause/seek/speed/Return Live, reduced-motion behavior and unsupported/no-frames states. Ensure replay emits zero live input/server/device commands.
7. **Implement native device discovery/adapters.** Enumerate installed iOS/macOS and Android capabilities/runtimes/devices with actionable errors; validate selected artifact/device/runtime and direct native tool invocation. Add boot/attach/detach/app install/launch/relaunch/stop/deep-link/orientation/log/screenshot/input generation fencing and explicit shutdown ownership.
8. **Build Device Simulator pane.** Render capability/unavailable/setup states, device/app selector, bounded screenshots with backpressure, logs/deep-link/build status, viewport/orientation and tap/text/key input with control lease/focus protection. Closing detaches; stale frames/input responses are discarded by generation.
9. **Integrate privacy/accessibility/resource telemetry.** Exclude content from generic notifications/analytics, apply log redaction where feasible, cap frame/log retention, label raw terminal/screenshot sensitivity, implement F6/keyboard/focus-visible/accessible controls and throttle/unsubscribe inactive panes. Feed process/memory/CPU/frame metrics to D5-6.
10. **Run real and capability-matrix verification.** Execute standard frontend/Rust/workspace checks, PTY/ConPTY integration on three OSes, real test dev-server/multi-port/restart/security tests, capture/replay purity and provisioned iOS/Android smoke; on unsupported runners assert exact unavailable behavior. Benchmark active/inactive/closed resource usage and keyboard flows.

## Data/Schemas

```text
terminal_sessions {
  terminal_id TEXT PRIMARY KEY, workflow_id TEXT, worktree_id TEXT,
  cwd TEXT, shell_profile TEXT, process_group_identity TEXT,
  generation INTEGER, writer_attachment_id TEXT NULL,
  state TEXT, scrollback_start_seq INTEGER, scrollback_end_seq INTEGER,
  scrollback_truncated INTEGER, created_at TEXT, detached_at TEXT NULL, ended_at TEXT NULL
}

preview_servers {
  server_id TEXT PRIMARY KEY, workflow_id TEXT, worktree_id TEXT,
  process_group_identity TEXT, generation INTEGER, command_profile TEXT,
  state TEXT, ports_json TEXT, selected_port INTEGER NULL,
  log_blob_sha256 BLOB NULL, observed_at TEXT, ended_at TEXT NULL
}

preview_frames {
  frame_id TEXT PRIMARY KEY, workflow_id TEXT, preview_session_id TEXT,
  turn_id TEXT NULL, seq INTEGER, captured_at TEXT,
  screenshot_blob_sha256 BLOB, input_metadata_json TEXT NULL,
  viewport_json TEXT, UNIQUE(preview_session_id, seq)
}

device_sessions {
  device_session_id TEXT PRIMARY KEY, workflow_id TEXT,
  platform TEXT CHECK(ios|android), runtime_id TEXT, device_id TEXT,
  artifact_id TEXT NULL, generation INTEGER, owner_identity TEXT,
  state TEXT, writer_attachment_id TEXT NULL,
  log_blob_sha256 BLOB NULL, last_frame_seq INTEGER,
  created_at TEXT, detached_at TEXT NULL, ended_at TEXT NULL
}
```

Output/log/screenshot blobs are user-only, capped and excluded from broad telemetry. Raw terminal keystrokes do not get a persisted content column. Device runtime/tool paths and environment secrets are redacted from DTOs except safe diagnostics needed for setup.

## Events

- `PTY.SESSION.CREATED|ATTACHED|DETACHED|RESIZED|WRITER_CHANGED|TERMINATED|FAILED` — session/worktree/generation/process identity and reason; no raw input.
- `PTY.OUTPUT.APPENDED|TRUNCATED` — seq range/bytes/blob/truncation, output body only in bounded blob stream.
- `DEV_SERVER.STARTED|PORT_DISCOVERED|READY|RESTARTED|STOPPED|FAILED` — owned process/port/generation/liveness and safe log ref.
- `PREVIEW.SESSION.OPENED|NAVIGATED|CLOSED|CRASHED`, `PREVIEW.FRAME.CAPTURED|PRUNED` — approved origin/port/viewport/frame hashes, no cookies/tokens.
- `DEVICE.CAPABILITY.CHANGED|SESSION.ATTACHED|APP_LAUNCHED|DEEP_LINK_SENT|INPUT_STATUS_CHANGED|DETACHED|STOPPED|FAILED` — device/app/generation/receipt, no raw text input or secrets.
- `ACTION.GATE.*` and command receipts audit governed process/device effects.

## TDD Test Plan

- **PTY/ConPTY real integration** — interactive echo, colors/Unicode/alt-screen/bracketed paste, resize, cwd/worktree binding/env sanitization, disconnect/reconnect/cursor/truncation/backpressure, writer takeover/stale writer and raw-key telemetry absence.
- **Process ownership matrix** — pane close/detach survival, graceful terminate/child tree, crash/reused PID/stale generation, unrelated process never signaled and daemon restart reattachment/orphan reporting.
- **Dev-server real fixtures** — Node/static/test server chosen from existing workspace tooling, multiple ports/stdout hints/collision/restart/crash, owned-socket/liveness proof, unrelated listener exclusion and bounded/redacted logs.
- **Preview security/UI tests** — isolated origin/profile/no Tauri IPC/cookie isolation, allowed/denied navigation, external broker, viewport/history/reload/crash states and app-content XSS cannot reach main renderer/keychain/fs/shell.
- **Mini-player tests** — live attach/detach, opt-in capture/turn association/frame caps, play/pause/seek/speed/Return Live/stale generation/reduced motion/no frames and zero live commands during replay.
- **Device capability matrix** — macOS without Xcode/runtime, Windows/Linux iOS unavailable, Android missing SDK/runtime/device, unsupported architecture/tool failure and no automatic downloads/fake success.
- **Provisioned iOS/Android smoke** — real installed runtime/device, explicit test artifact install/launch/relaunch/deep-link/log/screenshot/tap/text/key/orientation, writer/stale session, pane detach and selected app/device stop only.
- **Privacy/accessibility tests** — notification/analytics content absence, secret-canary log handling, terminal/screenshot sensitivity labels, keyboard/F6/focus routing and accidental-input prevention.
- **Resource/performance tests** — active streaming/screenshot frame and CPU budgets, inactive throttling, close/unsubscribe memory return to idle baseline and D5-6 60 fps floor/120 Hz scenarios.
- **Standard packaged checks** — frontend/Rust/workspace checks plus three-OS PTY/dev-server E2E; real device evidence clearly tied to provisioned runners, not unit fakes.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — exact worktree PTY/ConPTY | Steps 1–2 | Real three-OS cwd/env/shell/create tests |
| 2 — bounded reconnectable terminal stream | Step 3 | xterm compatibility/cursor/truncation/backpressure tests |
| 3 — explicit writer/process ownership | Steps 2–3 | Lease/reused-PID/detach/kill ownership matrix |
| 4 — ownership-proved port discovery | Step 4 | Real multi-port/hint/collision/unrelated-listener tests |
| 5 — useful isolated App Preview | Step 5 | Separate-context/navigation/no-privilege/crash E2E |
| 6 — truthful live/replay mini-player | Step 6 | Capture/seek/Return-Live/no-effect/no-frame tests |
| 7 — truthful device capabilities | Steps 7–8 | Missing-runtime/platform/tool availability matrix |
| 8 — owned device app/input controls | Steps 7–8 | Provisioned iOS/Android real smoke and fencing tests |
| 9 — privacy/accessibility/resources | Step 9 | Leak/keyboard/focus/inactive/closed-resource audits |
| 10 — real E2E or explicit absence | Step 10 | Packaged three-OS + provisioned-device capability evidence |

## Risks & Mitigations

- **Preview app compromises the privileged Desktop WebView.** Mitigation: separate unprivileged context/origin/profile, no Tauri bridge, allowlisted navigation and XSS capability tests.
- **Port regex selects another user's/service's listener.** Mitigation: owned child-tree socket inventory + liveness proof and unrelated-listener negative tests.
- **Pane close kills a shell/device the user expected to keep.** Mitigation: detach default and explicit labeled terminate/shutdown actions with ownership/generation checks.
- **Reused PID/stale device generation signals the wrong resource.** Mitigation: native identity/fencing tokens, revalidation before signal/input and crash/reuse tests.
- **Screenshot replay accidentally submits live input.** Mitigation: historical player has no live command path until explicit Return Live; zero-effect replay tests.
- **Device tests pass only with mocks while real support is broken.** Mitigation: required smoke on provisioned macOS/Android runners and explicit capability-absence tests elsewhere; report real evidence separately.
- **Inactive streams violate idle memory/CPU budgets.** Mitigation: unsubscribe/throttle/cap captures and measure active/inactive/closed process-tree resource return.
- **Raw terminal/device text leaks credentials.** Mitigation: never audit raw keystrokes, bound/redact logs where feasible, restrict screenshots/blobs and label residual terminal secrecy limitations honestly.
