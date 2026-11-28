# @tamma/desktop — TammaDesktop shell (Story D5-1)

Tauri 2 + Svelte 5 (Runes) native control plane for `tammad`, implementing the
locked 4-zone focus-first layout from
[DESKTOP-UI-UX-DESIGN §2–3](../../docs/design/DESKTOP-UI-UX-DESIGN.md).

```bash
pnpm install
pnpm --filter @tamma/desktop dev        # browser dev server on :1420 (demo daemon)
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

`⌘K` opens the command palette (layout, panes, task-divider jump, project switch, Quit UI / Stop daemon). `F6` cycles focus regions. On Windows/Linux, `⌘` is `Ctrl`.

## Anti-leak architecture

- **One subscription.** `src/lib/stores/daemon.svelte.ts` is the singleton rune store and owns the only event subscription. Events are coalesced by `EventBatcher`: a 16 ms window, widening to 33 ms (30 fps) while bursts continue. `src/lib/ipc/tauri-transport.ts` is the only module allowed to call `listen()`, and `anti-leak.test.ts` enforces that.
- **Virtualized streams.** The orc thread and sub-thread logs render through `VirtualStream.svelte` (`@tanstack/svelte-virtual`, rows keyed by `item.id`). The same static test checks that every `{#each}` is keyed and that streaming rows use no transitions.
- **Honest state.** Sends, steers, dial changes and completion flags are receipted commands. The UI changes only when the daemon's event arrives.

## Transports

`selectTransport()` composes two sources:

- The **native shell**: Tauri commands plus the `tammad:events` channel, used for lifecycle, menu/tray and deep-link events.
- A **data source**: until the D1-1 daemon client exists, this is the in-process `DemoTransport`. It performs a real `daemon.hello` negotiation via `@tamma/document-contracts`, and the UI labels its data **Demo data**.

In a plain browser (`pnpm dev`, tests), only the demo transport runs, and native-only commands fail with `DEMO.NATIVE_UNAVAILABLE`.

## Native host (`src-tauri/`)

- **Own Cargo workspace:** `src-tauri/Cargo.toml` has its own `[workspace]` table, so this crate stays independent of the daemon workspace at the repo root.
- **Least privilege:** the CSP is restrictive and `capabilities/main-window.json` grants only `event:listen/unlisten` plus the app's own typed commands. No fs, shell, opener, keychain or deep-link plugin is exposed to the frontend. A navigation guard blocks any non-bundled origin.
- **Single instance and deep links:** a second launch is forwarded to the running app. `tamma://` links are validated against a closed schema (`deep_link.rs`). `new` links only stage a composer draft after the user confirms.
- **Detach on close:** closing the window detaches the UI (hide or destroy, configurable). **Quit UI** and **Stop daemon** are separate actions; only a confirmed stop requests a drain (`lifecycle.rs`).
- **Tray and app menu:** items Open, New Workflow, Inbox, Palette, Settings, Open in Terminal, Stop Tamma Daemon… and Quit TammaDesktop UI (daemon keeps running).

## Not in this slice (tracked follow-ups)

- **D1-1 daemon client:** the native socket/pipe client. `daemon_status` reports `connected: false` and `stop_daemon` returns `DAEMON.CLIENT_UNAVAILABLE` rather than pretending.
- **`tauri-specta` binding generation:** today the TS types in `src/lib/ipc/types.ts` mirror the Rust serde shapes by hand, and Rust tests pin those shapes.
- **Remaining D5-1 platform work:** signing, notarization and the updater; keychain brokering; native notifications; RSS/latency telemetry.
- **Later D5 stories:** embedded preview and simulator surfaces (D5-5), and the diff/PR inspector (D5-4).
- **CI coverage:** the desktop crate is not yet built by CI. The root Rust job only covers the root Cargo workspace.
