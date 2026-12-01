# @tamma/desktop — TammaDesktop (Stories D5-1 … D5-5, D9-4 UI)

Tauri 2 + Svelte 5 (Runes) native control plane for `tammad`, implementing the
locked 4-zone focus-first layout from
[DESKTOP-UI-UX-DESIGN §2–3](../../docs/design/DESKTOP-UI-UX-DESIGN.md).

```bash
pnpm install
pnpm --filter @tamma/desktop dev        # browser dev server on :1420 (offline)
pnpm --filter @tamma/desktop tauri dev  # native shell (needs the Rust toolchain)
pnpm --filter @tamma/desktop typecheck && pnpm --filter @tamma/desktop test && pnpm --filter @tamma/desktop build
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml
```

## Layout

| Zone | Toggle | Component |
|---|---|---|
| Left Nav: Scratch, Active Projects, Completed (manual flag), bottom bar | `⌘B` (fully removed, 0 px) | `src/lib/components/nav/` |
| Center orc thread: top bar, dividers, intervention cards, composer | `⌘\` Zen (hides the other three) | `src/lib/components/canvas/` |
| Bottom sub-thread dock: tabs, `Done (N)`, split, maximize, strip | `⌘J` | `src/lib/components/dock/` |
| Right pane: Lawh / Browser / Simulator / Diff·PR, Auto-open, Open Externally ↗ | `⌘⇧B` | `src/lib/components/right/` |

The Left Nav bottom bar (**Settings · Usage · Tasks · Reading**) and the top-bar quota pill open **global views** inside the center zone, so the 4-zone shell never changes shape. `Esc` or **Back to orc** returns to the thread.

| View | What it does | Component |
|---|---|---|
| Config Studio | Simple Mode and two-way-synced Power TOML (line-numbered errors). Presets: Balanced 75, Multi-Sub Optimizer, Strict Review, Full Auto. Also per-task model priority, role allow/deny chips, live **Simulate Routing**, per-section Reset, Undo, and an **Ask orc to configure** diff preview card | `views/ConfigStudio.svelte`, `lib/config/` |
| Providers & Quotas | Every subscription with three meters (Live, Passive, Plan Cap; hatched when unknown), Compatible Model Tiers, the failover trail, and the `PROVIDER.QUOTA.RECOVERED` switch-back indicator | `views/ProvidersDashboard.svelte` |
| Tasks | Synced issues by status, milestones and priorities. **Focus in orc** drops a task divider into the project thread | `views/TasksBoard.svelte` |
| Reading Room | Every Lawh decision across projects, with inline vote and lock. Always-escalate decisions need an explicit acknowledgement | `views/ReadingRoom.svelte`, `lawh/DecisionCard.svelte` |

The right pane tabs are:

- **Lawh:** the same interactive decision cards.
- **Browser:** a persisted URL and device preset. Live previews render in a separate unprivileged webview, because the app CSP keeps `frame-src 'none'`.
- **Simulator.**
- **Diff / PR:** a virtualized, turn-scoped hunk viewer with a file filter and a PR/checks card.

Every tab has **Open Externally ↗**, validated host-side (https anywhere, plain http only on loopback), and the persisted **Auto-open** switch.

`⌘K` opens the command palette (layout, panes, task-divider jump, project switch, Quit Tamma). `F6` cycles focus regions. On Windows/Linux, `⌘` is `Ctrl`.

## Anti-leak architecture

- **One subscription.** `src/lib/stores/daemon.svelte.ts` is the singleton rune store and owns the only event subscription. Events are coalesced by `EventBatcher`: a 16 ms window, widening to 33 ms (30 fps) while bursts continue. `src/lib/ipc/tauri-transport.ts` is the only module allowed to call `listen()`, and `anti-leak.test.ts` enforces that.
- **Virtualized streams.** The orc thread and sub-thread logs render through `VirtualStream.svelte` (`@tanstack/svelte-virtual`, rows keyed by `item.id`). The same static test checks that every `{#each}` is keyed and that streaming rows use no transitions.
- **Honest state.** Sends, steers, dial changes and completion flags are receipted commands. The UI changes only when the daemon's event arrives.

## Transports

`selectTransport()` picks the data source:

- **Native shell, `tammad` running.** On startup the Rust host discovers `TAMMA_HOME/daemon.pid` / `daemon.sock`. It verifies the endpoint (socket inside `TAMMA_HOME`, peer UID equals ours; on Windows, the pipe server PID matches the pid file). It then speaks tammad's framed JSON-RPC 2.0: a 4-byte big-endian length, a kind byte `0x01`, then JSON. The calls are `daemon.hello`, `ping`, `status`, `shutdown`, `events.subscribe`, `events.replay` and `command.submit`. The host hydrates recent history, subscribes from that cursor, and forwards everything on the single `tammad:events` channel. A live session starts from an **empty** projection. **Stop daemon** sends a real `daemon.shutdown` and reports *draining* only once tammad confirms.
- **Daemon offline.** The native shell attempts to start its bundled daemon. If the connection fails, the UI shows the reason and offers Reconnect. Shell commands remain available.
- **Plain browser.** The frontend opens offline. Daemon commands report `DAEMON.NOT_CONNECTED`.

### Live event contract

Chat calls `orc.chat`. Direct messages use `thread.send` for delegated threads and `provider.turn.steer` for live workflow stages, followed by `orc.steer_mirror`. Tool approvals use `provider.turn.approval.respond`.

The following UI commands become validated DCB events. Each is submitted with a UUIDv7 `command_id`, and the UI receipt is `committed`, `denied` or `unknown`.

| Command | Event |
|---|---|
| `set_project_completed` | `PROJECT.COMPLETION.FLAGGED` |
| `task_focus` | `ORC.FOCUS.REQUESTED` |

`src/lib/stores/projection.ts` projects committed events into UI state. The full list of types it understands is `PROJECTED_TYPES`. Payloads are type-checked field by field, events are de-duplicated by decimal `seq`, and unknown types appear only in the raw DCB log.

Test against a real daemon:

```bash
cargo run -p tammad -- run --home /tmp/td-live &
TAMMA_DESKTOP_LIVE_HOME=/tmp/td-live cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml real_tammad_smoke -- --ignored --nocapture
```

## Mobile companion

- **Settings → Devices** manages **Allow phones on local network**, **Use Tamma relay when away**, QR pairing, 4-character approval, and confirmed revocation for the native iOS and Android companions.
- Paired phones use the daemon's restricted remote gateway for live Inbox, chat, workflow/diff, usage, and event-resume traffic; terminal and local-only administration methods stay unavailable remotely.
- The relay carries end-to-end encrypted traffic and can hold prompts and steering for up to 24 hours. Tailscale/Cloudflare Tunnel connectors and hosted push are not built yet.
- See the [Mobile Companion guide](../../docs/guides/MOBILE-COMPANION.md) for user setup and the [implemented architecture and gaps](../../docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md) for protocol details.

## Native host (`src-tauri/`)

- **Own Cargo workspace:** `src-tauri/Cargo.toml` has its own `[workspace]` table, so this crate stays independent of the daemon workspace at the repo root.
- **Least privilege:** the CSP is restrictive and `capabilities/main-window.json` grants only `event:listen/unlisten` plus the app's own typed commands. No fs, shell, opener, keychain or deep-link plugin is exposed to the frontend. A navigation guard blocks any non-bundled origin.
- **Single instance and deep links:** a second launch is forwarded to the running app. `tamma://` links are validated against a closed schema (`deep_link.rs`). `new` links only stage a composer draft after the user confirms.
- **Quit Tamma** is available in the window, command palette, application menu on macOS, and tray. Press Cmd+Q on macOS or Ctrl+Q on Windows and Linux. Quit stops the service started by Tamma Desktop. A service started separately from the terminal keeps running.
- When agents are working, choose **Quit**, **Keep running in background**, or **Cancel**. The background option hides the window and keeps the tray available. Click a completion or decision notification to reopen the relevant thread.
- Windows and Linux use the same quit flow when the last window closes. macOS normally keeps the app in the menu bar. Settings → General & Appearance includes **Keep running when the window is closed** for an explicit preference. Reopen Tamma from the tray, dock, or launcher.
- The tray offers **Open Tamma**, **New workflow**, **Settings**, and **Quit Tamma**.

## Experimental (developer) flags

Unfinished features are gated behind launch flags and hidden from the UI by default. Pass a comma-separated list on the command line or via environment variable when starting the desktop app:

```bash
# Enable Arabic and right-to-left layout
tamma-desktop --experimental=arabic
# or
TAMMA_EXPERIMENTAL=arabic pnpm --filter @tamma/desktop tauri dev
```

| Flag | Effect |
|---|---|
| `arabic` | Exposes Arabic (`ar`) and right-to-left layout in the language picker, status bar, and command palette. Without it, the app stays in English/LTR even if `"ar"` was previously saved. |
| `browser` | Exposes the unfinished Browser preview tab in the right pane and its "Open browser preview" command-palette entry. Without it, the tab is hidden and any previously saved `"browser"` tab falls back to Decisions. |
| `simulator` | Exposes the unfinished Simulator tab in the right pane and its "Open simulator" command-palette entry. Without it, the tab is hidden and any previously saved `"simulator"` tab falls back to Decisions. |

## Not in this slice (tracked follow-ups)

- **Producers for richer events.** tammad does not emit `PROVIDER.*`, `TASK.ISSUE.SYNCED`, `LAWH.DECISION.PUBLISHED` or the other projected types yet. Until it does, those live panels show honest empty states.
- **`WORKSPACE.DIFF.CAPTURED` blobs.** Resolving them waits for the D5-4 diff reader. Live diffs appear once they are projected.
- **`tauri-specta` binding generation.** TS types still mirror the Rust serde shapes by hand, and Rust tests pin those shapes.
- **Remaining platform work.** Signing, notarization and the updater; keychain brokering; native notifications; the embedded preview/simulator webviews.

Settings use typed `daemon_call` operations for provider fallback orders, the governance dial and validated local config.
