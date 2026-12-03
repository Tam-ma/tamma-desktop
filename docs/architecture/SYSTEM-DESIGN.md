# TammaDesktop — Master System Design

**Version:** 1.0.0
**Date:** 2026-11-26
**Status:** Architecture Baseline
**Companion Deep-Dives:**
- [Local Event Sourcing, Typed Documents & Workflow Engine](./EVENT-SOURCING-AND-WORKFLOWS.md)
- [Multi-Account Subscription Providers & Quota Auto-Failover](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [Mobile Remote Companion & Zero-Knowledge E2EE Relay](./MOBILE-REMOTE-AND-E2EE-RELAY.md)
- [Local Source Control, Multi-Forge PR/CI & Full Issue Tracker Connectors](./SOURCE-CONTROL-AND-FULL-CONNECTORS.md)
- [Thread/Sub-Thread Orchestrator Model & Full Tamma Configuration System](./ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Interactive Reading Room & Multi-User Isolated Decision Server (Lawh Integration)](./READING-ROOM-AND-DECISION-SERVER.md)
- [Native Persistent Browser, 60fps Embedded Simulators & Governed OS/Xcode Computer-Use](./NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [Multi-Device Sync (proposed)](./MULTI-DEVICE-SYNC.md)

---

## 1. High-Level System Architecture

TammaDesktop decouples **execution & state** from **presentation**. A single lightweight, native **Rust/Tokio daemon (`tammad`)** runs headless under the user's OS account, owns all durable state (SQLite WAL), manages Git worktrees, PTYs, provider subprocesses, the DCB event store, typed work documents, and autonomous workflow execution, and exposes an authenticated local IPC surface + E2EE remote endpoint.

Every interface — **CLI Mode**, **Desktop Mode (Tauri 2)**, and **Mobile Companion (Expo iOS/Android)** — is a thin, synchronized client of the same `tammad` daemon.

```text
┌───────────────────────────┐   ┌───────────────────────────────┐   ┌─────────────────────────────┐
│        CLI Mode           │   │     Desktop Mode (Tauri 2)    │   │  Mobile Companion (Expo)    │
│  tamma (Pure Rust clap +  │   │  Native WebView + Svelte 5    │   │  iOS & Android + Widgets    │
│  ratatui TUI, <15ms boot) │   │  (Runes) + paneforge/virtual  │   │  orc Chat / Live Activities │
└─────────────┬─────────────┘   └───────────────┬───────────────┘   └──────────────┬──────────────┘
              │ Unix Domain Socket /            │ Tauri IPC → Local Socket         │
              │ Windows Named Pipe (User ACL)   │ (Zero HTTP exposure by default)  │ Direct LAN/mDNS,
              └────────────────┬────────────────┘                                  │ Tailscale, free
                               │                                                   │ cloudflared / E2EE
                               ▼                                                   ▼
┌─────────────────────────────────────────────────────────────────────────────────────────────────┐
│                             tammad (Rust / Tokio Headless Daemon)                               │
│  ┌─────────────────────┐  ┌──────────────────────────┐  ┌─────────────────────────────────────┐ │
│  │  IPC & RPC Router   │  │   E2EE Remote Gateway    │  │   OS Services & Security Plane      │ │
│  │  - JSON-RPC / CBOR  │  │   - Noise IK / XChaCha20 │  │   - OS Keychain (Keyring)           │ │
│  │  - Seq-cursor sync  │  │   - DPoP device pinning  │  │   - Device Approval Registry        │ │
│  │  - 1MiB frame cap   │  │   - LAN/Tailscale/Tunnel │  │   - Action Governance & Dial 70-100 │ │
│  └──────────┬──────────┘  └─────────────┬────────────┘  └──────────────────┬──────────────────┘ │
│             └───────────────────────────┼──────────────────────────────────┘                    │
│                                         ▼                                                       │
│  ┌───────────────────────────────────────────────────────────────────────────────────────────┐  │
│  │                        Tamma Local Autonomy & Workflow Runtime (Pure Rust)                │  │
│  │  - DCB Event Store (SQLite WAL) + Incremental CQRS Projections + Time-Travel Replay       │  │
│  │  - Typed Document Store & 17 Deterministic Validators (Produce→Validate→Review→Revise→    │  │
│  │    Accept with Resumable Bookmarks & Crash Latest-State Re-Entry)                         │  │
│  │  - ADL Autonomous Workflow Engine + Scheduled Cron / Local Webhook Triggers               │  │
│  │  - Resident Orchestrator (`orc`) Thread/Sub-Thread Engine + Silent Direct-Steer Mirroring │  │
│  └──────────────────────────────────────┬────────────────────────────────────────────────────┘  │
│                                         ▼                                                       │
│  ┌───────────────────────────┐  ┌─────────────────────────────┐  ┌───────────────────────────┐  │
│  │ Multi-Account Provider    │  │ Workspace & Execution Plane │  │ Shared Wire Contracts     │  │
│  │ Supervisor                │  │ - System Git + Worktree Reg │  │ (@tamma/document-contracts│  │
│  │ - ProviderInstanceId map  │  │ - Turn Checkpoints & Diffs  │  │  JSON Schema → Rust & TS  │  │
│  │ - Isolated profiles/envs  │  │ - Unix PTY / Windows ConPTY │  │  codegen, zero Node       │  │
│  │ - 3-Tier Usage Probers    │  │ - Dev-Server Port Discovery │  │  runtime sidecar!)        │  │
│  │ - Tier Failover + Return  │  │ - Cap-bounded Artifact Blobs│  │                           │  │
│  └─────────────┬─────────────┘  └──────────────┬──────────────┘  └─────────────┬─────────────┘  │
└────────────────┼───────────────────────────────┼───────────────────────────────┼────────────────┘
                 ▼                               ▼                               ▼
   Local Subscription CLIs / ACP       Local Git Repositories          ~/.tamma/ (Single State Root)
   (Claude, Codex, Antigravity,        & Daemon-Owned Worktrees        - tamma.db (SQLite WAL)
    Kimi, GLM, OpenCode, Cursor,       (~/.tamma/worktrees/...)        - blobs/ (capped logs/diffs)
    Pi, API/BYOK, Ollama)                                              - profiles/<instanceId>/
```

---

## 2. Architectural Decisions & Trade-Offs

### ADR-D1: Rust/Tokio `tammad` + Tauri 2 + Svelte 5 Shell (Rejecting Electron)
- **Decision:** Build the persistent headless daemon in **Rust (Tokio)** and the cross-platform desktop UI in **Tauri 2 + Svelte 5 (Runes)** (`bits-ui` v1+, `shadcn-svelte` v1+, `paneforge` v1+, `@tanstack/svelte-virtual`, Tailwind v4, `tauri-specta`), avoiding Electron's bundled Chromium + always-on Node runtime.
- **Why:** Directly satisfies the low-latency, low-memory, cross-platform brief (proven at scale in Tauri + Rust + Svelte 5 developer tools like GitButler):
  - `tammad` runs headless at **≤40 MiB RSS**, survives desktop window close, and boots in **<50 ms**.
  - Tauri 2 + Svelte 5 avoids duplicating a 250+ MiB Chromium engine per app and eliminates VDOM overhead, targeting **≤180 MiB total desktop tree idle** and **≤1 s cold open**.
  - Rust owns the latency- and memory-critical paths: SQLite WAL event store, PTY/ConPTY streaming, Git worktree/diff computation, Noise/XChaCha20 E2EE crypto, and OS keychain/tray/notification bindings.
- **Anti-Leak & WebView Reliability Contract:**
  - Single app-level multiplexed Rust→Svelte 5 IPC store with **16 ms/30fps event batching** (never 1 Tauri event per token, never component-level orphan `listen()` calls).
  - Mandatory `@tanstack/svelte-virtual` virtualization + keyed `{#each items as item (item.id)}` for main `orc` threads, sub-thread docks, and diffs so `WKWebView` / `WebView2` / `WebKitGTK` DOM node count stays bounded (~40–60 mounted rows) with zero idle RAM creep.
  - Pin xterm.js canvas/WebGL fallback, Web Worker diff highlighting, and run CI visual + performance smoke suites across macOS (WKWebView), Windows (WebView2), and Linux (WebKitGTK).

### ADR-D2: Single SQLite WAL Writer as Local DCB Event Store + Projections
- **Decision:** Replace PostgreSQL 17 + Elsa Server with an embedded **SQLite WAL** database (`~/.tamma/tamma.db`) owned exclusively by `tammad` (single-writer serialized commit queue + concurrent lock-free readers).
- **Why:** Zero Docker, zero DB admin, instant local backup/export, sub-millisecond reads. Every state transition appends an immutable DCB event (`AGGREGATE.ACTION.STATUS` + monotonic `sequence_number` + indexed JSON tags) and atomically updates materialized projection tables (`projects`, `workflows`, `documents`, `tasks_inbox`, `provider_instances`, `usage_windows`, `approvals`, `paired_devices`, `command_receipts`) inside the same SQLite transaction.
- **Large payload hygiene (from `t3code` & `Saqr`):** Terminal scrollback (capped at 5k lines / 8 MiB per session), raw tool stdout, and large diffs are stored as capped content-addressed files under `~/.tamma/blobs/` with SHA-256 pointers in SQLite — keeping `tamma.db` compact and fast to replay.

### ADR-D3: Pure-Rust Engine & CLI from Day 1 (No Node.js Runtime Bridge)
- **Decision (Owner Locked — Lawh `pure-rust-day-1` & `pure-rust-cli`):** Implement `tammad`, the workflow/document engine, provider supervisors, connectors, and `tamma-cli` (`clap` + `ratatui`) in **100% Pure Rust from Day 1** — **retiring any transitional Node.js runtime sidecar/bridge**.
- **Why:** Eliminates Node.js cold-start latency, memory overhead, packaging complexity, and dual-runtime drift. Wire parity with `Tam-ma/tamma` (Pure SaaS) is maintained strictly via the versioned `@tamma/document-contracts` JSON Schema package (generating both Rust `serde` structs and TypeScript/Zod validators for all 17 Typed Work Documents, DCB envelopes, and Action Catalog keys).

### ADR-D4: Multi-Account `ProviderInstanceId` Isolation & Quota-Driven Auto-Failover
- **Decision:** Adopt `t3code`'s `ProviderDriverKind` vs `ProviderInstanceId` separation and `ServerProviderUsageLimits` model natively inside `tammad`, combined with Tamma's ordered **Provider Chains** and `ContextHandoff` artifacts.
- **Why:** Allows running multiple subscriptions of the same provider (e.g., 2 Claude accounts + Codex Pro + Antigravity + Kimi K3.1 Pro + GLM 5.3) on one machine without credential collisions, probing session/weekly/monthly usage windows, and automatically switching to the next eligible account/provider when a weekly cap is hit while preserving native provider thread handles for when the window resets.

### ADR-D5: Dual-Path Zero-Knowledge Remote Access (Saqr + T3 Connect Synthesis)
- **Decision:** Combine **direct LAN/mDNS + Tailscale** with a **zero-knowledge E2EE Cloudflare Workers + Durable Objects relay** (inspired by `Saqr`'s DO SQLite + WebSocket Hibernation + XChaCha20-Poly1305/Argon2id design and `T3 Connect`'s DPoP device-key pinning + host device approval + offline webhook/prompt holding).
- **Why:** Local Wi-Fi / Tailscale yields <10 ms latency with zero cloud hops; away-from-desk mobile access seamlessly traverses NAT through an untrusted Cloudflare DO relay that can **never** decrypt code, diffs, prompts, or credentials (Noise IK + XChaCha20-Poly1305 E2EE with host-approved device public keys).

### ADR-D6: Separate Repository & Independent Release Train
- **Decision:** `TammaDesktop` lives in its own repository (`/Users/mahmouddarwish/Code/TammaDesktop`, future `Tam-ma/tamma-desktop`) with its own Rust/Cargo + pnpm workspace, macOS/Windows/Linux code signing, auto-updater, Cloudflare relay worker, and Expo mobile builds.
- **Contract Sharing:** Versioned JSON Schema / OpenAPI / Document-Type fixture contracts (the 17 typed work document schemas + DCB event envelopes) are exported as a versioned package (`@tamma/document-contracts`) so Tamma SaaS and TammaDesktop stay wire-compatible without coupling release trains.

### ADR-D7: Local Direct-Execution Agent Runtime (Replacing SaaS CI-Runner Dispatch)
- **Decision:** In **Tamma SaaS**, agents are dispatched to remote ephemeral CI runners (`tamma-worker.yml` / containerized workers using `@tamma/worker-runner`) for multi-tenant isolation. In **TammaDesktop**, `tammad` **replaces CI-runner dispatch completely with direct local execution**: every agent turn (Orchestrator, Specialist roles, and parallel fan-out subagents) spawns directly inside a daemon-managed Git worktree on the local machine via the configured local subscription CLI / ACP / BYOK provider adapter (`tamma-providers`) and local PTY/tool runtime (`tamma-pty`).
- **Why:**
  - **Subscription Compatibility:** Personal subscriptions (Claude Max, Codex Pro, Antigravity, Kimi Code, GLM Agent, OpenCode, Cursor) authenticate to the local workstation and cannot be shipped into remote GitHub Actions runners.
  - **Latency, Cost & Fidelity:** Local execution gives instant sub-second agent start, zero CI-minute burn, access to warm local build/test caches, local dev servers, and iOS/Android simulators, plus <50ms streaming and mid-run interactive steering/interruption.
  - **Bounded Concurrency & Safety:** `tammad` enforces per-machine concurrency caps (CPU/RAM/provider-account slot limits), isolated per-task Git worktrees, process-group cleanup, and Action Catalog governance gates before mutating local or remote state.
  - **Role of Remote CI:** Remote CI (GitHub Actions / GitLab CI) remains strictly for PR validation checks after push, observed asynchronously via `tamma-connectors` (logs, reruns, merge gates) rather than hosting Tamma agents.

---

## 3. Repository & Workspace Layout (`TammaDesktop`)

```text
TammaDesktop/
├── crates/
│   ├── tamma-core/              # Domain types, 17 Typed Work Documents, validators, Autonomy Dial, Action Catalog
│   ├── tamma-store/             # SQLite WAL DCB event store, migrations, CQRS projections, replay engine, blob store
│   ├── tamma-crypto/            # Noise IK handshake, XChaCha20-Poly1305, Argon2id recovery, DPoP device keys, OS keyring
│   ├── tamma-git/               # System Git wrapper, worktree registry, turn checkpoints, unified/split diff engine
│   ├── tamma-pty/               # Unix PTY & Windows ConPTY supervisor, 8 MiB ring buffer, single-writer lease
│   ├── tamma-providers/         # Multi-account ProviderInstanceId supervisor, CLI/ACP drivers, quota probers, failover
│   ├── tamma-workflows/         # Universal DocumentLifecycle engine, bookmarks/re-entry, ADL orchestrator, scheduler
│   ├── tamma-remote/            # mDNS/LAN listener, Tailscale discovery, E2EE Cloudflare relay client, pairing manager
│   ├── tamma-connectors/        # Local source-control/forge connectors (GH/GL/Gitea) + full Linear/GH Projects v2/Jira connectors & SQLite cache
│   ├── tamma-computer-use/      # Native OS Accessibility (AXUIElement/UIA/AT-SPI2), window capture, CGEvent/SendInput, Xcode/IDE hooks, lease & kill switch
│   ├── tamma-cli/               # Pure-Rust CLI & ratatui TUI (<15 ms startup, ~10 MiB RAM, thin IPC client to tammad)
│   └── tammad/                  # Headless daemon binary (IPC socket/pipe server, lifecycle supervisor, telemetry)
├── apps/
│   ├── desktop/                 # Tauri 2 Rust host + Svelte 5 (Runes)/Vite/Tailwind v4 UI (bits-ui, paneforge, virtualized)
│   ├── mobile/                  # Expo React Native iOS & Android companion (orc chat, Live Activities, push, voice, offline queue)
│   └── relay/                   # Cloudflare Workers + Durable Objects SQLite zero-knowledge E2EE WebSocket relay
├── packages/
│   ├── document-contracts/      # Shared versioned JSON Schema + Rust/TS codegen (@tamma/document-contracts)
│   ├── client-runtime/          # Shared connection manager, E2EE transport, seq-cursor sync, offline command queue
│   └── design-tokens/           # Dual-mode CSS variables + RN theme tokens + VS Code theme importer
└── docs/
    ├── spec/                    # Product specification
    ├── architecture/            # Master & deep-dive system design docs
    ├── design/                  # Desktop, CLI, Mobile UX designs & Design System
    └── stories/                 # Epics D1–D7, stories, implementation plans & sprint-status.yaml
```

---

## 4. Local State Root (`~/.tamma/`)

All local modes share ONE canonical state root (overridable via `TAMMA_HOME`):

```text
~/.tamma/
├── tamma.db                     # Single-writer SQLite WAL (DCB events + projections + workflows + docs)
├── tamma.db-wal / tamma.db-shm
├── daemon.sock                  # Unix socket (0600) or \\.\pipe\tamma-<user-sid> on Windows
├── daemon.pid / daemon.lock     # Single-instance advisory lock + metadata (version, protocol)
├── config.toml                  # Layered user defaults (autonomy dial, provider chains, themes, shortcuts)
├── profiles/
│   └── <providerInstanceId>/    # Isolated per-account HOME/config/cache dirs (zero cross-account bleed)
├── worktrees/
│   └── <project-hash>/<wf-id>/  # Daemon-owned isolated Git worktrees (auto-pruned on settle/archive)
├── blobs/
│   └── <sha256-prefix>/         # Capped PTY scrollback, large diffs, attachments (LRU eviction)
├── scratch/
│   └── <workflow-id>/           # Project-less scratch workspaces (promotable to full Git projects)
└── logs/
    └── tammad.jsonl             # Rotating structured JSON logs (64 KiB payload cap, secret-redacted)
```

---

## 5. IPC & Streaming Protocol

- **Local Transport:** Unix domain socket (`0600` permissions) on macOS/Linux; user-SID ACL Named Pipe on Windows. Zero localhost TCP port required unless explicitly opted in.
- **Framing & Bounds:** Length-prefixed JSON-RPC 2.0 (or CBOR for binary PTY/diff frames) with a hard **1 MiB frame ceiling**.
- **Resumable Sequence Cursors:** Every event carries a monotonic `seq: u64`. Clients subscribe from `after_seq`; if the gap exceeds the **128-event** live replay window, `tammad` delivers a compact projected snapshot + current cursor (preventing UI OOM on wake-from-sleep).
- **Idempotent Commands:** Every mutating command (e.g., `decision.respond`, `workflow.steer`, `workflow.stop`) carries a client-generated `command_id` (UUIDv7) persisted in `command_receipts`. Replayed offline mobile commands execute at-most-once and return the original receipt or honest `409 Conflict` if another device already resolved the decision.
- **Subscription Partitioning (from `t3code` perf doctrine):**
  - Sidebar/Inbox clients subscribe ONLY to lightweight `workflow.summary` deltas.
  - Transcript, Diff, and PTY streams are opened lazily for the active viewport and unsubscribed immediately on view switch.

---

## 6. Security & Trust Boundaries

1. **Secrets Never in SQLite or Logs:** API keys, OAuth refresh tokens, Git tokens, and relay pairing keys live exclusively in the OS Keychain (macOS Keychain / Windows Credential Manager / Linux Secret Service) or per-instance encrypted keyfiles unlocked by OS keychain master key. Diagnostic logs apply a 64 KiB budget + secret-pattern scrubber before serialization.
2. **Action Catalog Governance Locally:** Every mutating tool/effect (Git push, PR merge, file delete, shell exec, runner install, secret read) passes through the local Autonomy Dial (`70–100`) and Always-Escalate floor (Epic 43 governance model). Mobile or CLI clients cannot bypass the daemon's action policy.
3. **E2EE Remote Security:** Pairing uses a short-lived (5 min), single-use QR token embedding the daemon's static Ed25519/X25519 fingerprint. Mobile generates a per-device hardware-backed keypair, confirms a 4-character SAS verification code on desktop, and requires explicit host approval. Revoking a device immediately closes active relay/LAN sockets and rejects reconnects.
4. **Provider Process Containment:** Each provider instance launches with a curated environment allowlist (stripping ambient `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GOOGLE_APPLICATION_CREDENTIALS`, etc. unless explicitly bound to that instance), isolated `HOME`/config paths, and immutable version leases so auto-updates never overwrite running binaries.

---

## 7. Performance, Reliability & Observability

- **Built-in Telemetry (`tammad` Resource Monitor):** Native OS process-tree sampling (inspired by `t3code`'s Rust resource telemetry) reports RSS and CPU separately for `tammad`, Tauri webview, TS bridge, and each spawned provider child — surfaced live in the Desktop status bar/diagnostics drawer and `tamma status`.
- **Crash Recovery:** On unexpected `tammad` restart, SQLite WAL recovers atomically, orphaned PTY/agent PIDs are detected via process-group tracking, workflows re-enter from their latest persisted DCB checkpoint (`ComputeReEntryPosition`), and suspended approvals remain intact in the Task View inbox.
- **CI Performance Regression Gate:** Automated benchmarks enforce idle RSS ceilings, cold-open latency, 100k-event SQLite projection replay speed, and 5k-line diff render frame budgets on macOS, Windows, and Linux before every release.
