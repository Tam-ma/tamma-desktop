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
| `ApprovalHandler` → `ApprovalDecision` | `AllowOnce`, `AllowSession` (auto-allows the same tool for the rest of the session), `Deny { reason }`. **Fail-closed:** no handler, or no answer within `approval_timeout`, means `Deny` |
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
* **Approvals.** `control_request`/`can_use_tool` (or the bridge's `approval_request`) calls the `ApprovalHandler`; the matching `control_response` (`allow` + `updatedInput`, plus `updatedPermissions` for `AllowSession`, or `deny` + `message`) goes back on stdin. `AskUserQuestion` additionally emits `UserQuestionRequested`. Other control subtypes get an error response.
* **Steering.** Queued steering text is written as follow-up `user` frames until the first `result`. Stdin then closes so the harness finishes any queued input and exits. Follow-up results are merged into one outcome.
* **Cancellation.** `TurnControl::cancel()` sends an `interrupt` control request, waits a bounded grace (5 s by default), then kills the process. The turn reports `ErrorKind::Cancelled`.
* **Errors.** Error results, bridge `error` frames and stderr go through `classify_text`, which normalizes quota (window-qualified), rate limit, auth, context overflow and unknown errors.
* **Fallback.** A bare single-line `--output-format json` result (from a mock or an older binary) is still accepted.

## 3. Per-session MCP injection (`crates/tamma-providers/src/mcp_config.rs`)

When a session has MCP servers, the `stream_json` transport writes `{"mcpServers": {…}}` to a fresh owner-only (`0600` on Unix) file under `<instance profile>/run/`, passes it with `--mcp-config=…`, and removes it when the session ends (an RAII guard). The `agent_sdk` transport passes the same servers inline as the SDK's `mcpServers` option. The user's global harness configuration is never read or modified. Server names are validated, and server environment overrides go through the same credential/injection deny-list as instance overrides.

## 4. `tamma-mcp` control-plane server (`crates/tamma-mcp`, `tamma mcp`)

A pure-Rust MCP stdio server: JSON-RPC 2.0, one message per line, with `initialize` (negotiates `2025-06-18`, `2025-03-26` or `2024-11-05`), `notifications/initialized`, `tools/list`, `tools/call` and `ping`. Each tool call is bridged to the running `tammad` over its authenticated IPC socket for the selected `TAMMA_HOME`. The server attaches only and never bootstraps a daemon.

| Tool | Daemon method |
|---|---|
| `tamma_workflow_status` | `workflow.status` (with `workflow_id`) / `workflow.list` |
| `tamma_thread_list` | `thread.list` |
| `tamma_thread_read` | `thread.get` |
| `tamma_document_list` | `document.list` |
| `tamma_provider_status` | `provider.account.status` (with `instance_id`) / `provider.account.list` |
| `tamma_connector_list` | `connector.account.list` |

* **Read-only, capability-gated.** Every tool is a read (`readOnlyHint`). `--tools a,b` or `TAMMA_MCP_TOOLS` restricts the exposed set. Disabled tools are neither listed nor callable, and arguments are validated against a per-tool allowlist before anything reaches the daemon.
* **No secret leakage.** Results are scrubbed: credential-shaped keys (`*token*`, `*secret*`, `*password*`, `*credential*`, `api_key`, …) are replaced, string values go through the shared redactor, and output is bounded.
* **Injection helper.** `tamma_mcp::tamma_mcp_spec(tamma_exe, home, policy)` builds the `McpServerSpec` (`tamma --home <home> --no-bootstrap mcp [--tools …]`) to place on a `DriverContext` or `TurnRequest`.

## 5. Daemon consent executable

`tammad --consent-executable <PATH>` (or `TAMMA_CONSENT_EXECUTABLE`; the flag wins, empty values are ignored) sets `DaemonConfig::native_consent_executable`. Only peers running exactly that executable (the Desktop app) can grant human consent for native methods. `tamma daemon run` honours the environment variable too.

## 6. Verification

* Mock-peer tests for both wires (in-process, every OS): streaming deltas, tool calls, rate limits, usage, allow/session/deny approvals, fail-closed approvals, `AskUserQuestion`, unknown control requests, cooperative and forced cancellation, steering, resume/fork/MCP argv, quota/auth/context/rate-limit normalization, the single-line JSON fallback, and the bridge handshake/approval/interrupt/error frames.
* A Unix-only real-spawn smoke test runs a `/bin/sh` mock `claude` through the isolated launch env. It checks argv, the private `CLAUDE_CONFIG_DIR`, prompt-on-stdin and MCP config cleanup.
* `tamma-mcp`: JSON-RPC round trips against a fake control plane, a live in-process `tammad` round trip (Unix), and a real `tamma mcp` binary stdio test.
* `@tamma/claude-sdk-bridge`: vitest suite against a mocked SDK module (no network or credentials).
