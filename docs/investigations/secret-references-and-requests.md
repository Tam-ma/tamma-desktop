# Secret references, providers and safe secret requests

Adapted from T3 Code (read-only study of its secret code; Tamma's implementation is new Rust/TS
code). Paths below are relative to the T3 Code repository. Its history is one squashed commit
(`082bc2cb`), so "lasting" vs "interim" is judged from code and comments, not churn.

## What T3 Code does

| Piece | Where | Verdict |
|---|---|---|
| `SecretReference {provider, reference}` — settings name a secret, never hold it; "Final once shipped" | `packages/contracts/src/secretReference.ts:6-27` | Lasting — adopted |
| Provider definition (label, syntax check, placeholder) + driver (`read`) + registry refusing duplicate kinds | `packages/secret-provider-core/src/shared/definition.ts:4-35`, `src/server/driver.ts:16-46`, `packages/secret-provider-definitions/src/registry.ts:4-6` | Lasting — adopted as `SecretProvider` + `SecretRegistry` |
| 1Password through `op`, read-only, `--cache=false`, 45 s bound, logs exit code only | `packages/secret-provider-onepassword/src/server/driver.ts:13-44,91-119`; reference syntax `src/shared/definition.ts:26-41` | Lasting — adopted (`op read`, one default account) |
| Batch `op inject` through a temp template file | `…/onepassword/src/server/driver.ts:46-77` | Skipped: Tamma reads one reference at a time, at use |
| Credential field = literal \| reference; unreadable reference fails closed (no silent account switch) | `packages/contracts/src/settingsSecretValue.ts:8-16,42-60`; `apps/server/src/secrets/settingsSecretValue.ts:32-49` | Lasting — adopted (`SecretInput`) |
| Per-instance env value = string \| reference | `packages/contracts/src/providerInstance.ts:32-37` | Adopted for Settings-only keys (values must be keychain references) |
| Stored-env compat encoding for older builds | `packages/contracts/src/providerInstance.ts:38-62` | Interim (back-compat shim) — skipped |
| Cloud voice key accepts a redacted value or a reference | `packages/contracts/src/environmentHttp.ts:851-857` | Pattern adopted (no voice feature) |
| Literal secrets moved out of settings into an owner-only file store | `apps/server/src/serverSettings.ts:757-784`, `apps/server/src/auth/ServerSecretStore.ts:162-252` | Replaced: Tamma stores them in the OS keychain |
| Resolver keeps every read (failures too) for the server's life | `packages/secret-provider-core/src/server/SecretResolver.ts:1-3` | Interim (fits T3's rebuild model) — skipped |
| Secret request card, one-use HMAC ref (24 h), consume lock, owner-only file via `wx` + rename, hourly sweep | `apps/server/src/secrets/SecretRequests.ts:1-4,33-38,91-95,224-270,272-326,346-392` | Lasting idea — adopted with one-use deletion right after the consuming action, 1 h safety net |
| "Pasted in chat" value → file, no card | `apps/server/src/secrets/SecretRequests.ts:4,328-344`; `apps/server/src/mcp/OrchestratorMcpService.ts:~2455` | Dropped (never in chat) |
| MCP `request_secret` (label, reason, url, delivery, retry key) | `packages/contracts/src/orchestratorMcp.ts:804-858`; `apps/server/src/mcp/toolkits/orchestrator/tools.ts:209-222` | Adopted as `tamma_request_secret` |
| Waiting by polling every 500 ms | `apps/server/src/mcp/OrchestratorMcpService.ts:145,154,~2520-2545` | Interim — replaced by event-driven waiting |
| Claude Code `alwaysLoad` / hidden-from-outside-clients flags | `apps/server/src/mcp/toolkits/orchestrator/tools.ts:219-221` | Client-specific — skipped |
| Answer path | `apps/server/src/ws.ts:2353-2356` | Adopted behind Tamma's Desktop session gate |
| Only consumer of a secret ref: scheduled-task webhook signature | `apps/server/src/scheduledTasks/ScheduledTaskService.ts:1520` | Half-wired there; Tamma adds explicit consumers |
| Agent guidance (sudo via `delivery: "file"` and stdin) | `packages/provider-core/src/server/orchestrationInstructions.ts:19` | Adopted in the tool description |

T3 Code has no OS keychain provider; Tamma's is new.

## How it maps onto Tamma

- **`crates/tamma-secrets`**: `SecretReference`, `SecretValue` (zeroized, redacted, not
  `Serialize`), `SecretInput`, `SecretProvider` + `SecretRegistry`; providers `os_keychain`
  (writable, `keyring`) and `one_password` (read-only, only when `op` is installed and signed
  in). `guard`: the in-memory set of values Tamma holds (checked by the event store), keyed
  fingerprints (memory + keychain only) for the commit guard, and secret-file detection.
- **Connector vault (#101)**: `KeychainVault` writes `connector.<account>.<generation>` to the
  keychain; older `0600` files keep resolving and migrate on first use or start-up: copy, read
  back, switch the row only if unchanged, then delete the file. A user's 1Password reference is
  adopted, never copied or deleted.
- **Fast decisions key**: the existing entry `app.tamma.desktop.jev/<scope>` is recorded as a
  reference (no copy). Replacing writes an alternate entry, verifies, switches, then deletes the
  old Tamma-owned entry. A 1Password reference can be used instead.
- **Settings-only account keys**: `provider.account.secret_env.*` (Desktop session only);
  values go to the keychain, the account stores references, the launch environment gets them;
  plain credential-looking overrides are still refused.
- **Agent secret requests**: `orc.agent.secret.request` / `store_to` / `release` bound to the
  caller's live turn or agent token; MCP `tamma_request_secret` / `tamma_store_secret`;
  metadata-only `SECRET.REQUEST.*` / `SECRET.STORE.*` events; `secret.request.list|answer`
  behind the #116 Desktop gate; every store target and the request itself are always-ask
  actions in the catalog.
- **Guards**: the event-append choke point refuses payloads containing a held value; tool
  output, transcripts and logs are scrubbed; reading `.env*`/keys always asks; Tamma's own
  commits and pushes (and `tamma secrets check-staged` as a pre-commit hook) refuse secret files
  and saved values.

## Hardening after the independent review (PR #125)

- **Saved references are Desktop-only.** A `{provider, reference}` in `connector.account.bind`
  (or any credential field) is accepted only from the Tamma Desktop session, and Tamma's own
  keychain entries can never be pointed at from outside (`validate_user_reference`).
- **Refs and requests are bound to the agent process.** Callers are identified by their live
  turn or agent token *and* the provider process tree they run under (peer PID ancestry), so a
  known turn id is not enough. A `secret_ref` is spent only from that process tree, and handles
  are hidden from durable turn transcripts.
- **Read-once delivery.** On Unix a delivered "file" is an owner-only named pipe: the value is
  never on disk, the first command reads it, and it is deleted the moment that read happens —
  with or without a live turn. A consuming tool call that ends without reading also deletes it.
- **Guards match decoded values and fingerprints.** The event store, logs and transcripts check
  decoded JSON strings, JSON-escaped forms (multi-line keys, quotes) and the keyed fingerprints
  of saved secrets, so they hold after a restart.
- **No-follow file writes.** Project files are written through directory handles opened
  without following links, re-checked after `git` runs.
- **Wider secret-file detection.** `HEAD:.env`, globs (`.e*`, `[.]env`), credential files and
  environment dumps (`printenv`, `$GLM_API_KEY`) always ask.
- **Tests never touch the OS keychain.** Test builds swap it for an in-memory store; reaching
  the real one panics.
- **Known limits.** The commit guard covers commits/pushes Tamma runs and the opt-in pre-commit
  hook, not a plain `git commit` typed in an agent's shell. A credential variable is in the
  tool's own environment, so the tool can see it; Tamma's controls are the approval for env
  dumps and scrubbing of what Tamma records.
