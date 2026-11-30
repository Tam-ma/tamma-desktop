# TammaDesktop

> **Single-machine autonomous development workstation — CLI Mode, Native Desktop Mode, and Mobile Remote Companion.**

TammaDesktop is the standalone, single-user product split out from [Tamma (`Tam-ma/tamma`)](https://github.com/Tam-ma/tamma) so that **Tamma** operates as a pure multi-tenant SaaS platform while **TammaDesktop** delivers Tamma's complete autonomous engineering engine locally on a single machine — unlocking **personal AI subscriptions & multi-account provider rotation** (Claude Max/Pro, ChatGPT Plus/Pro Codex, Antigravity, Kimi Code, GLM Agent, Cursor CLI, OpenCode, Gemini CLI, Pi, plus BYOK API keys) that cannot run in a multi-tenant cloud SaaS.

![Tamma Desktop Quiet Studio 4-zone workspace](docs/media/workspace-dark.png)

## Installation

### 1. Prebuilt Desktop Installers

Download the latest signed installer from **[desktop.tamma.dev](https://desktop.tamma.dev)** or [GitHub Releases](https://github.com/Tam-ma/tamma-desktop/releases/latest):

| Platform | Desktop App | CLI + Daemon (`tamma`, `tammad`) |
|---|---|---|
| **macOS (Apple Silicon)** | [`TammaDesktop-macos-arm64.dmg`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-arm64.dmg) | [`tamma-cli-macos-arm64.tar.gz`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/tamma-cli-macos-arm64.tar.gz) |
| **macOS (Intel)** | [`TammaDesktop-macos-x64.dmg`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-x64.dmg) | [`tamma-cli-macos-x64.tar.gz`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/tamma-cli-macos-x64.tar.gz) |
| **Windows (x64)** | [`TammaDesktop-windows-x64-setup.exe`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64-setup.exe) · [`.msi`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64.msi) | [`tamma-cli-windows-x64.zip`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/tamma-cli-windows-x64.zip) |
| **Linux (x64)** | [`TammaDesktop-linux-x64.AppImage`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.AppImage) · [`.deb`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.deb) | [`tamma-cli-linux-x64.tar.gz`](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/tamma-cli-linux-x64.tar.gz) |

Every release publishes a `SHA256SUMS.txt` manifest verified automatically by the install scripts below.

### 2. Install Script (macOS, Linux & Windows)

**macOS / Linux** (installs `tamma` + `tammad` into `~/.local/bin` with SHA-256 verification):

```sh
curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh
```

Useful flags:

```sh
# Also download the Desktop app installer (.dmg / .AppImage) into ~/Downloads
curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --desktop

# Pin a specific release tag
curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --version v0.1.0

# Build and install tamma + tammad directly from source using cargo
curl -fsSL https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.sh | sh -s -- --from-source
```

**Windows (PowerShell)**:

```powershell
irm https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.ps1 | iex
```

To also download `TammaDesktop-windows-x64-setup.exe`:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Tam-ma/tamma-desktop/main/scripts/install.ps1))) -Desktop
```

### 3. Homebrew (macOS & Linux)

A ready-to-use Homebrew Cask and CLI Formula live in [`packaging/homebrew/`](packaging/homebrew):

```sh
# Clone and install from local formula/cask (or mirror into Tam-ma/homebrew-tap)
git clone --depth 1 https://github.com/Tam-ma/tamma-desktop.git
brew install --formula ./tamma-desktop/packaging/homebrew/tamma.rb

# Build latest main from source via Homebrew:
brew install --HEAD ./tamma-desktop/packaging/homebrew/tamma.rb

# macOS Desktop GUI app (TammaDesktop.app):
brew install --cask ./tamma-desktop/packaging/homebrew/tamma-desktop.rb
```

### 4. Build from Source

**Prerequisites:**
- **Rust** `1.89+` (`rustup`)
- **Node.js** `22+` and **pnpm** `10+` (only needed for the Tauri Desktop app)
- **Linux Desktop builds only:** `sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libssl-dev pkg-config`

**CLI & Daemon (`tamma` + `tammad`):**

```sh
git clone https://github.com/Tam-ma/tamma-desktop.git
cd tamma-desktop

# Build release binaries
cargo build --release --locked -p tamma-cli -p tammad

# Or install directly into ~/.cargo/bin
cargo install --locked --path crates/tamma-cli
cargo install --locked --path crates/tammad

# Start the local daemon and verify
tammad run &
tamma status
```

**Desktop App (Tauri 2 + Svelte 5):**

```sh
pnpm install --frozen-lockfile

# Run in interactive dev mode (hot-reload UI + Rust host)
pnpm --filter @tamma/desktop tauri dev

# Build a native production installer (.dmg / .msi / .AppImage / .deb)
pnpm --filter @tamma/desktop tauri build
```

## Core Pillars

1. **Full Tamma Engine on One Machine** — Embedded SQLite WAL DCB Event Sourcing + projections + time-travel replay, all 17 Typed Work Documents, Universal `DocumentLifecycle` (`produce → validate → review → revise → accept`), ADL autonomous workflows, Resident Orchestrator Agent, Autonomy Dial (`70–100`), Task View inbox, and Action Catalog Governance — zero Docker, zero Postgres required.
2. **Multi-Account Subscriptions & Quota Auto-Failover** — T3 Code-inspired `ProviderDriverKind` / `ProviderInstanceId` multi-account isolation (multiple accounts per provider with isolated profiles & OS keychain credentials), live session/weekly/monthly quota window tracking, automatic failover across accounts/providers when weekly limits are reached, and portable `ContextHandoff` with native continuity.
3. **Two Local Modes Sharing One Native Daemon (`tammad`)**:
   - **CLI Mode** — Pure-Rust native CLI & `ratatui` TUI (`<15 ms` startup, `~10 MiB` RAM, zero Node runtime required) preserving and extending the `tamma` CLI (`init`, `start`, `status`, `inbox`, `dial`, `cost`, `pair`, `accounts`, `threads`, `desktop` & headless service mode).
   - **Desktop Mode** — Low-latency, low-memory, cross-platform **Tauri 2** native desktop app (macOS, Windows, Linux; target ≤40 MiB daemon idle, ≤180 MiB total desktop tree idle, ≤1s cold open, 120Hz/60fps UI) combining T3 Code/Claude Code/Codex control-plane UX (worktrees, turn-scoped diffs, PTY terminal, live app preview, PR/CI panel, command palette) with Tamma's autonomy drivetrain (Autonomy Dial, Task View, DAG board, Document Lineage, DCB Timeline Scrubber).
4. **Mobile Remote Companion (iOS & Android)** — native SwiftUI and Jetpack Compose apps pair with your desktop through a short-lived QR code and 4-character approval, then use live LAN or end-to-end encrypted relay connections. See [Mobile companion](#mobile-companion) for the implemented scope.
5. **Local Source Control, Multi-Forge PR/CI & Full Issue Tracker Connectors** — T3 Code-grade local source control (stacked PRs, PR watch, CI log tailing & reruns, inline review threads, AI review guides, merge readiness, branch/worktree stacks, multi-account Git/Forge identity) rebuilt natively on `tammad` + **full-fidelity issue tracker connectors** (not a limited flat bridge): full **Linear** connector (Teams, Initiatives, Projects, Milestones, Cycles, Parent/Sub-issue Epics, Priorities, Relations, Team Labels, Project Documents, Attachments, Webhooks), full **GitHub Issues & Projects v2**, and **Jira**, backed by OS keychain OAuth and an offline-capable local SQLite sync cache.

## Mobile companion

- Native [iOS/iPadOS](apps/ios) and [Android](apps/android) apps show Inbox decisions, threads/chat, workflows and diffs, usage, and settings from your paired computer; neither app exposes a terminal.
- Enable **Allow phones on local network** and optionally **Use Tamma relay when away** in **Settings → Devices**, then scan the QR code and approve the matching 4-character code.
- LAN/mDNS and Cloudflare relay connections are live, including event resume and encrypted offline holding for prompts and steering. Tailscale/Cloudflare Tunnel connectors and hosted push are not built yet.
- Read the [Mobile Companion guide](docs/guides/MOBILE-COMPANION.md) for installation, pairing, offline behavior, revocation, and troubleshooting; the [architecture note](docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md) lists the remaining scope.

## Rust Workspace (Epic D2 foundation)

| Crate | Purpose |
|---|---|
| [`tamma-core`](crates/tamma-core) | `AGGREGATE.ACTION.STATUS` event envelope, tags, decimal-string `Seq`, UUIDv7 command ids, protocol negotiation, `TAMMA_HOME` resolution, secret redaction |
| [`tamma-store`](crates/tamma-store) | Single-writer SQLite WAL DCB event store: immutable `dcb_events`/`dcb_event_tags`, transactional CQRS projections, `command_receipts`, 128-event cursor sync with snapshot fallback, historical replay, content-addressed blobs |
| [`tamma-git`](crates/tamma-git) | Safe system-Git runner (argv only, scrubbed env, literal pathspecs, unambiguous refs), daemon-owned worktree registry under `TAMMA_HOME/worktrees`, per-repo locks, restart reconciliation, turn checkpoints via a private index, turn-scoped paged diffs, guarded rollback |
| [`tamma-pty`](crates/tamma-pty) | Unix PTY / Windows ConPTY terminal supervisor: 5,000-line / 8 MiB scrollback ring with exact offsets and epoch-checked cursors, single-writer fencing lease, process-tree cleanup |
| [`tamma-providers`](crates/tamma-providers) | Multi-account provider instances isolated under `TAMMA_HOME/providers/<instance-id>` (scrubbed launch env, no ambient-credential fallback), `ProviderDriver` adapters for official CLIs plus scripted shims, 3-tier usage (live probe / passive headers / local plan caps), idempotent reset-credit redemption, ordered failover chains with verified switch-back, missed-turn `ContextHandoff`, and a cost ledger with hard budget veto |
| [`tamma-workflows`](crates/tamma-workflows) | The 17 typed work-document contracts (zod-parity validators, JCS digests, issue-anchored lineage), the universal lifecycle (produce → validate → bounded repair → single/panel review → bounded revise → orchestrator-routed accept) with durable bookmarks and fault-injection resume, the ADL catalog (research → plan → isolated-worktree TDD → CI/debug → diff review → governed push / PR / merge, dry run), the resident `orc` with a closed governed toolset, the 70–100 autonomy dial with an always-escalate floor, a revisioned Task View (first completion wins) and an at-most-once schedule ledger, all committed with their events through a transactional outbox under `TAMMA_HOME/workflows` |
| [`tamma-connectors`](crates/tamma-connectors) | Multi-account forge and tracker connectors under `TAMMA_HOME/connectors`: several accounts per host with staged credential rotation in a `0600` secret vault (SQLite keeps only opaque references), an offline SQLite sync cache with per-stream cursors and freshness, branch stacks from unpublished local parents with CAS restacks and a resumable `expected_head_sha`-guarded stack merge, one `ForgeConnector` contract for GitHub / GitLab / Gitea (PRs, anchored reviews, CI normalization, log tailing, selective job reruns), a complexity-bounded Linear GraphQL graph with offline navigation and conflict-retaining document publication, GitHub Projects v2 typed field updates and Jira sprint / transition discovery — every effect governed by the D4 Action Catalog and committed with its events through a transactional outbox |
| [`tamma-threads`](crates/tamma-threads) | Durable parent / child thread tree in `TAMMA_HOME/threads/threads.sqlite` (generation-fenced attempts, durable child notices that wake the parent `orc` across restarts, queue / steer / restart message modes with steers mirrored silently into the parent at zero `orc` tokens, fork and merge-back of typed outputs, subtree cancel that preserves dirty worktrees), local-only (ADR-D7) delegation of worktree children and multi-model-family review panels across D3 provider accounts with admission, failover and inspectable handoff, a builtin → global → repo → local/runtime catalog (roles, prompts, document templates, YAML workflows, provider chains, governance) with field-level provenance, pinned workflow versions and live governance floors, and the Ed25519-signed `tamma-local-export-v1` importer (verify-before-commit, idempotent source-ID mappings, re-authorization checklist instead of secrets) — all committed with their events through a transactional outbox |
| [`tamma-lawh`](crates/tamma-lawh) | Native Tamma Lawh, a standalone library with no `tammad` dependency, under `TAMMA_HOME/lawh`. It uses the workspace as the tenant boundary, with an SQLite WAL catalog scoped by tenant, HKDF per-tenant keys under a wrapped root key, and encrypted per-tenant blobs at `tenants/<tenantId>/blobs/<sha256>/<ulid>` with no cross-tenant dedup. Publishing is an atomic start → upload → commit with 500 files / 100 MB / 25 MB bounds, NFC paths, a MIME allowlist, a streaming secret scanner (422), `expected_base_version` CAS (409) and receipts. Search uses FTS5 with English + Arabic normalization and filters applied before ranking. Decisions use a 1..=5 agreement threshold, an append-only CAS answer log and an inbox. Comments are anchored. All 17 typed document publishers are included. Gate bindings resume workflow tasks exactly once. Agents pair with scoped keys, live tickets are single-use with a revocation fence, and the external Lawh connector blocks SSRF. Unknown and unauthorized resources share one 404, and every change is committed with its event through a transactional outbox |
| [`tamma-saqr`](crates/tamma-saqr) | Tamma Saqr secure remote access, a standalone library with no `tammad` dependency, under `TAMMA_HOME/saqr`. Pairing (D7-1) uses a short-lived `tamma://pair` QR, an Ed25519-signed host key bundle, a 4-character Crockford SAS that matches the mobile app, an explicit host approval queue with single-use, rate-limited invitations, RFC 9449 DPoP proofs and immediate revocation that crypto-shreds envelope keys and closes sessions. Transport (D7-2) runs `Noise_IK_25519_ChaChaPoly_SHA256`, checked against `snow`, with authenticated record framing and DPoP proofs bound to the channel. XChaCha20-Poly1305 offline envelopes are byte-compatible with `@tamma/saqr-protocol` and have durable dedup and sealed receipts. A route manager switches between LAN, Tailscale, Cloudflare Tunnel and the relay, resume uses `after_seq`, and a remote allowlist marks each method live-only or holdable. Recovery (D7-6) is an Argon2id + XChaCha20-Poly1305 backup holding the identity and a host-signed approval registry. Remote principals never get a PTY lease (`REMOTE.PTY_FORBIDDEN`) |
| [`tamma-saqr-ffi`](crates/tamma-saqr-ffi) | The UniFFI 0.29 bridge over `tamma-saqr` for the native companions, with a bundled `uniffi-bindgen` binary so Swift and Kotlin bindings are generated reproducibly from the compiled library. It exposes `parse_pairing_qr`, `derive_sas` and `SaqrPairingSession` (the host bundle is verified against the QR pins, and the pairing proof's `ath` binds the SAS transcript). `SaqrNoiseSession` runs the Noise IK session open with an `after_seq` resume cursor, DPoP-bound commands in bounded records, sealed offline commands and receipts. It also exposes `seal_envelope` / `open_envelope`, `build_dpop_proof`, the six-state `SaqrOfflineQueue` (latest-wins superseding, `command_id` idempotency, crash restore, `expired — not delivered`), the `after_seq` delta reconciler, the strict content-free `{ wakeCode }` validator and `assert_mobile_command_allowed` (`REMOTE.PTY_FORBIDDEN`). Only the macro expansion contains `unsafe`: every hand-written module is `#![deny(unsafe_code)]`. Tests pin `saqr-vectors.v1.json` and the checked-in Swift bindings |
| [`tamma-computer-use`](crates/tamma-computer-use) | The Epic D11 native runtime, a standalone library with no `tammad` dependency. Browser (D11-1): durable `0700` profiles with symlink refusal, ephemeral profiles removed on close, `aria-ref` snapshots that expire on navigation or document replacement, redacted console/network logs, viewport/appearance presets, opt-in visible recording, URL-only pop-out, single-tab external grants (loopback CDP only, never the default Chrome profile, human approval, origin-bound, expiring) and a cookie-free Reading Room. Devices (D11-2): pinned simulator/emulator/remote-Mac sessions (`simctl`, `adb`, SSH with a pinned host key), a latest-frame queue that drops stale frames, geometry-bound `dev-ref`s that expire on rotation, one controller per device and handoff that pauses the agent first. Computer-use (D11-3): human-approved per-window leases with `ax-ref`s, hard exclusions (password managers, secure prompts and fields, overlays), focus/overlay race checks, mouse auto-pause, a `⌘⇧Esc` kill switch that revokes, flushes and releases synthetic keys before it audits, policy modes, read-only replay that never injects and crash reconciliation of uncertain effects. Xcode (D11-4): typed `xcodebuild` / `swift` / `simctl` plans, diagnostics parsing, governed MCP discovery and signing changes that always escalate to a person. Admission events must be durable before any effect; outcome events fall back to a bounded retry outbox. Production defaults report capabilities owned by the Desktop broker as unavailable |
| [`tammad`](crates/tammad) | Headless Tokio daemon: single-instance lock, `0600` Unix socket / Windows Named Pipe, 1 MiB length-prefixed JSON-RPC 2.0, `daemon.*`, `events.*`, `command.submit`, `worktree.*`, `pty.*` (refused for remote `device:*` principals), Saqr `device.*` / `remote.*` / `backup.*`, `provider.*`, `document.*`, `workflow.*`, `orc.*`, `governance.*`, `task.*`, `schedule.*`, `connector.*`, `stack.*`, `forge.*`, `tracker.*`, `lawh.*` / `reading_room.*`, D11 `browser.*` / `device.session.*` / `computer_use.*` / `xcode.*`, D2-6 `daemon.telemetry` (DB/WAL sizes, checkpoint status, event count and throughput, IPC clients, PTYs, leases, outbox backlog, uptime, RSS) and `daemon.health.check` / `daemon.heal` with a self-healing watchdog (WAL passive/truncate checkpoints, stale-lease sweep, outbox retry, audited `DAEMON.HEALTH.*` events), redacted JSON logs, graceful drain |

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cargo run -p tammad -- run --home /tmp/tamma-dev     # start (or attach to) the daemon
cargo run -p tammad -- status --home /tmp/tamma-dev  # daemon.status as JSON
cargo run -p tammad -- stop --home /tmp/tamma-dev    # graceful shutdown
```

### Saqr TypeScript packages (Epic D7)

| Package | Purpose |
|---|---|
| [`@tamma/saqr-protocol`](packages/saqr-protocol) | The shared wire vocabulary used by the relay and TS/web tooling and, through pinned cross-language vectors in [`fixtures/saqr-vectors.v1.json`](packages/saqr-protocol/fixtures/saqr-vectors.v1.json), the Rust `tamma-saqr` crate. It covers relay framing with the envelope v1 routing header, the endpoint-only XChaCha20-Poly1305 sealed-envelope codec, an RFC 9449 DPoP builder and verifier, hold states, the six-state offline queue, the content-free `{ wakeCode }` push contract, the SAS and the versioned `PRIVACY_STATEMENT` |
| [`@tamma/saqr-relay`](packages/saqr-relay) | The reusable zero-knowledge relay core: a Worker plus a per-host Durable Object handling ingress, allowlist auth, offline holding, wake triggers and counters-only observability. [`apps/relay`](apps/relay) is the deployable wrangler entry, and its opacity gate scans both packages |

### Native iOS/iPadOS companion (Wave 11A)

[`apps/ios`](apps/ios) is a Swift 6 / SwiftUI package for iOS 18+ that also builds on macOS 15, so `swift build && swift test` runs on CI. `xcodegen generate` produces the app project, which links the Rust core through UniFFI.

| Target | Purpose |
|---|---|
| `TammaCore` | Domain models; Quiet Studio dark/light tokens (WCAG-AA tested, 44 pt targets); the adaptive layout engine (tab bar on compact iPhone, 2- or 3-column split on iPad, Stage Manager and foldables); the six-state offline queue; the LAN → Tailscale → Tunnel → Relay route manager; the QR + SAS pairing controller; the content-free wake evaluator; the Live Activity projector (30 s throttle, never a lock-screen Accept on always-escalate decisions); the zero-PTY guard; the view models for the five surfaces; and the `SaqrBridge` protocol with a pure-Swift reference adapter. Platform seams have mocks: Secure Enclave key wrapping, Live Activities, widget timelines and the Reading Room policy |
| `TammaUI` | SwiftUI surfaces: Inbox, `orc` Threads, Workflows & paged turn diffs, Quotas & Cost (hatched unknown and refill states), and Settings & Pairing. Also EN/AR (RTL) strings, and under platform guards: ActivityKit, WidgetKit providers, the opaque-origin `WKWebView` Lawh Reading Room and on-device Apple Speech |
| `TammaApp` | The `@main` entry. It uses `UniFFISaqrBridge` ([`apps/ios/Bindings`](apps/ios/Bindings)) when the `TammaSaqrFFI` framework is linked |

```sh
cargo test -p tamma-saqr-ffi
cd apps/ios && swift build && swift test
apps/ios/scripts/build-xcframework.sh && (cd apps/ios && xcodegen generate)
```

### Native Android companion (Wave 11B)

[`apps/android`](apps/android) is a Kotlin + Jetpack Compose + Material 3 Adaptive app with first-class Jetpack WindowManager foldable support. `:core:domain` is pure Kotlin/JVM (foldable posture engine, the five companion view models, the six-state offline queue, the zero-PTY contract); `:app` adds the Compose UI, Android Keystore vault, widgets, Live Updates and the Lawh Reading Room. It shares the Saqr protocol with iOS through `tamma-saqr-ffi`. See [`apps/android/README.md`](apps/android/README.md).

```sh
cd apps/android && ./gradlew -PjvmOnly=true :core:domain:test
```

The earlier Expo / React Native companion (`apps/mobile`) is retired; the native apps above supersede it.

### Lawh TypeScript packages (Epic D10)

| Package | Purpose |
|---|---|
| [`@tamma/lawh-viewer`](packages/lawh-viewer) | An opaque-origin `sandbox="allow-scripts"` + `referrerpolicy="no-referrer"` frame helper. A strict content CSP/header builder: `frame-ancestors`, a `Sec-Fetch-Dest` gate, `Vary`, `nosniff`, `no-referrer`, `no-store`. Four-hour HMAC version URLs whose bytes match the Rust signer (shared test vectors). An untrusted bridge with source, origin and generation binding, bounded outline/scroll/media/HTTPS-link requests, a user-activation check and rate limits. The RTL-aware media/SVG lightbox contract and a typed decision/comment client |
| [`@tamma/lawh-server`](packages/lawh-server) | Cloudflare deployment: an app Worker plus a separate exact content-origin Worker, a per-tenant SQLite Durable Object and a hibernating per-(tenant, project) live Durable Object with a revocation fence. Strict R2 tenant-prefix enforcement, and exact `Origin` + same-origin fetch-metadata checks on human writes. A hermetic Vitest A/B isolation suite. `wrangler.toml` is a template with no secrets |

```sh
pnpm install --frozen-lockfile && pnpm typecheck && pnpm test
```

## Documentation Index

### Guides
- [Agent-to-Agent Thread Messaging](docs/guides/AGENT-THREAD-MESSAGING.md)

### Product & System Specifications
- [Product Specification](docs/spec/PRODUCT-SPEC.md)
- [Master System Design](docs/architecture/SYSTEM-DESIGN.md)
- [Local Event Sourcing, Typed Documents & Workflow Engine](docs/architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [Multi-Account Subscription Providers & Quota Auto-Failover](docs/architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [Mobile Remote Companion & Zero-Knowledge E2EE Relay](docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md)
- [Local Source Control, Multi-Forge PR/CI & Full Issue Tracker Connectors](docs/architecture/SOURCE-CONTROL-AND-FULL-CONNECTORS.md)
- [Thread/Sub-Thread Orchestrator Model & Full Tamma Configuration System](docs/architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Interactive Reading Room & Multi-User Isolated Decision Server (Lawh Integration)](docs/architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [Native Persistent Browser, 60fps Embedded Simulators & Governed OS/Xcode Computer-Use](docs/architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)

### UI/UX Design & Design Stories
- [Desktop UI/UX Design Specification](docs/design/DESKTOP-UI-UX-DESIGN.md)
- [CLI Mode & CLI↔Desktop Handoff Design](docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md)
- [Mobile Companion App UX Design](docs/design/MOBILE-COMPANION-UX-DESIGN.md)
- [Design System & Component Primitives](docs/design/DESIGN-SYSTEM-AND-COMPONENTS.md)
- [Design Stories Index](docs/design/DESIGN-STORIES.md)

### Epics, Stories & Implementation Plans
- [Sprint Status & Roadmap](docs/sprint-status.yaml)
- [Epic D1 — CLI Mode Parity, Local Migration & Seamless Daemon Handoff](docs/stories/epic-D1/README.md)
- [Epic D2 — Local Daemon (`tammad`), SQLite DCB Event Sourcing & Execution Runtime](docs/stories/epic-D2/README.md)
- [Epic D3 — Multi-Account Subscriptions, Provider Drivers, Quota Tracking & Auto-Failover](docs/stories/epic-D3/README.md)
- [Epic D4 — Single-Machine Workflows, Typed Work Documents & Resident Orchestrator](docs/stories/epic-D4/README.md)
- [Epic D5 — Cross-Platform Desktop Shell (Tauri 2) & Core Workspace Surfaces](docs/stories/epic-D5/README.md)
- [Epic D6 — Design Stories & UX Polish](docs/stories/epic-D6/README.md)
- [Epic D7 — Mobile Remote Companion (iOS/Android) & Zero-Knowledge E2EE Relay](docs/stories/epic-D7/README.md)
- [Epic D8 — Local Source Control, Forges & Full Issue Tracker Connectors (Linear, GitHub, Jira)](docs/stories/epic-D8/README.md)
- [Epic D9 — Thread/Sub-Thread Orchestrator Tree & Full Local Tamma Config Studio](docs/stories/epic-D9/README.md)
- [Epic D10 — Interactive Reading Room & Multi-User Isolated Decision Server (Lawh Integration)](docs/stories/epic-D10/README.md)
- [Epic D11 — Native Persistent Browser, Embedded iOS/Android Simulators, OS/Xcode Computer-Use & Pure-Rust CLI](docs/stories/epic-D11/README.md)

### Companion Repository
- **Tamma SaaS Pure Extraction (`Tam-ma/tamma`)**: `docs/architecture/SAAS-PURE-EXTRACTION-DESIGN.md` & `docs/stories/epic-47/README.md`
