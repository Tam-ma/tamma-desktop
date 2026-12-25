# @tamma/claude-sdk-bridge

An optional sidecar for TammaDesktop's Claude Code driver. It wraps Anthropic's official [`@anthropic-ai/claude-agent-sdk`](https://www.npmjs.com/package/@anthropic-ai/claude-agent-sdk) (`query()`, `canUseTool`, `resume`, `forkSession`, `mcpServers`, `abortController`, `includePartialMessages`) behind a strict, typed NDJSON stdio protocol.

The default Claude transport is the pure-Rust `stream-json` adapter and needs no Node.js. Use this bridge only when an instance opts in:

```json
{
  "transport": "agent_sdk",
  "bridge_command": "/absolute/path/to/claude-sdk-bridge/dist/main.js",
  "node_binary": "/absolute/path/to/node",
  "binary": "/absolute/path/to/claude"
}
```

The Rust driver spawns the bridge inside the instance's isolated launch environment: an empty base environment, a private `CLAUDE_CONFIG_DIR`, and ambient provider tokens stripped. When `binary` is set, the SDK runs that exact `claude` executable (`pathToClaudeCodeExecutable`).

## Terms-of-service posture

Both Claude transports are equally ToS-safe. Each runs the user's own signed-in, official Claude Code inside an isolated config directory, with no OAuth extraction, no header spoofing and no direct Anthropic API calls. The Agent SDK is Anthropic's own wrapper around the same binary.

## Installing the SDK

The SDK is loaded at runtime with a dynamic `import()` and is **not** a declared dependency, so the workspace install, typecheck and tests never download it. To use this transport, add it next to the bridge yourself:

```sh
pnpm --filter @tamma/claude-sdk-bridge add @anthropic-ai/claude-agent-sdk
pnpm --filter @tamma/claude-sdk-bridge build
```

If the SDK is missing, the bridge replies with an `error` frame ("… is not installed") and the driver reports the turn as failed. Nothing runs.

## Protocol (v2)

One JSON object per line. The full schema lives in [`src/protocol.ts`](./src/protocol.ts) (TypeScript) and `BridgeWire` in `crates/tamma-providers/src/drivers/claude.rs` (Rust).

| Direction | Frame | Meaning |
|---|---|---|
| driver → bridge | `start` | Sent once, first: `protocol`, `prompt`, `model`, `resume`, `forkSession`, `mcpServers`, `cwd`, `claudeBinary`, `includePartialMessages` |
| driver → bridge | `user` | Mid-turn steering text (accepted until the first `result`) |
| driver → bridge | `approval` | `requestId`, `behavior` (`allow`/`deny`), `scope` (`once`/`session`), `message`, `updatedPermissions`, `stripDisableSandbox` (`true` on an `allow` only: the bridge runs the tool with its own input minus `dangerouslyDisableSandbox`, so Tamma keeps the sandbox on; the driver cannot change any other part of the input) |
| driver → bridge | `interrupt` | Cooperative `query.interrupt()`, then abort after a 5 s grace |
| bridge → driver | `ready` | `protocol`, `sdkVersion` |
| bridge → driver | `sdk_message` | A raw SDK message (same shape as `claude --output-format stream-json`) |
| bridge → driver | `approval_request` | The SDK's `canUseTool`: `requestId`, `toolName`, `input`, `toolUseId`, `suggestions` |
| bridge → driver | `error` | A fatal failure (client-safe text) |
| bridge → driver | `done` | The session ended |

Approvals fail closed. An open request waits for the driver's answer; an interrupt, or the driver closing stdin, denies it. Unknown frames, unknown fields and protocol-version mismatches are rejected.

v2 replaced v1's freeform `approval.updatedInput` with `stripDisableSandbox` (#478). A v1 bridge and a v2 driver (or the reverse) fail at the `start`/`ready` handshake, before any tool runs, rather than on the first sandbox-off request.

Two optional `start` fields are sent only when needed, and always as `true`: `requireToolApproval` (every tool asks) and `ownSettingsOnly` (a turn in a private folder: no user, project or local settings, no other MCP servers, prompting mode). Every turn also carries `settings` (Claude Code settings as JSON, on top of the person's own: every tool asks). With it the prompt waits: the bridge answers with a `settings` frame (the settings the session really runs with, and the version of its Claude Code), and sends the prompt only after the driver's `proceed`. A bridge built before a field existed refuses such a turn, and the driver says to update and rebuild the bridge. The bridge is not shipped with the app, so rebuild it from the same Tamma version after an update.

## Development

```sh
pnpm --filter @tamma/claude-sdk-bridge typecheck
pnpm --filter @tamma/claude-sdk-bridge test   # mocked SDK: no network, no credentials
```
