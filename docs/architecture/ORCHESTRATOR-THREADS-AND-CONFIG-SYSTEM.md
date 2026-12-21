# TammaDesktop — Thread/Sub-Thread Orchestrator Model & Full Tamma Configuration System

**Version:** 1.0.0  
**Date:** 2026-11-26  
**Status:** Architecture Specification  
**Related Docs:**
- [Master System Design](./SYSTEM-DESIGN.md)
- [Local Event Sourcing, Typed Documents & Workflow Engine](./EVENT-SOURCING-AND-WORKFLOWS.md)
- [Multi-Account Subscription Providers & Quota Auto-Failover](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)
- [Local Source Control, Multi-Forge PR/CI & Full Issue Tracker Connectors](./SOURCE-CONTROL-AND-FULL-CONNECTORS.md)

---

## 1. Architectural Vision: T3 Code's Thread Tree + Tamma's Full Autonomy Engine

TammaDesktop fuses two proven models into one coherent local runtime owned by `tammad`:

1. **T3 Code's Thread & Sub-Thread Control Plane:** Every task, conversation, or autonomous pipeline executes as a durable **Thread** backed by DCB events, capable of spawning isolated **Sub-Threads** (`delegate_task` / `thread_launch` / `swarm`) with independent providers, models, roles, and Git worktrees — coordinated via reactive wakeups (`waiting_for_children`), `steer`/`queue`/`restart`, `fork`/`merge_back` context transfers, and live tree visibility.
2. **Tamma's Complete Local Configuration, Agents, Templates & Workflows:** Every asset that powers Tamma SaaS — its **agent role catalog**, **layered prompt & document templates**, **17 typed work document schemas**, **workflow definitions**, **repo conventions**, **skills**, **Action Catalog policies**, and **Autonomy Dial (`70–100`)** — runs locally out of `~/.tamma/` + per-repo `.tamma/`, giving the **Resident Orchestrator (`orc`)** direct, unified access to **every configured multi-account provider** on the machine.

```text
┌──────────────────────────────────────────────────────────────────────────────────────────┐
│                     ROOT ORCHESTRATOR THREAD ("orc" — Resident Agent)                    │
│  Project: Tam-ma/tamma   |   Dial: 85   |   Primary: antigravity:personal (gemini-4)     │
│  Tools: tamma-mcp (orchestrator_capabilities, delegate_task, thread_send/read/fork,      │
│         workflows, 17 typed docs, DCB events, git/worktrees, PR/CI, Full Linear/GH/Jira) │
└───────────────┬─────────────────────────────┬─────────────────────────────┬──────────────┘
                │ delegate (worktree)         │ delegate (worktree)         │ delegate (shared/RO)
                ▼                             ▼                             ▼
┌──────────────────────────────┐ ┌──────────────────────────────┐ ┌──────────────────────────────┐
│ Sub-Thread: Architect        │ │ Sub-Thread: Implementer      │ │ Sub-Thread: Review Panel     │
│ Role: architect              │ │ Role: implementer            │ │ Role: reviewer (2x parallel) │
│ Chain: sol-6.2 → claude_work │ │ Chain: claude_personal →     │ │ Accounts: sol-6.2 + glm-5.3  │
│ Worktree: wt/feat-auth-arch  │ │        kimi_k3.1_pro → glm   │ │ Worktree: shared (read-only) │
│ Output: Design (doc v1)      │ │ Worktree: wt/feat-auth-impl  │ │ Output: Unified Review Doc   │
│ State: completed ✓           │ │ State: working (auto-failover│ │ State: waiting_on_impl       │
│                              │ │  → kimi_k3.1_pro @ 100% wk)  │ │                              │
└──────────────────────────────┘ └──────────────────────────────┘ └──────────────────────────────┘
```

---

## 2. Thread & Sub-Thread Model (`tamma-workflows` + `tamma-store`)

### 2.1 First-Class Thread Entity
Every interactive chat, autonomous ADL workflow, scheduled sweep, or delegated specialist task is represented as a **Thread** in SQLite WAL (`threads` projection folded from DCB events):

| Field | Description |
|---|---|
| `thread_id` | UUIDv7 stable thread identifier |
| `parent_thread_id` | `NULL` for top-level threads; parent UUID for sub-threads (arbitrary tree depth, configurable max depth default `4`) |
| `root_workflow_id` | Links all threads belonging to one ADL / DocumentLifecycle run |
| `role_id` | Bound Tamma agent role (`orchestrator`, `architect`, `implementer`, `reviewer`, `researcher`, `tester`, `debugger`, `ux-designer`, custom) |
| `provider_instance_id` | Currently active account (`ProviderInstanceId`, e.g., `codex:work`, `claude:personal`, `kimi:pro`, `glm:default`, `antigravity:main`) |
| `model_id` & `options` | Active model + reasoning/effort parameters |
| `workspace_mode` | `shared` (parent checkout), `worktree` (fresh isolated Git worktree from `base_ref`), or `scratch` |
| `worktree_path` & `branch` | Bound Git worktree checkout + branch ref |
| `work_state` | `idle`, `working`, `waiting_for_children`, `waiting_for_approval`, `waiting_for_ci`, `completed`, `failed`, `cancelled` |
| `autonomy_level` | Effective dial (`70–100`) inherited from project/workflow with per-thread floor |
| `provider_thread_handles` | Map of `ProviderInstanceId -> native_session_id` (`ProviderThreadCoverage`) for seamless provider switching & return |

### 2.2 Orchestrator (`orc`) Multi-Provider Delegation Primitives
Every Resident Orchestrator thread receives the local `tamma-mcp` toolset (matching T3 Code's orchestration ergonomics while adding Tamma's workflow/document/quota awareness):

1. **`orchestrator_capabilities(filter?)`**: Returns every configured `ProviderInstanceId`, its driver, available models, supported effort/thinking options, **live session/weekly quota remaining**, health/cooldown state, and configured role-chain eligibility. `orc` never guesses which providers are alive or exhausted.
2. **`delegate_task(role, task, target?, isolation, mode)`**:
   - Spawns a child sub-thread with **fresh scoped context** (no parent bloat) OR `fork_from: thread_id` when full context is required.
   - If `target` (`providerInstanceId` / `model`) is omitted, `tammad` resolves the **role's configured Provider Chain**, automatically picking the highest-priority healthy account with remaining weekly/session quota.
   - Supports `isolation: "worktree"` so parallel implementers never collide on disk.
   - Runs asynchronously by default; `tammad` moves the parent into `waiting_for_children` and delivers reactive wakeup events as each child finishes, asks a question, hits an approval gate, or triggers quota failover.
3. **`thread.send` / `thread.queue` / `thread.steer` (`tamma_thread_send(thread_id, text, mode?)` for agents)**:
   - `steer`: injects mid-turn course corrections into a running sub-thread.
   - `queue`: queues a follow-up turn on the active provider session without cold-starting.
   - `auto`: steers a `working` thread and queues otherwise.
   - `restart`: interrupts and retries with revised instructions or a switched provider. It is available to user clients such as the CLI, not to agent-token MCP sends.
4. **`thread_transfer(action: fork | merge_back, source_point)`**:
   - `fork`: branches a thread/checkpoint onto another provider or experimental branch.
   - `merge_back`: distills a child or forked thread's typed documents, diffs, and summary back into the parent orchestrator thread.
5. **`thread_switch_provider(thread_id, target_provider_instance_id, target_model, reason)`**: Lets `orc` itself proactively switch any sub-thread — or its own root thread — to another compatible-tier provider/model at a safe turn boundary via `ContextHandoff` whenever `orc` sees an account approaching/hitting its session or weekly limit (`PROVIDER.QUOTA.THRESHOLD` / `PROVIDER.QUOTA.EXHAUSTED`) or receives a live user routing preference, **and automatically switch back when the preferred primary recovers (`PROVIDER.QUOTA.RECOVERED`)** — resuming the primary's preserved native `ProviderThread` with only a delta `ContextHandoff` of the missed turns (subject to Compatible Model Tiers, ToS-safe cross-provider rules, and Action Catalog audit).
6. **`thread_read` / `task_cancel` / `worktree_handoff`**: Full inspection, cancellation (cascading cleanly to grandchildren + cleaning up temporary worktrees), and seamless promotion of a thread into its own Git worktree.

### 2.3 Agent-to-Agent Messages, Transcripts, and Waits

Agents in one durable thread can contact another through the `tamma` MCP server. `tamma_thread_send` routes to `thread.send`; `tamma_thread_messages` and `tamma_thread_wait` use the daemon methods below. The [user guide](../guides/AGENT-THREAD-MESSAGING.md) covers the complete tool and CLI surface.

#### Sender provenance and hop depth

`thread_messages` stores `sender_kind`, `sender_thread_id`, `sender_attempt_id`, and `hop`. Existing rows migrate to `sender_kind = 'user'` and `hop = 0`. Calls from Desktop or the CLI have no agent token and remain user messages. Agent-token calls record the sender thread and attempt resolved by the daemon; client-supplied sender fields are rejected as invalid parameters.

Before queued input or a live steer reaches the receiving provider, `wrap_body` prefixes agent text with the sender title and thread ID and states that it is from a peer agent, not the user. User instructions and policies retain precedence.

The token's current hop comes from the greatest hop consumed by its attempt. Consuming a live steer advances it before the provider reads that steer. Each agent send stores `sender hop + 1`; a value greater than 8 fails with `AGENT_HOP_LIMIT`. The sender thread is also limited to 30 sends in a rolling 10-minute window, with `retry_after_ms` on `AGENT_RATE_LIMITED`. Self-sends fail with `AGENT_SELF_SEND`.

`THREAD.MESSAGE.QUEUED` and `THREAD.STEER.APPLIED` carry sender provenance. `THREAD.AGENT_MESSAGE.SENT` is tagged for both sender and target so their timelines can show the exchange.

#### Attempt-scoped agent tokens

When `begin_attempt` starts a turn with messaging enabled, it mints 32 random bytes (256 bits). Only the SHA-256 hash is stored in `agent_tokens(token_hash, thread_id, attempt_id, project_id, hop, expires_at)`. The expiry is 21,600 seconds (6 hours), and a trigger deletes the token when its attempt leaves `running`. Resolution therefore binds the sender to a live thread attempt rather than trusting model-provided identity.

The turn-level `tamma` MCP server receives this token and the `agent` tool profile; a turn without a token receives `read_only`. The provider hub moves the token into a private `TAMMA_AGENT_CONFIG` file before driver dispatch, as detailed in [Streaming Provider Runtime and MCP §4](./STREAMING-PROVIDER-RUNTIME-AND-MCP.md#4-tamma-mcp-control-plane-server-cratestamma-mcp-tamma-mcp). Tokens are redacted from tool results and are not included in `thread.get`.

#### `thread.messages`

`thread.messages {thread_id, before_ordinal?, limit?}` returns `{"messages": [...]}` from the durable `thread_transcript`, newest first by descending transcript ordinal. `before_ordinal` is exclusive. The default limit is 50 and the valid range is 1–100.

Message entries include body, mode, state, and sender fields. Attempt entries include state and output. Message bodies are clipped to 32,768 bytes, attempt outputs to 4,096 bytes, and the accumulated serialized page has a 192 KiB budget. The MCP layer applies its normal redaction and 256 KiB result bound.

#### `thread.wait`

`thread.wait {thread_id, timeout_ms?, after_message_id?, agent_token?}` waits on a condition variable rather than polling. `timeout_ms` defaults to 120,000 and must be 1,000–600,000. It finishes on a terminal state, any state beginning with `waiting_`, drained qualifying work, or timeout. With `after_message_id`, the work predicate includes that message and later entries; the ID must belong to the target thread.

The result is `{timed_out, work_state, last_attempt}`, where `last_attempt` is `{state, output}` or `null`; output is clipped to 8,192 bytes. Agent self-waits fail with `AGENT_SELF_WAIT`. Agent waits emit `THREAD.AGENT_WAIT.STARTED` and `THREAD.AGENT_WAIT.FINISHED`, allowing the sender timeline to show waiting, done, and timed-out states.

#### `agents.messaging` configuration

The built-in catalog supplies this section, and Desktop writes changes through `config.set_local`:

```toml
[agents.messaging]
enabled = true
cross_project = false
```

Both values must be booleans. `enabled` controls token issuance for new attempts and is checked again for agent sends and waits. `cross_project` controls sends between different project IDs. A cross-project send also requires `Governance::decide("thread.agent_message.cross_project") == "automated"`; otherwise it fails with `AGENT_MESSAGE_NEEDS_APPROVAL`. Messaging-disabled and cross-project-disabled sends both use `AGENT_MESSAGING_DISABLED`.

### 2.4 Account failover and governed switches

The Provider Hub checks the role’s ranked accounts when quota, cooldown, or account state prevents a turn from running. It tracks the exact canonical conversation turns each native provider thread has seen. At a switch, it prepares a bounded digest of the missed turns and records delivery in the route’s lineage.

The Orchestrator’s `provider.switch` tool targets the active workflow stage, a sub-agent in the same project, or that project’s chat. `next_fallback` selects an eligible ranked entry. `account.switch` governs ranked entries at level 40. `account.switch.outside_fallback` governs an explicitly requested outside entry at level 65 and requires all ranked entries to be unavailable. The workflow runtime checks project scope, and the hub rechecks classification and eligibility when committing the selection. The raw `thread.switch_provider` RPC is Desktop-only.

The hub persists the selection for the next matching turn without interrupting a live attempt. Workflow stages and sub-agents parked on limits can resume on the selected account. The handoff wraps the prior digest and optional Orchestrator-supplied references in `<tamma-context-handoff untrusted="true">`. The instructions outside the block require workspace inspection before repeating an earlier tool call. An uncertain tool outcome preserves the reconciliation requirement and prevents replay.

`workflow.start`, `workflow.resume`, `thread.delegate`, and `thread.send` also accept structured reference context. The workflow keeps start context in its parameters and resume context in its outputs. Its stage prompts and coding or debug runs receive the latest context in a `<tamma-supplied-context untrusted="true">` block. These fields are bounded and scrubbed before storage. The Tamma AI issue text uses the person’s request, and supplied context stays in the local workflow record.

---

## 3. Bringing ALL Tamma Config, Agents, Templates & Workflows Locally

Every configuration surface from Tamma (`Tam-ma/tamma`) is preserved and unified under a clean, Git-friendly, layered configuration hierarchy:

### 3.1 Four-Layer Configuration Precedence (Lowest → Highest)
1. **Built-in Tamma Defaults** — Compiled into `tammad` (all default agent roles, 17 typed document schemas & validators, standard ADL/bugfix/review workflows, default prompt templates, Action Catalog floors).
2. **Global User Config (`~/.tamma/`)** — User's machine-wide defaults, multi-account provider instances, role-to-provider chains, global prompt/template overrides, global skills, global MCP servers, theme & keybindings.
3. **Repository / Project Config (`<repo>/.tamma/`)** — Checked-in team/project overrides: repo conventions, custom workflows, project-specific prompt templates, project agent specializations, project autonomy dial defaults, and Linear/GitHub/Jira project bindings.
4. **Local Uncommitted Project Overrides (`<repo>/.tamma/local.toml`) & Per-Thread Runtime Overrides** — Machine-local overrides (gitignored), e.g., local provider account binding or temporary Autonomy Dial adjustment (`70–100`).

**Exception: `agents.messaging`.** The switches in Settings → Agents apply to every project on the computer and outrank layers 1–4, but a `false` in any of the project's repositories (`.tamma/local.toml`, the project folder's included) wins over them, and what the person set for one project (a runtime override for its folder) wins over both. A `true` in `.tamma/local.toml` does not count as the person's choice, because an agent can write that file. A `.tamma/local.toml` that can't be read counts as `false` (a link, a folder in its place, a folder that can't be opened, a loader warning, or an `agents` or `agents.messaging` that isn't a table), and the refusal names the file; a missing one says nothing. So does a repository of the project whose folder is gone or is now a link; only one taken off the project's list has no say. See [Which setting wins](../guides/AGENT-THREAD-MESSAGING.md#which-setting-wins).

### 3.2 Unified Local Config Directory Layout (`~/.tamma/` and `<repo>/.tamma/`)

```text
~/.tamma/                                 # Global user config root (and mirrored in <repo>/.tamma/)
├── config.toml                           # Autonomy dial, concurrency caps, UI/CLI prefs, telemetry
├── providers.toml                        # ProviderInstanceId registry (non-secret metadata; secrets in OS Keychain)
├── chains.toml                           # Ordered provider-account chains per role/phase + failover rules
├── governance.toml                       # Action Catalog rules, always-escalate floors, per-doc-type acceptance rules
├── connectors.toml                       # Forge (GitHub/GitLab/Gitea) & Tracker (Full Linear/GH Projects/Jira) bindings
├── mcp.toml                              # Global & per-role MCP servers (auto-mounted into compatible sub-threads)
├── agents/                               # All Tamma agent role definitions (YAML/TOML + Markdown system prompts)
│   ├── orchestrator.toml                 # Resident Orchestrator ("orc") config, tools, chain, delegation caps
│   ├── analyst.toml
│   ├── researcher.toml
│   ├── architect.toml
│   ├── planner.toml
│   ├── implementer.toml
│   ├── reviewer.toml
│   ├── tester.toml
│   ├── debugger.toml
│   ├── ux-designer.toml
│   └── custom-*.toml                     # User-defined specialist agents
├── templates/                            # All Tamma prompt & document templates (Handlebars/Tera)
│   ├── prompts/                          # Role system prompts, task briefs, ContextHandoff, review rubrics
│   ├── documents/                        # Templates for all 17 Typed Work Documents (Design, Plan, Review, etc.)
│   └── forge/                            # PR body, commit message, issue/story, and Linear Document templates
├── workflows/                            # Full declarative Tamma workflow catalog (YAML/TOML)
│   ├── adl-full.yaml                     # Issue → Research → Clarify → Design → Plan → Code/TDD → Review → PR → Merge
│   ├── feature-epic.yaml                 # Spec → Epics → Stories → Implementation Plans → Parallel Sub-Thread Fan-Out
│   ├── bugfix-fast.yaml                  # Reproduce → Diagnose → Fix → Regression Test → PR
│   ├── pr-review-and-ci-fix.yaml         # Watch PR → Read CI Logs → Fix Failures → Reply to Review Threads
│   ├── security-audit.yaml               # ThreatModel + Static Analysis + Findings Review
│   └── custom-*.yaml                     # User/repo custom workflows
├── conventions/                          # Coding standards, architecture rules, AGENTS.md / CLAUDE.md adapters
└── skills/                               # Progressive-disclosure SKILL.md bundles (shared across providers)
```

### 3.3 Agent Role Definition Schema (`agents/<role>.toml`)
Each Tamma agent role is first-class, inspectable, and editable (in text or in Desktop's Config Studio):

```toml
id = "implementer"
display_name = "Implementer"
description = "Writes production code and unit/integration tests inside an isolated Git worktree."
prompt_template = "templates/prompts/implementer.md"
provider_chain = "coding-primary"         # References chains.toml (e.g., claude:work -> kimi:pro -> glm:default)
default_workspace_mode = "worktree"       # shared | worktree | scratch
allowed_tools = ["file_read", "file_edit", "shell_exec", "git_local", "test_run", "doc_emit"]
denied_tools = ["pr_merge", "git_force_push", "linear_delete"]
produces_documents = ["Prose", "TestSpec"]
max_turns = 80
max_concurrent_instances = 3              # Bounded local parallelism
mcp_mounts = ["tamma-mcp"]
```

### 3.4 Workflow-to-Thread Execution Mapping
Every Tamma workflow definition (`workflows/*.yaml`) compiles cleanly onto the Thread & Sub-Thread runtime:
- **Workflow Instance** → Root Orchestrator Thread (`parent_thread_id = NULL`, `root_workflow_id = wf_id`).
- **Stage (`produce`, `validate`, `review`, `revise`, `accept`)** → Either executed in the active stage sub-thread or fanned out to parallel specialist sub-threads (e.g., **Review Panel** spawns 2–3 sub-threads on *different* provider families such as `codex:sol` + `glm:5.3` so reviews are genuinely independent!).
- **Deterministic Validation & Bookmarks** → Executed natively in Rust (`tamma-core` + `tamma-workflows`) outside any LLM turn, so crashes or provider switches never lose progress.
- **Human / Orchestrator Gates (`accept`)** → Surface simultaneously in the Root Thread Chat, the Desktop Task View Decision Inbox, CLI `tamma inbox`, and the Mobile Companion push card.

---

## 4. Desktop & CLI Surfaces for Threads, Providers & Tamma Config

### 4.1 Desktop UI Surfaces
- **Thread & Sub-Thread Tree (Left Inbox & Timeline):** Expandable tree under every workflow/session showing `orc` at the root and every child sub-thread underneath with live state pill, **Provider Account badge + color dot**, model name, worktree branch, elapsed time, and quota indicator. Clicking any sub-thread focuses its live transcript, turn-scoped diff, PTY output, and typed documents without leaving the parent workflow.
- **Orchestrator Provider Matrix:** In the composer and `orc` inspector, see all enabled provider accounts + remaining session/weekly bars, toggle which providers `orc` is allowed to delegate to, and edit **Role → Provider Chain** mappings via drag-and-drop.
- **Tamma Config Studio ("Extensive Power, Zero Friction"):** Progressive-disclosure UI that works out-of-the-box via auto-discovered defaults & curated presets (*Balanced Solo*, *Multi-Sub Optimizer*, *Strict Supervised*, *Full Auto*), visual drag-and-drop **Compatible Model Tiers** & per-task priority chains, `allow_roles` / `deny_roles` chips, live **"Simulate Routing"** dry-run preview, one-click Undo/Reset, and **Conversational Config via `orc`** (tell `orc` routing/policy changes in plain English → `orc` presents a 1-click audited diff card). Power users toggle into two-way synced raw TOML/YAML + layer diff (`Built-in` vs `Global ~/.tamma/` vs `Repo .tamma/` vs `runtime`) with live schema validation for:
  - **Agents** (roles, system prompts, chains, tool allowlists, concurrency caps)
  - **Templates** (all 17 typed document templates, prompt templates, PR/Linear templates)
  - **Workflows** (visual stage DAG preview + YAML editor + version pinning)
  - **Conventions, Skills & MCPs** (repo rules, progressive skills, MCP server health)
  - **Autonomy Dial & Action Governance** (70–100 default, per-doc-type rules, always-escalate locks)

### 4.2 CLI Surfaces (`tamma`)
- `tamma threads [--tree]` — Renders the live Orchestrator → Sub-Thread tree with provider accounts, worktrees, and states.
- `tamma agents list | edit <role>` — Inspect/edit local Tamma agent roles and their provider chains.
- `tamma workflows list | run <workflow> [--issue TAM-12]` — List and launch local Tamma workflows.
- `tamma templates list | eject <template>` — Eject any built-in Tamma prompt/document template into `~/.tamma/templates/` or `.tamma/templates/` for customization.
- `tamma config show --resolved [--project <path>]` — Prints effective merged config with source layer provenance for every key.

---

## 5. Parity & Migration Guarantee from `Tam-ma/tamma`

- **Lossless Import (`Story 47-2` → `Story D1-3`):** The signed `tamma-local-export-v1.tar.gz` bundle exported from legacy Tamma single-user mode imports directly into `~/.tamma/` — preserving custom prompt overrides, conventions, provider chains, Autonomy Dial settings, governance overrides, workflow state, and typed document history.
- **Zero Drift with Tamma SaaS:** Both Tamma SaaS (`Tam-ma/tamma`) and TammaDesktop consume the same versioned `@tamma/document-contracts` schemas for the 17 Typed Work Documents, DCB event envelopes, and Action Catalog action IDs, so workflows, templates, and conventions written in `.tamma/` work seamlessly across personal TammaDesktop and team Tamma SaaS repositories.
