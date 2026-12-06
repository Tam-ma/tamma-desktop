# Multi-Account Providers, Quota Tracking, and Failover

**Status:** Proposed implementation design  
**Owner:** Epic D3

A workflow keeps one canonical conversation and workspace lineage in the daemon. Each provider instance owns its authentication, model catalog, native sessions, usage observations, and launch state. Ordered provider chains route by instance and preserve each eligible native conversation when switching back. [System design](./SYSTEM-DESIGN.md) · [Epic D3](../stories/epic-D3/README.md) · [Local event sourcing](./EVENT-SOURCING-AND-WORKFLOWS.md) · [Streaming runtime, `tamma-mcp` & Claude dual transport](./STREAMING-PROVIDER-RUNTIME-AND-MCP.md)

## 0. ToS-Safe Official Harness & Subscription Compliance (T3 Code Pattern)

TammaDesktop operates strictly as a **Control Plane** over official vendor harnesses — never as an OAuth token extractor, header spoofer, or reverse-engineered subscription proxy:

1. **Official Harnesses & Logins Only:** Every subscription executes exclusively through the vendor's official local CLI, SDK, app-server, or ACP runtime owned and signed in by the user on their machine:
   - **Claude Code:** Official `claude` CLI / Anthropic Agent SDK with native `claude auth login` and official `CLAUDE_CONFIG_DIR` isolation (keeping 1.0× 5-hour meter parity; never extracting OAuth tokens or spoofing third-party headers).
   - **Codex / ChatGPT:** Official `codex app-server` / Codex CLI via OpenAI's official ChatGPT plan sharing or `codex login`, using `CODEX_HOME` (and optional shadow home for shared work/personal thread continuation).
   - **Google Antigravity:** Official `antigravity-acp` runtime with official Google browser sign-in and isolated `GEMINI_HOME` profile directories.
   - **Kimi Code, GLM Agent, DeepSeek Harness, etc.:** Official **Agent Client Protocol (ACP) Registry** (ACP v2 preview with v1 fallback) or local official ACP binaries; each vendor's binary owns its auth, sandbox, and tools.
   - **Cursor, Grok Build, OpenCode, Pi, Muse Code:** Official local CLI / RPC modes using the user's own local logins.
   - **OpenRouter / BYOK API Keys / Local Models:** Official explicit API key / endpoint environment overrides (never colliding with cached consumer subscription logins).
2. **Subscription accounts from the same company.** Follow the user's account order. Continue on another subscription from that company only when the active account returns a quota error or an upstream probe confirms its limit has been reached. Keep using the selected account when an earlier account recovers. Users can switch accounts manually. Usage thresholds and automatic return on recovery still apply across companies and between subscriptions and paid API keys. External user-managed hubs (`CLIProxyAPI`) remain strictly user-operated and report-only in Usage → Limits unless explicitly mapped by the user.
3. **Control-Plane Injection via `tamma-mcp`:** TammaDesktop hands workflows, typed documents, DCB events, worktrees, Linear/Forge connectors, and orchestration primitives to each official harness through standard `tamma-mcp` — preserving each vendor's native sandbox, approvals, and billing rules.

## 1. Identity, lifecycle, and isolation

| Name | Meaning |
|---|---|
| `ProviderDriverKind` | Stable integration key such as `claudeAgent`, `codex`, `antigravity`, `opencode`, `cursor`, `gemini`, `pi`, `api`, or `ollama`. Use Desktop's namespaced `acpRegistry:<slug>` wire form for registry adapters. t3code's slug-only driver contract requires an explicit translation. |
| `ProviderInstanceId` | Immutable slug for one configured account. User labels and accents remain editable. Preserve historical references with a tombstone and reject reuse or case-fold collisions. |
| `configGeneration` | Optimistic concurrency version for account configuration and admission. A resolved, redacted-safe fingerprint of authentication and incompatible runtime settings determines native thread eligibility. |
| `CredentialRef` | Opaque reference to a verified OS or isolated provider-owned secret location. Copy goes into volatile launch context only. |
| `BinaryLease` | Driver, installation slot, version, canonical executable path and content identity, owner process birth identity, and lease ID. |

CRUD validates app-owned fields and adapter config independently. Unknown driver payloads round-trip as disabled configuration through supported schema versions, with sensitive fields represented by references. Remove or sign out by closing admission, fencing the generation, draining or stopping owned helpers, then clearing credential bindings and profile data according to the requested action. Record pending cleanup for retry. Credential replacement stages a new version then switches its reference atomically. A failed switch leaves the prior reference usable.

Use a private per-instance filesystem root with isolated `HOME` or `USERPROFILE`, XDG/app data, temporary and provider-specific paths such as `CODEX_HOME` where supported. Use an audited allowlist from an empty environment with curated system values and explicitly bound per-instance overrides. Strip inherited provider/cloud tokens, ambient credential files and agent sockets, loader and runtime overrides. Apply case-insensitive env-key matching on Windows. Cap diagnostics and redact before persistence. Git credentials are handled by the platform effect's separate configuration.

Use an instance-scoped OS keychain service/account tuple for Tamma-owned credentials. External tools may use fixed native OS credential keys despite isolated HOME. Detect this in the adapter's isolation contract. On macOS force a supported provider file-backed store for an affected driver such as Antigravity and verify the selection before first authenticated launch. Provider-owned files that require a native on-disk format are confined to a private per-instance profile and included in the sign-out cleanup contract. Tamma-managed file secrets are encrypted with an OS-keychain-held key. Disable parallel account setup for a driver until an isolated supported mode passes a two-account test. HOME isolation governs account selection. Arbitrary tool execution requires separate sandbox and governance controls. [t3code provider constraints](../../../t3code/docs/internals/providers.md)

Manage binaries in immutable version directories. Install into a staging directory, validate content and protocol compatibility, then atomically promote the active pointer for new leases. Resolve the pointer and acquire the lease under the same installation lock as cleanup. Hold the lease until the last owning helper exits. On restart reconcile using process start identity before collection. Externally managed installs remain external, with tested immutable snapshots where permitted, or fail managed updates explicitly when a stable artifact cannot be guaranteed.

## 2. Adapter contract

The adapter receives verified instance context, an explicit operation, and a read-only capability snapshot. It normalizes native errors into quota exhaustion (optional window and reset time), auth required, transient transport, incompatible runtime, policy denial, cancellation, or unknown outcome. Every callback includes the run and attempt generation. Capability negotiation exposes model discovery, streaming, usage probing, handoff injection, native resume/fork/rollback, and cancellation semantics. Approval and question item IDs round-trip unchanged. Async questions can resolve by canonical user message after disconnect. Blocking replies depend on the live session.

| Family | Runtime contract |
|---|---|
| Claude Code, Codex, Antigravity | Versioned structured SDK, CLI event stream or app-server RPC as appropriate. Fixture-test capabilities per supported version, including differences in rollback and native resume. |
| ACP Registry (Kimi Code, GLM Agent) | Validate registry entry, artifact and executable. Launch stdio ACP, negotiate initialization and session/model capabilities, and use supported structured methods. |
| OpenCode, Cursor CLI, Gemini CLI, Pi | Vendor-supported RPC or structured output behind version adapters. Pin helper ownership per instance or further per thread when native session/tool state requires it. |
| Direct API/BYOK, OpenRouter, Ollama, LM Studio | Explicit account endpoint and key reference, bounded typed streaming, context from canonical history when native threads are absent. Local endpoints expose only the usage and capabilities they can prove. |

Installation, interactive sign-in, and authenticated catalog refresh have dedicated explicit paths. Background health uses known binaries, version/protocol probes that do not create sessions, and documented quiet endpoints where supported. A probe that invokes hooks, starts a browser, or creates a paid turn is ineligible.

## 3. Universal usage observations, limits for all providers, and reset credits

Unlike `t3code` (where live usage bars cover only a subset of built-in drivers), TammaDesktop guarantees **universal usage and limits visibility across 100% of configured providers and accounts without limitation** using a **3-tier observation pipeline** that normalizes every source into a single canonical envelope:

| Tier | Mechanism | Covered Providers | Provenance Tag |
|---|---|---|---|
| **Tier 1: Native Upstream Probers** | Quiet read-only quota/credit/balance endpoints & CLI status RPCs | Claude (`session`/`weekly`/model windows + `extraUsage`), Codex (`5h`/`weekly` + `resetCredits`), Antigravity (`retrieveUserQuotaSummary`), Kimi Code, GLM Agent, Cursor CLI, Gemini CLI, OpenCode, Pi, OpenRouter, Anthropic/OpenAI/DeepSeek/xAI/Fireworks/Together org credit/limit APIs, `cliproxy` hubs | `source: "upstream_probe"` |
| **Tier 2: Passive Header & Turn Telemetry** | Extracts `x-ratelimit-remaining-*`, `x-ratelimit-reset-*`, `retry-after`, exact input/output/cached/reasoning tokens, and verified `429`/limit-exhaustion timestamps from every completed/failed turn | **Any** HTTP, ACP, CLI, proxy, or custom OpenAI/Anthropic-compatible provider — even with no dedicated quota API | `source: "passive_telemetry"` |
| **Tier 3: Local Plan Limits & Rollups** | User-configured rolling windows (`5h`, `daily`, `weekly`, `monthly` token, request, or spend caps + reset weekday/UTC hour) evaluated against the local SQLite `usage_ledger` | Opaque flat-rate subscriptions, custom self-hosted proxies, and local Ollama / LM Studio instances (tokens/sec, VRAM/local throughput & self-imposed budgets) | `source: "local_plan_limit"` |

Every provider observation renders in the same UI contract (Desktop Status Bar, Account Switcher, Dedicated Usage & Limits Dashboard, CLI `tamma accounts --usage`, and Mobile Quota Widgets) with **provenance badges** (`Live`, `Observed`, `Local Plan`) so exact upstream numbers are never confused with local estimates, plus:
- **Pooled Multi-Account & Chain Rollups:** Aggregates remaining usable capacity across multiple accounts of the same provider (e.g., 3 Claude accounts) or across an entire ordered role chain (`coding-primary`), showing total headroom and earliest next reset.
- **Burn-Rate & Historical Analytics:** Computes rolling burn rate (`%/hr`, `tokens/hr`, `$/hr`) and exhaustion ETA (`resets in 4h / exhausts in ~1h 50m at current pace`), plus 7d/30d historical usage breakdown by provider, account, model, project, and workflow.

Use the extended `ServerProviderUsageLimits` envelope with `checkedAt`, stable window IDs, `kind: session | daily | weekly | monthly | custom | other`, `provenance: upstream_probe | passive_telemetry | local_plan_limit`, optional model/provider scopes, `usedPercent` in [0,100], optional UTC `resetsAt` and `windowDurationMins`, and optional `zeroSpendCap`, `resetCredits`, `externalUsage`, `credentialFingerprint`, and typed unavailability. Add Desktop observation metadata outside the envelope for instance/source ID, credential generation, source ordering and last successful check. `resetCredits` retains the available count, next expiry/ID and per-credit options (label, description, count, expiry). When Tier 1 returns `unsupported`, Tier 2/Tier 3 observations remain active if present instead of blanking out the account. A failed Tier 1 probe retains same-generation last good readings with a stale marker. Re-auth invalidates prior-generation data. Treat empty successful full snapshots as authoritative for Tier 1 only. Merge partial observations by window ID and reject out-of-order samples. [t3code usage contract](../../../t3code/packages/contracts/src/providerUsageLimits.ts)

One in-flight quiet probe per source/account, with shared concurrency caps, timeouts, jitter and retry backoff including Retry-After. Poll active accounts on a low-frequency cadence and near known resets with a bounded refresh. Honor model-scoped windows. Expiry triggers revalidation. A past `resetsAt` does not establish refreshed capacity. Verified hard quota errors can cool an account/qualified model even when polling is unsupported.

A `cliproxy` hub has its own source ID and verified endpoint including base path. Ingest a bounded snapshot with source/account IDs, driver, optional workspace and plan, checked time and per-account observations. Hub accounts remain report-only until explicitly mapped to a local instance that uses the same quota source and credential generation. Keep hub secrets in the keychain and scope requests to the configured endpoint.

Reset redemption is an explicit user command. Pin the displayed credit ID, window scope and source account or local instance, then serialize dispatch with a durable effect ID and generation check. Map confirmed results to `reset`, `nothingToReset`, `noCredit`, or `alreadyRedeemed` and refresh on success. Transport timeout enters reconciliation unless upstream offers idempotency. Budget and failover logic do not redeem credits implicitly.

## 4. Ordered chains, compatible model tiers, and admission

Resolve the applicable ordered chain by project, workflow role, **task type**, phase, and **user-classified Compatible Model Tier** (`model_tiers` and per-task policies in `chains.toml`, e.g., `frontier-architect`: `claude-opus-5-5`, `gpt-6.2-astra`, `gemini-4-neon`; `coding-standard`: `claude-sonnet-5-5`, `kimi-code/k3.1-pro`; `ux-design`: `glm-5.3`, `gemini-4-neon`), with explicit fallback precedence documented by D3-4. Every task/role/project policy is independently configurable (and editable in Desktop Config Studio or overridden per thread):
- **Provider/Model Priority Order & Exclusions:** Ordered `(ProviderInstanceId, modelId)` list per task type/role plus explicit `deny_roles` / `allow_roles` filters (e.g., disallowing a model from coding tasks while prioritizing it for UX design).
- **Auto-Switching Behavior Policy:** Configurable per task/role/project as `auto_within_tier` (default), `auto_any_in_chain`, `ask_before_switch`, or `pin_never_switch`, plus configurable preemptive threshold (e.g., switch at `100%` exhausted or preemptively at `95%`) and `auto_return_on_recovery = true | false` (automatically switching back to the higher-priority primary at the next safe turn boundary when `PROVIDER.QUOTA.RECOVERED` fires).

Entries select an instance, model, compatible tier, and required capabilities. Automatic failover selects only among currently available providers/models allowed by the task's configured switching policy and compatible tier (never silently downgrading to an incompatible tier unless explicitly allowed). Freeze the chain version for each selection episode. Filter disabled, unauthenticated, incompatible, exhausted, cooling, or over-budget candidates. A missing observation is unknown, allowing an otherwise healthy candidate under policy. A known hard block persists until a verified recovery observation, or becomes eligible for one bounded recovery attempt after the recorded cooldown/reset where no probe exists.

When a quota failure or bounded transient-error streak trips, record the cause, candidate decisions, source attempt and next selection under the DCB writer. Stop admitting the old attempt, cancel or quiesce it, settle pending operations, and reconcile ambiguous external effects before dispatch. At most one attempt can mutate a workflow generation. A handoff failure never resubmits a prior uncertain effect. Budget denials stop that candidate and policy denials apply across the chain. If all candidates are unavailable, suspend with an explanation and next eligible retry time where known. Re-enter a recovered primary at the next safe run boundary, without interrupting a healthy attempt. Manual switch uses the same fencing and handoff pipeline.

## 5. Context transfer and native continuity

| Entity | Durable fields |
|---|---|
| `ProviderThread` | App thread, instance, credential epoch, runtime compatibility key, private native handle ref, first/last native run ordinal, state. |
| `ProviderThreadCoverage` | App branch/generation, provider thread ID, exact native run ordinals, consumed handoff IDs. Derive covered run sets from completed native runs and explicitly applied handoffs. |
| `ContextTransfer` | Source point (app thread and branch, through-run ordinal, event seq, workspace checkpoint), target run/instance, reason (`switch` or `fork`), status, provenance. |
| `ContextHandoff` | Transfer ID, target run/thread, source threads, exact covered runs or interval set, checkpoint ID/digest, strategy, bounded summary/ref, generator, status (`pending`, `ready`, `failed`, `superseded`), version and timestamps. |

1. Seal the canonical source point once the current attempt quiesces. Include the last reconciled worktree checkpoint, dependency/review decisions and unresolved items. Fence dispatch if workspace state moves before admission.
2. Find a compatible thread for the same account and branch/lineage. Resume without a summary if coverage is complete. Otherwise prefer a bounded delta over missed runs. Use full/checkpoint context for complex gaps and a fresh thread when configuration, credentials, branch history, or native resume diverges. Suspend if neither native continuity nor authorized portable context is viable.
3. Build the handoff from canonical messages, accepted documents, workspace deltas, test outcomes, approvals and remaining work. Preserve source references and omit secrets and private reasoning. Generating with another provider uses explicit destination/policy authorization and budget admission. Commit ready artifact and dispatch intent with the user's original input carried separately. Count handoff coverage only when the consuming native turn is verified. Uncertain injection leaves an explicit unresolved attempt.
4. On rollback supersede handoffs covering removed runs and mark affected provider threads divergent unless native rollback is verified. Fork pins the source checkpoint and resolves context lazily, using a verified same-instance native fork only when supported. Parent continuation keeps its own lineage. Historical events remain visible.

Example: Codex work account covers runs 1–5, Claude personal covers 6–8 using a summary of 1–5, and Codex work resumes at 9 with a delta covering 6–8. Codex personal starts a separate native thread and receives portable context scoped by policy. [t3code switching design](../../../t3code/docs/orchestration-v2/provider-switching-and-context.md)

## 6. Spend accounting and verification

Keep reported API charges, estimated API charges, and imputed subscription value as distinct ledger categories. Use immutable price versions, fixed-point arithmetic, provider usage IDs or stable run/attempt attribution, and idempotent correction entries. Freeze attribution and reserve conservative spend atomically across workflow and project scopes before chargeable dispatch. Reconcile actual usage and release unused holds. If hard-cap admission cannot obtain a finite estimate, exclude that candidate. Late provider accounting and in-flight usage can exceed estimates. Reports show this explicitly with available cancellation and metering guarantees. Subscription estimates and provider reset credits do not reduce the API cash balance.

### Models: requested, resolved and reported

Every stored model field is one of three kinds, and none is ever filled from another (`tamma_providers::model_kinds`):

- **requested:** what the person or the ranking chose (the ranking entry's model; an entry that names none gets the account's default);
- **resolved:** what Tamma asked the tool for, as Tamma knows it: the request with an alias resolved, else the account's default, else the account's first known model;
- **reported:** what the provider said ran.

Only the reported model is "the model that ran". A field named "actual", "used" or similar holds only a reported model. When nothing was reported it is empty and readers show it as unknown. A record written before these kinds were named (with no kind keys, or a turn event with no `modelSource`) reads as unknown, whatever its older `model` or `actualModel` says.

- **Completed turn** (`PROVIDER_RUN.FINISH.SUCCEEDED`): `model` (kept for older readers) and `requestedModel` are the requested model (absent when routing asked for none). `resolvedModel` is the resolved model, and `resolvedModelSource` says how it was known: `selected`, `account_default`, `catalog`, or `unresolved` (nothing was known, so there is no `resolvedModel`). `actualModel` is present only when the tool reported the model it ran. `modelSource` is the source of the usage record's model: `reported`, or the resolved model's source. In events written before `resolvedModelSource` existed, `resolvedModel` was the usage record's model, whatever its kind.
- **Usage record** (`COST.TURN.RECORDED`): `model` is the model a turn is priced and grouped by: the reported model, else the resolved one, else a `<tool>-default` placeholder. `model_source` says which. Only `model_source: reported` makes it the model that ran.
- **Run history** (`PROVIDER_RUN.ROLE.RESOLVED`): `requestedModel`, `resolvedModel` and `actualModel` (reported only). Events written before this carried one `model` of unnamed kind.
- **Turn result and workflow records:** the hub's turn result, workflow outputs, author lists, review routes and settle votes store `model_requested`, `model_resolved` and `model_reported`. The single `model_used` or `model` key they had before is no longer written. An entry that has only that key keeps its account, but its model is unknown.

### Reviewer independence

A review turn names its authors with parallel lists: `review_authors`, `review_author_models` (resolved) and `review_author_reported_models` (empty means not reported). An author whose model is not known (empty, as for a record stored before the kinds were named) is never taken to be the account's default: it matches every model, so a same-provider reviewer is at best a fresh session. Routing orders reviewers on the resolved models, because nothing has run yet. After the turn, each side is judged on its reported model where it has one and its resolved model otherwise, so a report from either side counts. `reviewer_independence_basis` says which kind was compared: `reported` (the reviewer and every author reported), `resolved` (nobody reported) or `mixed`. The completed turn, run history, turn result and review record carry `reviewer_independence`, `reviewer_independence_basis` and `reviewer_independence_failed`. When this comparison shows less independence than the resolved models alone claimed, the review records the weaker independence and marks it failed: the reviewer ran on an author's model after all. The review's title says so too: "which ran on the author's model" when the basis is `reported`, and "which may have run on the author's model" otherwise, because a resolved model on either side is only what Tamma asked for. The review event (`DOCUMENT.REVIEW.RECORDED`) records the weakest independence, the panel's basis (`reported` or `resolved` when every reviewer's check used that kind, else `mixed`), and `reviewer_independence_failed: true` if any reviewer failed.

On the desktop, a usage row from a completed turn is priced and grouped by `actualModel`, else `resolvedModel`, else `model`. A turn with none of these named no model and is grouped under "Default model"; the usage record (`COST.TURN.RECORDED`) names it with its `<tool>-default` placeholder instead.

Ship conformance fixtures for isolated concurrent accounts, helper lifetimes, quota freshness and reset races, deterministic candidate selection, exactly one live attempt, interrupted summary delivery, rollback/fork coverage, and concurrent budget reservations. Exercise one scripted switch away and back on the same app thread with separate providers, then repeat with two accounts on the same driver.
