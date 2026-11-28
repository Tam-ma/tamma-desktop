# TammaDesktop — Product Specification

**Version:** 1.0.0
**Date:** 2026-11-26
**Status:** Approved for Planning & Linear Sync
**Companion Repo:** `Tam-ma/tamma` (Pure SaaS — see `docs/architecture/SAAS-PURE-EXTRACTION-DESIGN.md` & `Epic 47`)

---

## 1. Executive Summary & Strategic Rationale

Tamma originally supported two operating modes inside one codebase (`TammaMode.SaaS` and `TammaMode.SingleUser`, spanning 503 code references across 151 files in `Tamma.Api`, `Tamma.Data`, `Tamma.Activities`, `Tamma.ElsaServer`, and `packages/cli`). That dual-mode coupling created two structural tensions:

1. **Subscription vs. API Economics:** Multi-tenant cloud SaaS legally and technically cannot execute end-users' personal CLI/IDE AI subscriptions (Claude Max/Pro, ChatGPT Plus/Pro Codex CLI, Antigravity, Kimi Code, GLM Agent, Cursor CLI, OpenCode, Gemini CLI) — SaaS is strictly restricted to API keys (BYOK or platform-fronted billing, enforced by Story 32-4 `SaaSProviderGate`). Single-machine developers, however, rely heavily on personal subscriptions and **multiple accounts per provider** to rotate around session and weekly usage caps.
2. **Infrastructure & Footprint Mismatch:** SaaS requires ASP.NET Core, Elsa Server, PostgreSQL 17 with schema-per-tenant isolation, Stripe billing, RBAC/Teams, and cloud runners. A solo developer on a laptop or Mac Studio needs a **zero-Docker, low-memory, low-latency native workstation** with instant startup, native Git worktrees, embedded terminal/preview panes, and encrypted mobile remote control.

**Resolution — Clean Two-Product Split:**
- **`Tamma` (`Tam-ma/tamma`)** becomes **pure multi-tenant SaaS** (Epic 47 extracts and removes all single-user mode branches, bypasses, personal-tenant bootstraps, and null billing/quota shims).
- **`TammaDesktop`** becomes the dedicated **single-machine product** with **two local modes** (**CLI Mode** and **Desktop Mode**) plus a **Mobile Remote Companion (iOS & Android)**, delivering **every core Tamma capability locally** — DCB event sourcing, multi-provider & multi-account subscription configs, resident orchestrator agent, all Tamma workflows & typed work documents, autonomy dial (`70–100`), Task View decision inbox, and governance — wrapped in a T3 Code/Claude Code/Codex-grade native control-plane UX.

---

## 2. Target Personas & Use Cases

| Persona | Primary Surface | Core Job-to-Be-Done |
|---|---|---|
| **Solo Indie / Staff Engineer** | Desktop Mode + Mobile Companion | Run autonomous issue→PR pipelines across multiple repos using personal Claude/Codex/Antigravity/Kimi/GLM subscriptions with automatic weekly-quota rotation, approving decisions and reviewing diffs from phone while away. |
| **Terminal-First Power User** | CLI Mode (`tamma`) + occasional `/desktop` | Stay in terminal/tmux (`tamma`, `tamma inbox`, `tamma start -i`, headless `tamma start --mode service`), popping open the Desktop diff/DAG/preview pane on demand without losing session state. |
| **Multi-Subscription Optimizer** | Desktop Mode + Quota Dashboard | Configure 2+ accounts per provider (e.g., personal + work Claude, Codex Pro, Kimi K3.1 Pro, GLM 5.3, Antigravity), monitor live session/weekly limit bars, and let TammaDesktop automatically switch accounts/providers with full `ContextHandoff` when any weekly limit exhausts. |
| **On-the-Go Reviewer / Founder** | Mobile Companion (iOS/Android) | Receive push notifications & Live Activities for approvals, blocking review findings, PR merge gates, or quota failovers; approve/request-revision/steer/stop workflows from anywhere over direct LAN/Tailscale or zero-knowledge E2EE relay. |

---

## 3. Core Product Capabilities

### 3.1 Tamma Single-Machine Autonomy Drivetrain (Parity with Tamma SaaS Core)
Every flagship Tamma platform capability runs natively on a single machine with **zero Postgres and zero Docker**:
- **Embedded DCB Event Sourcing:** Append-only SQLite WAL event store preserving Tamma's `AGGREGATE.ACTION.STATUS` event taxonomy, tag indexing (`issueId`, `workflowId`, `repoId`, `providerInstanceId`), incremental CQRS projections, and time-travel replay.
- **Typed Work Documents (17 Types):** Full local registry & deterministic validators for `Findings`, `AmbiguityAssessment`, `Clarification`, `Decomposition`, `Plan`, `Design`, `Review`, `TriageDecision`, `Diagnosis`, `TestSpec`, `AcceptanceCriteria`, `BacklogOrdering`, `SprintPlan`, `TestPlan`, `ThreatModel`, `UxSpec`, and `Prose`.
- **Universal Workflow Lifecycle (`DocumentLifecycle`):** `produce → validate (deterministic + repair ring) → review (single/panel unified Review) → revise (bounded rounds) → accept (orchestrator/human gate)` with resumable bookmarks and crash-safe latest-state re-entry.
- **Full ADL Autonomous Pipelines (100% Local Agent Execution):** Issue selection, triage, context gathering, research, ambiguity scoring, clarification, decomposition, design proposal, plan generation, task/test creation, isolated worktree coding/TDD, local build/test retry + root-cause debugging, diff review, acceptance verification, PR creation, remote CI check watching, merge gating, and scheduled workflows.
- **Direct Local Agent Runtime (No CI-Runner Dispatch):** Unlike Tamma SaaS — where agents execute out-of-process inside ephemeral GitHub Actions / cloud CI runners (`tamma-worker.yml`) — **TammaDesktop executes every agent role (Orchestrator, Researcher, Architect, Planner, Coder, Reviewer, Tester, Debugger, plus parallel fan-out subagents) directly on the user's machine** inside `tammad`-supervised Git worktrees and local PTY/ACP/CLI provider processes. This eliminates CI cold-start latency and CI-minute burn, leverages local personal AI subscriptions and local toolchains/caches/simulators, and enables <50ms live streaming and mid-run interactive steering. Remote CI (GitHub Actions / GitLab CI) is used solely for PR verification checks watched via `tamma-connectors`.
- **Resident Orchestrator Agent (`orc`) with T3 Code Thread/Sub-Thread Tree:** Long-running local coordinator thread with native access to **all configured multi-account providers** (`orchestrator_capabilities`), spawning parallel isolated sub-threads (`delegate_task` / `thread_launch` / `fork` / `merge_back` / `steer` / `queue`) across Git worktrees with reactive wakeups, multi-provider review panels, and automatic quota-limit `ContextHandoff` failover.
- **Complete Local Tamma Config, Agents, Templates & Workflows:** Four-layer config hierarchy (`Built-in → ~/.tamma/ → <repo>/.tamma/ → local/runtime`) bringing over **all** Tamma agent roles (`orchestrator`, `analyst`, `researcher`, `architect`, `planner`, `implementer`, `reviewer`, `tester`, `debugger`, `ux-designer`, custom), prompt & 17-document templates, declarative workflow definitions, repo conventions, progressive skills, MCP mounts, and an integrated **Config Studio** UI + `tamma config/agents/templates/workflows` CLI.
- **Autonomy Dial (`70–100`) & Action Governance:** Continuous admin-editable dial (70 = supervised baseline, 100 = full auto within policy) with per-document-type overrides, always-escalate action classes (e.g., force-push, prod deploy, destructive delete, breaking changes), and the Task View decision inbox.

### 3.2 Multi-Account Subscriptions & Provider Failover (T3 Code Pattern)
- **Driver vs. Instance Separation:** Configure unlimited named accounts (`ProviderInstanceId`) per driver (`ProviderDriverKind`): Claude Code (`claudeAgent`), Codex (`codex`), Antigravity (`antigravity`), Kimi Code (`acpRegistry:kimi-code`), GLM Agent (`acpRegistry:glm-agent`), OpenCode (`opencode`), Cursor CLI (`cursor`), Gemini CLI, Pi, plus direct API / OpenRouter / local Ollama/LM Studio BYOK providers.
- **Hard Account Isolation:** Each instance gets its own isolated profile directory, credential store (OS keychain or per-instance file store when OS keychain collides), accent color, display name, and sanitized launch environment (stripping ambient cloud/API env vars so accounts never bleed).
- **Universal Live Usage & Limits for ALL Providers (Zero Limitation):** Extends `t3code`'s `ServerProviderUsageLimits` UX to **every** configured provider and account without limitation via a 3-tier engine: (1) **Native upstream quota probers** for every provider exposing quota/balance/credit endpoints (Claude, Codex, Antigravity, Kimi Code, GLM Agent, Cursor, Gemini CLI, OpenCode, Pi, OpenRouter, direct Anthropic/OpenAI/DeepSeek/xAI/Together/Fireworks APIs, `cliproxy` hubs), (2) **Passive header & response telemetry extraction** (`x-ratelimit-*`, `retry-after`, token usage, error-inferred window exhaustion) for any provider without a dedicated quota API, and (3) **User-declared rolling plan limits** (`5h`, `daily`, `weekly`, `monthly` token/request/spend caps + reset schedules) for opaque flat-rate subscriptions or local Ollama/LM Studio models. Every account renders unified `usedPercent` bars, `resetsAt` countdowns, burn-rate ETAs, **pooled capacity across multi-account chains**, historical usage graphs, and banked `resetCredits` redemption — across Desktop, CLI (`tamma accounts --usage`), and Mobile widgets.
- **Automatic Quota Failover & Mid-Run Switching (Compatible Model Tiers):** Ordered provider-account chains per role/phase governed by **user-classified Compatible Model Tiers** (e.g., Frontier Architect tier: `claude-opus-5-5`, `gpt-6.2-sol`, `gemini-4-neon`; Coding/Fast tier: `claude-sonnet-5-5`, `kimi-code/k3.1-pro`, `glm-5.3`), available providers/accounts, and per-role settings. When an account hits its session/weekly cap or suffers sustained errors, the daemon automatically transitions across distinct providers within the permitted compatible tier using structured `ContextHandoff` (delta summary + workspace checkpoint) while retaining each provider's native thread continuity for when its quota resets. Same-vendor multi-account setups (Work/Personal) remain first-class via project pinning and explicit manual switching (ToS-safe default).

### 3.3 Two Local Modes Sharing One Native Daemon (`tammad`)
- **CLI Mode (Preserved & Extended):**
  - Preserves 100% of existing `@tamma/cli` workflows (`tamma init`, `tamma start`, `tamma start -i`, `tamma start --mode service`, `tamma status`, `tamma process-issue`, `tamma upgrade`, config precedence, dry-run, Ink TUI approvals & slash commands `/status /approve /reject /skip /pause /resume`).
  - Adds daemon-backed commands: `tamma desktop [--workflow <id>]`, `tamma inbox`, `tamma dial <70-100>`, `tamma accounts`, `tamma cost`, `tamma pair`, `tamma replay <workflow-id>`.
  - Bidirectional live handoff: `/desktop` in TUI hands the active session to the Desktop window; "Open in terminal" in Desktop attaches the TUI to the exact same daemon session.
- **Desktop Mode (Tauri 2 Native Cross-Platform App):**
  - Native macOS, Windows, and Linux installers with signed auto-updates, system tray, native notifications, and OS keychain integration.
  - **Control-Plane UX (T3 Code + Claude Code + Codex parity):** Multi-project sidebar (with scratch-to-project promotion), Workflow Inbox (pin/snooze/settle/archive + unread watermarks + decision badges), 4-mode Central Canvas (**Chat**, **Timeline + DCB Time-Travel Scrubber**, **Decomposition DAG Board**, **Documents Lineage**), Tabbed Right Inspector (**Turn-Scoped Diff + Inline Comments**, **Worktree PTY Terminal**, **App Preview with Port Discovery**, **Device Simulator**, **PR/CI & Review Guides**, **Cost & Quota**, **DCB Events**), Rich Composer (attachments, paste-to-file, queue-vs-steer, draft stash, slash commands, skills, MCP manager), Persistent Status Bar with Autonomy Dial, Rebindable Command Palette (`⌘K`), Dual Light/Dark Themes + VS Code Theme Import.

### 3.4 Mobile Remote Companion (iOS & Android — Saqr + T3 Code Pattern)
- **Zero-Knowledge Encrypted Remote Control:** Direct LAN/mDNS and Tailscale connectivity for sub-10ms local control, with seamless automatic failover to a zero-knowledge **E2EE Cloudflare Workers + Durable Objects relay** (inspired by `Hamza-Labs-Core/saqr`'s XChaCha20-Poly1305/Argon2id/DO SQLite architecture and `t3code`'s DPoP device-key pinning & host-approval security).
- **Mobile-First Orchestrator Control (No Raw Mobile Terminal):** QR + 4-char confirmation code pairing, 5-tab companion app centered on talking directly with the **Resident Orchestrator (`orc`) on main threads** that launch, steer, and supervise autonomous workflows & multi-provider sub-threads (**Orchestrator Chat**, **Inbox Decision Cards**, **Workflows & Diff Review**, **Universal Usage & Quota Widgets**, **Settings & Paired Devices**), plus iOS Live Activities & Lock-Screen Widgets, Android Live Updates, APNs/FCM generic push notifications, Voice Quick-Prompt (on-device transcription default), and Offline Prompt Queue with honest delivery badges. *(No raw shell/PTY terminal on mobile — shell terminals stay strictly on Desktop & CLI.)*

### 3.5 Local Source Control, Multi-Forge PR/CI & Full-Fidelity Issue Tracker Connectors
Reimagines Tamma's existing source-control & tracker foundation specifically for single-machine `tammad` (combining T3 Code's ergonomic source-control plane with **full-connector depth** — NOT a thin flat issue bridge):
- **T3 Code-Grade Local Source Control & Multi-Forge Engine:** Multi-host Git & Forge support (**GitHub**, **GitLab**, **Gitea/Forgejo**, **Bitbucket**) with per-project/multi-account credential isolation in OS Keychain; stacked PR creation & stack-order merging, PR linking & live check/review watching, CI log tailing & single-check reruns, inline review thread replies & resolution, AI review guides, merge-readiness checks (`expectedHeadSha`, required checks, conflicts), branch/worktree lifecycle (`worktree_handoff`, `startFromOrigin`, dirty-tree safety), and governance-gated pushes/merges.
- **Full Linear Connector (First-Class GraphQL + OAuth + Local Cache):** Exposes Linear's complete domain graph rather than flat team issues: **Workspaces, Teams, Initiatives, Projects, Project Milestones, Cycles, Parent Epic → Child Story hierarchies, Native Priorities (0–4), Team-Scoped & Group Labels, Workflow States, Issue Relations (`blocks`/`blockedBy`/`relatesTo`/`duplicate`), Comments, Attachments, Project Documents** (bidirectional publishing of Tamma's 17 typed work documents, specs, designs, and story plans), and live webhook/delta sync.
- **Full GitHub Issues / Projects v2 & Jira Connectors:** Capability-negotiated `TrackerConnector` interface supporting GitHub Issues + Sub-issues + Milestones + Projects v2 custom fields, and Jira Epics + Sprints + Transitions + Story Points, all backed by a local SQLite sync cache for instant offline search, filtering, and workflow dispatch.

---

## 4. Competitive Feature Matrix

| Capability | T3 Code | Claude Code Desktop | Codex Desktop | Saqr | TammaDesktop |
|---|---|---|---|---|---|
| Multi-account subscriptions + universal usage/limits + auto-failover | Multi-account + partial-provider usage bars | Single vendor | Single vendor | Hook observer | **Multi-account + universal ALL-provider usage/limits (3-tier) + pooled bars + auto-failover w/ ContextHandoff** |
| Autonomous issue→PR workflows & typed documents | Threads only | Single sessions | Automations | Observer/hooks | **Full 17 typed docs + universal DocumentLifecycle + ADL** |
| Autonomy Dial (70–100) + Task View Decision Inbox | 4 permission modes | 5 modes | Sandbox rules | Permission queue | **Continuous 70–100 dial + Task View + Action Governance** |
| Local DCB Event Sourcing & Time-Travel Replay | V2 event log | None | None | CQRS file store | **SQLite WAL DCB store + visual timeline scrubber** |
| Native low-memory desktop shell | Electron (~400MB+) | Electron | Electron/Native | Tauri 2 (bridge) | **Tauri 2 + Rust `tammad` (≤40MB daemon / ≤180MB full tree idle)** |
| Git worktrees, turn diffs, PTY terminal, live preview | Full | Full | Diff + worktree | Worktree + PTY | **Full (worktree, turn+doc diffs, PTY/ConPTY, preview, PR/CI)** |
| Zero-knowledge E2EE mobile remote + offline queue | Trusted-broker relay | Cloud remote | Codex Cloud | E2EE CF DO + RN | **LAN/Tailscale + E2EE Noise/XChaCha20 CF DO relay + Expo mobile** |
| Seamless CLI ↔ Desktop handoff | CLI=server | `/desktop` | Shared history | CLI + dashboard | **Shared `tammad` daemon + bidirectional `/desktop` & terminal attach** |
| Source control & full issue tracker connectors | Full PR/CI; flat Linear/GH bridge | Basic git/PR | Basic git/PR | Git/worktree only | **T3-grade PR/CI/stacks + full Linear (Projects/Milestones/Epics/Docs/Cycles) + GH Projects v2 + Jira** |

---

## 5. Non-Functional Requirements & Performance Budgets

| Metric | Provisional Release Gate Target | Measurement Surface |
|---|---|---|
| Headless `tammad` idle RSS | **≤ 40 MiB** (excluding spawned provider CLIs) | macOS, Windows, Linux CI harness |
| Full Desktop process tree idle RSS | **≤ 180 MiB** (Tauri webview + `tammad`) | macOS, Windows, Linux |
| Cold open to interactive project list | **≤ 1.0 s** (p95) | All 3 desktop OSes |
| Local daemon-event-to-render latency | **≤ 50 ms** (p95) | Local IPC benchmark |
| Command Palette open / Workflow switch | **< 50 ms** / **< 100 ms** | Automated frame-budget audit |
| UI frame rate during streaming & diff scroll | **60 fps floor / 120 Hz capable** (0 dropped frames on 5k-line diff) | Web worker diff highlighting + virtualization |
| Local IPC wire / replay bounds | **≤ 1 MiB** frame cap; **≤ 128** replay events per initial page | Contract schema + replay benchmark |
| Mobile reconnect after sleep / network switch | **< 2 s** (LAN) / **< 4 s** (E2EE relay) | Mobile E2E soak suite |
| Zero-knowledge relay guarantee | Relay **never** decrypts prompts, diffs, code, or credentials | Cryptographic audit + E2E packet inspection |

---

## 6. Release Roadmap & Epic Structure

### Phase 1 — Foundation & CLI Parity (v0.1)
- **Tamma SaaS Epic 47 (S1–S2):** Decouple SaaS CI runners from public CLI, ship local single-user state export, begin SaaS identity/mode removal.
- **TammaDesktop Epic D1:** CLI Mode parity, local state import/migration from legacy Tamma single-user, repeatable upgrades.
- **TammaDesktop Epic D2:** Rust/Tokio `tammad` daemon, Unix socket/Named Pipe IPC, SQLite WAL DCB event store + projections, Git worktrees, PTY/ConPTY, TS engine bridge.

### Phase 2 — Subscriptions, Workflows & Desktop Alpha (v0.5)
- **TammaDesktop Epic D3:** Multi-account `ProviderInstanceId` config, subscription CLI & ACP drivers, live quota window polling, automatic quota failover, `ContextHandoff`, local cost/budget monitor.
- **TammaDesktop Epic D4:** 17 typed work documents, local `DocumentLifecycle`, ADL workflows, resident Orchestrator agent, Autonomy Dial (`70–100`), Task View, scheduled workflows.
- **TammaDesktop Epic D5:** Tauri 2 cross-platform desktop app, multi-project sidebar, Workflow Inbox, 4-mode Canvas, Diff/PR/CI/Terminal/Preview/Cost/Events inspector, Command Palette & themes.
- **TammaDesktop Epic D6:** Design stories & UX polish (Welcome, Dial UX, Decision Cards, Quota Switcher, CLI↔Desktop handoff, Accessibility & 120Hz perf).
- **TammaDesktop Epic D8:** Local source control, multi-forge PR/CI stacks (GitHub/GitLab/Gitea), and full-fidelity issue tracker connectors (Full Linear with Projects/Milestones/Parent-Child/Docs, GitHub Projects v2, Jira) with local SQLite cache & bidirectional document publishing.
- **TammaDesktop Epic D9:** T3 Code-style Thread & Sub-Thread tree engine for `orc` (with multi-provider capability discovery, parallel worktree delegation, reactive wakeups, `fork`/`merge_back`, quota failover) + four-layer local Tamma configuration system bringing over all agents, prompt/document templates, workflows, conventions, skills, and Desktop Config Studio.
- **TammaDesktop Epic D10:** Interactive Reading Room & Multi-User Isolated Decision Server (inspired by `Hamza-Labs-Core/lawh` — opaque-origin sandboxed self-contained HTML artifact pages, structured multi-decider decisions, section-anchored comments, full-size media viewer, en/ar RTL + dark/light bridge, live event pings) engineered with **strict multi-user tenant isolation** (per-user/org storage, R2 prefix + envelope/E2EE isolation, HKDF tenant-scoped tokens & agent keys) across local `tammad`, Desktop, Mobile, and hosted/shared Tamma Code servers.
- **TammaDesktop Epic D11:** Native Persistent-Login Child Browser (`wry` named profiles + External Browser CDP), 60 fps Embedded iOS (`ScreenCaptureKit` + `CoreSimulator`) & Android (`scrcpy`) Simulators, Governed Native OS & Xcode Computer-Use (`AXUIElement` / UIA / AT-SPI2 + `CGEvent`/`SendInput` with app-scoped leases, human-mouse auto-pause & `⌘⇧Esc` kill switch across all providers), and Pure-Rust CLI (`clap` + `ratatui`, `<15 ms` startup, `~10 MiB` RAM).

### Phase 3 — Mobile Remote & SaaS Final Cutover (v1.0)
- **TammaDesktop Epic D7:** QR+DPoP pairing, LAN/Tailscale + zero-knowledge E2EE Cloudflare Workers/DO relay, Expo iOS/Android companion, Live Activities/Live Updates, push, voice, offline queue, remote PTY writer lease.
- **Tamma SaaS Epic 47 (S3–S4):** Final removal of `TammaMode`, `NullBillingProvider`, single-user bypasses, and legacy deployment shims once migration window closes.

---

## 7. Out of Scope for TammaDesktop

- Multi-tenant organization management, SSO/SAML, tenant RBAC teams, or Stripe billing/invoicing (exclusively **Tamma SaaS**).
- Multi-user shared cloud workspaces or platform-fronted token resale (TammaDesktop is strictly personal single-machine using user's own subscriptions & BYOK keys).
- Requiring Docker, Kubernetes, or PostgreSQL to run locally (optional external integrations only).

---

## 8. Recorded Owner Decisions (Lawh — `--project tamma`)

| Decision Key | Recorded Choice | Owner Notes / Implication |
|---|---|---|
| `saas-export-window` | **Immediate cutover** (`immediate-cutover`) | Remove single-user mode in `Tam-ma/tamma` immediately after `47-1` & `47-2` merge (no multi-release overlap). |
| `tamma-desktop-repo` | **`Tam-ma/tamma-desktop` (Public from day 1)** (`tam-ma-public`) | Enforce strict no-secret / no-instance CI checks from commit 1. |
| `contract-sharing-strategy` | **Versioned `@tamma/document-contracts`** (`versioned-schema-package`) | JSON Schema + TS/Rust codegen for 17 Typed Work Documents, DCB envelopes & Action Catalog keys. |
| `kickoff-order` | **Dual-track parallel kickoff** (`dual-track-parallel`) | Start Desktop Core (`D2-1` + `D2-2` + `D1-1`/`D11-5`) in parallel with SaaS Extraction (`47-1` + `47-2`). |
| `quota-failover-behavior` | **Auto-failover with `ContextHandoff`** (`auto-failover-handoff`) | Must depend on available models, providers, settings, and **user-classified compatible model tiers**. |
| `connector-doc-sync-policy` | **Repo canonical with review on drift** (`repo-canonical-review-on-drift`) | Keep Linear synced and up-to-date continuously. |
| `lawh-relationship` | **Native Reading Room + first-class external Lawh connector** (`native-plus-lawh-connector`) | Ship embedded local + multi-user Reading Room plus external Lawh connector (`Epic D10`). |
