# Streaming Provider Runtime, `tamma-mcp`, and Claude Code Dual Transport

**Status:** Implemented (Wave 13A)
**Owner:** Epic D3 (provider runtime) · D9 (control plane)

Wave 13A turns the blocking, single-shot provider contract into a streaming, interactive one. It adds a control-plane MCP server that official harnesses can call back into, and ships a full Claude Code adapter with two interchangeable transports. Related: [Multi-account providers](./MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md) · [Orchestrator threads](./ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md) · [`@tamma/claude-sdk-bridge`](../../packages/claude-sdk-bridge/README.md)

## 1. Streaming driver contract (`crates/tamma-providers/src/driver.rs`)

The `ProviderDriver` trait stays blocking (the daemon runs turns on blocking threads) and fully backward compatible. Wave 13A adds:

| Primitive | Purpose |
|---|---|
| `TurnEvent` | `SessionStarted`, `TextDelta`, `ThinkingDelta`, `ToolCallStarted`, `ToolCallCompleted`, `ApprovalRequested`, `UserQuestionRequested`, `RateLimitObserved`, `UsageUpdated`, `TurnCompleted`, `TurnFailed` |
| `TurnEventSink` | Receives events live (`CollectingSink`, `NullSink` and `FnSink` are provided) |
| `ApprovalHandler` → `ApprovalDecision` | `AllowOnce` or `Deny { reason }`: every answer is for this one request (a person's "always" answer is kept by Tamma's approval memory, never sent to the agent as a grant). **Fail-closed:** no handler, or no answer within `approval_timeout`, means `Deny` |
| `TurnControl` | A cloneable `Arc<AtomicBool>` abort handle |
| `TurnExecutionContext` | Sink, optional approval handler, `TurnControl`, an optional mid-turn steering channel (`steer_channel()`) and the approval timeout |
| `McpServerSpec` | Stdio MCP servers on `DriverContext::mcp_servers` (instance-level) and `TurnRequest::mcp_servers` (turn-level; a later name wins) |
| `run_turn_streaming` | The default adapts legacy drivers (`ScriptedDriver`, non-Claude harnesses) by delegating to `run_turn` and synthesizing events. Streaming drivers override it and implement `run_turn` as `run_turn_streaming` with a `CollectingSink`, so both paths share one implementation |
| `fork_session` / `rollback_session` | Optional; the defaults return `ErrorKind::Unsupported` before any effect |

`TurnRequest` gains `fork_session` and `mcp_servers` (both `serde(default)`), plus a `TurnRequest::new` constructor. `TokenUsage` gains `cache_write_input_tokens` (Claude `cache_creation_input_tokens`), priced at the input rate.

## 2. Claude Code adapter (`crates/tamma-providers/src/drivers/claude.rs`)

Both transports launch the user's **own signed-in, official `claude` binary** inside the instance's isolated `LaunchEnv`: an empty base environment, a private `CLAUDE_CONFIG_DIR`/`HOME`, and ambient `ANTHROPIC_*`/`CLAUDE_*`/credential-shaped variables stripped. Neither transport extracts OAuth material, spoofs headers or calls Anthropic directly. **Both are therefore equally ToS-safe.** The Agent SDK is Anthropic's own wrapper around that same binary.

| `config.transport` | Peer | Requires |
|---|---|---|
| `stream_json` *(default)* | `claude -p --input-format=stream-json --output-format=stream-json --verbose --include-partial-messages --permission-prompt-tool=stdio --model=… [--resume=… [--fork-session]] [--mcp-config=…]` | the `claude` CLI only (pure Rust, no Node.js) |
| `agent_sdk` | `node <config.bridge_command>` (or the command itself when it is not a `.js`/`.mjs`/`.cjs` file), speaking the [bridge NDJSON protocol](../../packages/claude-sdk-bridge/README.md) | Node.js ≥ 22.13 and `@anthropic-ai/claude-agent-sdk` installed next to the bridge |

Optional instance config: `binary` (an absolute path to `claude`), `bridge_command` and `node_binary` (absolute paths).

Shared session loop (one implementation behind a `Wire` codec per transport):

* **Prompt on stdin, never argv.** The user turn (with any handoff context quoted inside it) is the first `user` frame, or the bridge's `start` frame. Model and native-session identifiers must be plain tokens.
* **Streaming.** `stream_event` text/thinking deltas, `assistant` `tool_use` blocks, `user` `tool_result` blocks (sanitized, 64 KiB budget), `rate_limit_event`, and the final `result` usage (`input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `total_cost_usd`, `session_id`, `uuid`) map onto `TurnEvent`s. The bridge wraps raw SDK messages in `sdk_message` envelopes and reuses the same decoder.
* **Approvals.** `control_request`/`can_use_tool` (or the bridge's `approval_request`) calls the `ApprovalHandler`; the matching `control_response` (`allow` + `updatedInput`, or `deny` + `message`) goes back on stdin. The SDK bridge (protocol v2) gets an `approval` frame instead, which cannot rewrite the input: at most `stripDisableSandbox: true`, and the bridge drops only `dangerouslyDisableSandbox` itself. `AskUserQuestion` additionally emits `UserQuestionRequested`. Other control subtypes get an error response.
* **Steering.** Queued steering text is written as follow-up `user` frames until the first `result`. Stdin then closes so the harness finishes any queued input and exits. Follow-up results are merged into one outcome.
* **Cancellation.** `TurnControl::cancel()` sends an `interrupt` control request, waits a bounded grace (5 s by default), then kills the process. The turn reports `ErrorKind::Cancelled`.
* **Errors.** Error results, bridge `error` frames and stderr go through `classify_text`, which normalizes quota (window-qualified), rate limit, auth, context overflow and unknown errors.
* **Fallback.** A bare single-line `--output-format json` result (from a mock or an older binary) is still accepted.

## 3. Per-session MCP injection (`crates/tamma-providers/src/mcp_config.rs`)

When a session has MCP servers, the `stream_json` transport writes `{"mcpServers": {…}}` to a fresh owner-only (`0600` on Unix) file under `<instance profile>/run/`, passes it with `--mcp-config=…`, and removes it when the session ends (an RAII guard). The `agent_sdk` transport passes the same servers inline as the SDK's `mcpServers` option. The user's global harness configuration is never read or modified. Server names are validated, and server environment overrides go through the same credential/injection deny-list as instance overrides.

## 4. `tamma-mcp` control-plane server (`crates/tamma-mcp`, `tamma mcp`)

A pure-Rust MCP stdio server: JSON-RPC 2.0, one message per line, with `initialize` (negotiates `2025-06-18`, `2025-03-26` or `2024-11-05`), `notifications/initialized`, `tools/list`, `tools/call` and `ping`. Each tool call is bridged to the running `tammad` over its authenticated IPC socket for the selected `TAMMA_HOME`. The server attaches only and never bootstraps a daemon.

| Tool | Daemon method | Access |
|---|---|---|
| `tamma_workflow_status` | `workflow.status` (with `workflow_id`) / `workflow.list` | Read |
| `tamma_thread_list` | `thread.list` | Read (project-scoped when `agent_token` is present) |
| `tamma_thread_read` | `thread.get` | Read (project-scoped when `agent_token` is present) |
| `tamma_thread_messages` | `thread.messages` | Read; paged, secret-scrubbed transcript (project-scoped when `agent_token` is present) |
| `tamma_thread_send` | `thread.send` | Agent write; `auto`, `queue` or `steer` |
| `tamma_thread_wait` | `thread.wait` | Agent long-poll; `readOnlyHint: true` |
| `tamma_chat_history` | `orc.tool.chat.history` | Agent read (`data.read`, level 1); own-project Orchestrator ↔ person chat history |
| `tamma_thread_history` | `orc.tool.thread.history` | Agent read (`data.read`, level 1); own-project full thread/predecessor transcript + provider lineage |
| `tamma_ask_orchestrator` | `orc.tool.orc.ask` | Agent read (`orc.ask`, level 15); ask the project's Orchestrator mid-work |
| `tamma_ask_orchestrator_reply` | `orc.tool.orc.ask.reply` | Agent long-poll (`orc.ask`, level 15); check/wait for reply to a prior ask |
| `tamma_document_list` | `document.list` | Read |
| `tamma_provider_status` | `provider.account.status` (with `instance_id`) / `provider.account.list` | Read |
| `tamma_providers_models` | `orc.tool.providers.models` | Project-scoped read with an agent token |
| `tamma_providers_limits` | `orc.tool.providers.limits` | Project-scoped read with an agent token |
| `tamma_connector_list` | `connector.account.list` | Read |
| `tamma_juice_*` (13 tools, one per Juice operation) | `orc.tool.juice.<operation>` | Designer role only (`design_generate` role tool); each call is a `design.*` action gated at its level. See the [Juice connector guide](../user-guide/juice-connector.md) |

### Tool profiles and turn injection

`ToolPolicy::read_only()` exposes the tools that do not require an agent token, including `tamma_thread_messages`, `tamma_thread_read`, and `tamma_thread_list`. `ToolPolicy::agent()` adds the credentialed tools (`tamma_thread_send`, `tamma_thread_wait`, `tamma_chat_history`, `tamma_thread_history`, `tamma_ask_orchestrator`, `tamma_ask_orchestrator_reply`, `tamma_providers_models`, `tamma_providers_limits`, the built-in issue/watch/git tools, and the `tamma_juice_*` design tools). Every tool has `destructiveHint: false` and `openWorldHint: false`, except the Juice tools: they set `openWorldHint: true` because they reach a service outside this computer, and `tamma_juice_delete_generation` sets `destructiveHint: true`.

The credential is a second gate. Even with the `agent` policy, `McpServer` narrows the effective set to `read_only` when no nonempty agent token is available. Credentialed tools are then neither listed nor callable. When an agent token is present, `McpServer` injects it as `agent_token` on every credentialed tool AND automatically on `tamma_thread_messages`, `tamma_thread_read`, and `tamma_thread_list` so the daemon enforces strict project scoping on every thread read; `agent_token` is never exposed as an MCP argument to the model. When `TAMMA_TURN_ID` is set, `McpServer` also injects `turn_id` on `tamma_ask_orchestrator` and `tamma_ask_orchestrator_reply` (falling back to `agent_token` session binding when `TAMMA_TURN_ID` is absent).

For a thread attempt, `begin_attempt` mints a token only when `agents.messaging.enabled` is true. The thread provider clones the default `tamma` server and adds that token when present. If the server has no explicit `--tools`, it adds `--tools agent` with a token and `--tools read_only` without one. A configured explicit tool list is preserved.

`--tools` accepts `read_only`, `agent`, or a comma-separated tool allowlist. `all` is an alias for `read_only`. With no flag, `TAMMA_MCP_TOOLS` selects the policy and otherwise defaults to `read_only`. When both the flag and environment variable are present, their policies are intersected. Disabled tools are neither listed nor callable, and every argument is validated against a per-tool allowlist before the daemon call.

Normal daemon calls have a 30-second IPC deadline. Live model discovery (`tamma_providers_models`) and `tamma_ask_orchestrator` use a 120-second deadline because they can probe multiple accounts or invoke the Orchestrator's chat model. `tamma_thread_wait` uses its requested `timeout_ms` (default 120,000, capped at 600,000) plus 10 seconds, and `tamma_ask_orchestrator_reply` uses `timeout_ms + 10s` when `timeout_ms > 0` (else 30 seconds). Send, wait, and ask calls are not retried after a dropped connection.

### Private agent-token transport

The hub calls `private_agent_config` around each provider dispatch. When the turn's `tamma` server contains `TAMMA_AGENT_TOKEN`, it:

1. writes a fresh `{"mcpServers": …}` document under the provider instance's private `<profile>/run/` directory, with mode `0600` on Unix;
2. removes `TAMMA_AGENT_TOKEN` from the server specification passed to the driver;
3. adds `TAMMA_AGENT_CONFIG=<private file path>` instead; and
4. deletes the file when the dispatch guard drops, including error and failover paths.

The MCP process reads the token from `mcpServers.tamma.env.TAMMA_AGENT_TOKEN` in that file. Direct `TAMMA_AGENT_TOKEN` remains a fallback when `TAMMA_AGENT_CONFIG` is absent.

This file indirection prevents credential exposure in process arguments. Codex `exec` serializes each MCP environment map into `--config=mcp_servers.<name>.env={…}` argv entries. Putting the token directly in that map would expose it through the process command line. Only the private file path travels through that argv now.

### Result safety and injection helper

Results are scrubbed: credential-shaped keys (`*token*`, `*secret*`, `*password*`, `*credential*`, `api_key`, …) are replaced, and string values go through the shared redactor. Pretty-printed tool result text is bounded to 256 KiB. `tamma_thread_messages` additionally caps message bodies at 32,768 bytes, attempt outputs at 4,096 bytes, and its accumulated serialized page at 192 KiB; wait output is capped at 8,192 bytes. Daemon failures become tool errors whose text is `{"error": {"code", "message", "retry_after_ms"}}` (`rpc_error_text`): only the stable `data.code` and `retry_after_ms` are forwarded from the daemon error's `data`, so agents can branch on the code and back off correctly.

`tamma_mcp::tamma_mcp_spec(tamma_exe, home, policy)` builds the `McpServerSpec` (`tamma --home <home> --no-bootstrap mcp [--tools …]`) for a `DriverContext` or `TurnRequest`.

`HubConfig::default_mcp_servers` is copied onto every driver context. At start, `tammad` fills it with the same `tamma mcp` spec when the list is empty, `DaemonConfig::inject_tamma_mcp` is on (the default) and the CLI can be located: `TAMMA_CLI_BIN`, else a `tamma` executable next to the daemon binary. If no CLI is found, nothing is injected.

See the [agent thread messaging guide](../guides/AGENT-THREAD-MESSAGING.md) for arguments, result shapes, limits, CLI commands, and error handling.

## 5. Daemon consent executable

`tammad --consent-executable <PATH>` (or `TAMMA_CONSENT_EXECUTABLE`; the flag wins, empty values are ignored) sets `DaemonConfig::native_consent_executable`. Only peers running exactly that executable (the Desktop app) can grant human consent for native methods. `tamma daemon run` honours the environment variable too.

## 6. Quiet probes, guided setup and live turns (Wave 13D)

### Tier-1 probes and model discovery (`crates/tamma-providers/src/probers.rs`)

The governed `providers.models` and `providers.limits` tools use the caller's project and the `data.read` action at level 1. Both include accounts in the project's or global chains and enabled unranked accounts. Accounts ranked exclusively for other projects are hidden. Each result includes the account's driver and `inFallbackList`.

`providers.models` accepts case-insensitive `account_id` and `provider` filters. The provider filter matches the provider label or driver key. By default the tool calls the hub's catalog discovery for each matching active, enabled account. `refresh: false` reads the saved catalog. A failed probe returns the affected account's fallback catalog and a normalized `discoveryError`.

`providers.limits` reads the hub's recorded limit status across drivers, including Antigravity and ACP registry agents such as Kimi Code and GLM. It reports the binding window, usage percentage, reset time and confidence, staleness, and whether Tamma can check for recovery. The hub combines quiet usage reads, observations from turns, and local plan caps. Accounts without a reading or cap can report `unknown`.

| Driver | Probe (`probe_usage`) | Discovery (`discover_models`) |
|---|---|---|
| OpenRouter | `GET /v1/auth/key`: a `credits` window from `limit` / `limit_remaining` / `limit_reset`, the zero-spend cap and runtime spend | `GET /v1/models` |
| Ollama | `GET /api/version` + `/api/ps`: runtime metadata (version, loaded models, VRAM). The snapshot is sparse, so Tier 1 is never cleared | `GET /api/tags` |
| LM Studio | `GET /v1/models`: runtime metadata | `GET /v1/models` |
| Anthropic / OpenAI APIs | `GET /v1/models`, with rate-limit headers rolled up as `source: "passive_telemetry"`. These are Tier-2 windows; Tier 1 stays unsupported and nothing is cleared | `GET /v1/models` |
| Codex (app-server) | `account/rateLimits/read` (primary / secondary / individual windows, reset credits) | paged `model/list` |
| ACP agents (Antigravity, …) | the quota method advertised in `agentCapabilities._meta`, if any | models advertised at `initialize` |
| Claude Code | the official `claude auth status`. Signed-out maps to `AuthExpired`; otherwise the probe reports `Unsupported` | — |

A transport without a quiet endpoint (Codex `exec`, missing app-server methods) returns `Unsupported`. This keeps Tier 2 and Tier 3 intact.

### Setup and official sign-in (`crates/tamma-providers/src/setup.rs`)

* **`provider.account.setup.check`** reports binary presence and version, the isolated profile, the endpoint, the sign-in state (via a bounded official status command), the login method and ordered setup steps.
* **`provider.account.login.start`** runs the provider's own sign-in flow in the background, inside the account's isolated profile:
  * CLI drivers run their official login command (`claude auth login`, `codex login`, …).
  * ACP drivers run `authenticate`.
  * HTTP drivers validate the already-bound credential against the endpoint.
* **`provider.account.login.status`** reports the attempt as `pending`, `completed`, `failed` or `cancelled`. While pending it can carry the verification page (https or loopback only, with sensitive query strings dropped) and the one-time device code. Neither is persisted to the event store.
* **`provider.account.login.submit_code`** (Desktop session only) hands the code from the Google page to a pending sign-in that waits for one: a separate Antigravity account on `agy` 1.5.22 and later. The code is checked, written to `agy`'s input and dropped; it never reaches an event, a log, an error or the login view.
* `AuthRequired` clears only on a verified completion, and only if the credential generation is unchanged.

### Streaming turn RPCs (`crates/tamma-providers/src/turns.rs`, `crates/tammad/src/ipc/providers.rs`)

`provider.turn.start` returns a `turn_id` immediately. An `ActiveTurnRegistry` then runs the turn on a worker thread through the streaming driver contract.

* **Events.** Every driver event is buffered with a sequence number. The starting connection also receives `provider.turn.event` notifications on a best-effort basis (dropped when the connection is slow). Any client can page through events with `provider.turn.events` (`after_seq`, `limit`, optional `wait_ms` long-poll), which also returns pending approvals and the final result.
* **Steering and cancellation.** `provider.turn.steer` queues steering text and `provider.turn.cancel` cancels the turn.
* **Approvals.** `provider.turn.approval.respond` answers `allow_once` or `deny`, or, from Tamma Desktop, `allow_always` or `deny_always`, which also remember the answer for the request's shape in the project. An approval is answerable as soon as it is announced. It fails closed: when its bound passes (default 5 min), when the turn is cancelled or ends, or when the channel closes.
* **Persistence.** Lifecycle events are recorded as the non-projected `PROVIDER_RUN.TURN.STREAMED` type. Chunks that another event already records are buffered live but not stored (`LIVE_ONLY` in `turns.rs`): text and thinking deltas, `session_started` (`ACT.SESSION.STARTED`), `tool_call_started` and `tool_call_completed` (`ACT.TOOL.STARTED` and `ACT.TOOL.COMPLETED`), and `usage_updated` (`COST.TURN.RECORDED`, which a failed or cancelled turn also gets from the driver's last running total). `rate_limit_observed` is still stored, because the account's quota keeps only the latest reading of a window and drops a bare status. Older threads that stored those chunks still read the same.
* **Compatibility.** `provider.turn.run` is unchanged.

### CLI and Desktop

* **CLI.** `tamma accounts setup <id>`, `tamma accounts login <id> [--no-wait|--status]` (starts a sign-in, prints the device page and code on stderr, then polls), `tamma accounts models <id> [--refresh]` and `tamma accounts probe <id>` (windows grouped as Tier 1 Live / Tier 2 Observed / Tier 3 Local Plan).
* **Desktop.** Typed `DaemonOp` variants (`provider_setup_check`, `provider_login_start`, `provider_login_status`, `provider_models_refresh`, `provider_quota_probe`, `provider_turn_start`, `provider_turn_steer`, `provider_turn_cancel`, `provider_approval_respond`, `provider_turn_events`) use `deny_unknown_fields` and carry only ids and operator text. No credential field exists, and the shared daemon link never long-polls. The account drawer hosts the guided Account Connection panel, and the Interactive Approval Card answers pending tool requests.

## 6a. Turn restrictions: `allowed_tools` and `max_turns` (Wave 14D)

`TurnSpec` / `TurnRequest` carry two optional **hard restrictions**: `allowed_tools`
(`None` = unrestricted, `Some([])` = no tools, `Some(names)` = only those tools) and
`max_turns` (`>= 1` model turns). `Capabilities` reports `enforces_tool_allowlist`,
`tool_allowlist_empty_only` and `enforces_max_turns`; `Capabilities::satisfies` decides
whether a driver can run a given restricted turn.

| Driver | Allowlist | Turn budget | Mechanism |
|---|---|---|---|
| Claude `stream-json` | yes | yes | `--tools` / `--allowedTools` / `--max-turns` / `--strict-mcp-config` / `--setting-sources=user` / `--permission-mode=default`, plus a session gate that denies any approval for a tool outside the allowlist |
| Claude Agent SDK bridge | yes | yes | `start.allowedTools` / `start.maxTurns` → SDK `tools` / `allowedTools` / `maxTurns` / `settingSources: []` / `strictMcpConfig` / `permissionMode: "default"` plus a `canUseTool` gate; an older bridge rejects the unknown fields (fail closed) |
| Direct HTTP (Anthropic, OpenAI, OpenRouter, Ollama, LM Studio) | empty only | yes | one completion, never a `tools` payload; a non-empty allowlist fails `Unsupported` before any request |
| Codex, ACP, OpenCode, Pi, Cursor, Gemini, legacy single-shot | no | no | `Unsupported` before anything is spawned or sent |
| Scripted | yes (configurable) | yes (configurable) | `ScriptedAccount::set_enforces_restrictions(false)` simulates a non-enforcing driver |

The hub validates restrictions (`provider_turn.invalid_turn_budget` /
`provider_turn.invalid_tool_allowlist`), excludes non-enforcing accounts from routing and
failover (`Exclusion::RestrictionsUnenforced`), re-checks capabilities before dispatch, and fails
closed with `HubError.data.reason = "provider_turn.restrictions_unenforced"` when no account in
the chain can enforce them. The daemon's Tamma AI executor (`crates/tammad/src/brain_exec.rs`)
passes every `ExactCall::ProviderTurn`'s restrictions through and maps that error to a blocked
call.

## 7. Verification

* Mock-peer tests for both wires (in-process, every OS): streaming deltas, tool calls, rate limits, usage, allow/session/deny approvals, fail-closed approvals, `AskUserQuestion`, unknown control requests, cooperative and forced cancellation, steering, resume/fork/MCP argv, quota/auth/context/rate-limit normalization, the single-line JSON fallback, and the bridge handshake/approval/interrupt/error frames.
* A Unix-only real-spawn smoke test runs a `/bin/sh` mock `claude` through the isolated launch env. It checks argv, the private `CLAUDE_CONFIG_DIR`, prompt-on-stdin and MCP config cleanup.
* `tamma-mcp`: JSON-RPC round trips against a fake control plane, a live in-process `tammad` round trip (Unix), and a real `tamma mcp` binary stdio test.
* `@tamma/claude-sdk-bridge`: vitest suite against a mocked SDK module (no network or credentials).
* Wave 13D:
  * loopback HTTP probe and discovery tests for OpenRouter, Ollama, LM Studio, Anthropic and OpenAI (`crates/tamma-providers/tests/probers.rs`);
  * daemon IPC journeys covering start → events → approval → respond → steer → completed, cancel, fail-closed approval timeout, setup check, sign-in start/status, model refresh and MCP injection (`crates/tammad/tests/provider_turns.rs`);
  * the `tamma accounts` subcommands (`crates/tamma-cli/tests/accounts.rs`);
  * Desktop op and component tests.
* Wave 14D:
  * per-driver restriction tests (argv / start frame / session gate for Claude; fail-closed before spawn or request for HTTP, Codex, ACP and the extra harnesses);
  * hub routing that skips non-enforcing accounts and fails closed without one (`crates/tamma-providers/tests/turn_restrictions.rs`);
  * a paid Tamma AI run executing a restricted `ProviderTurn` end to end with no compiled brief on disk (`crates/tammad/tests/brain.rs`).
