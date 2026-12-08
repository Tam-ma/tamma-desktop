# TammaDesktop — CLI Mode & CLI↔Desktop Handoff Design

**Version:** 1.0.0  
**Date:** 2026-11-26  
**Status:** Draft for implementation planning  
**Owning epic:** [D1 — CLI Mode Parity, Local Migration & Seamless Daemon Handoff](../stories/epic-D1/README.md)

## 1. Purpose and invariants

CLI Mode is the terminal-native control plane for the same local product that Desktop Mode presents graphically. It preserves the existing `@tamma/cli` command and Ink interaction contracts while replacing process-local engine ownership with a thin client of `tammad`.

The design rests on eight invariants:

1. **One daemon, one writer.** `tammad` is the only process that writes `~/.tamma/tamma.db`; CLI, Desktop, and Mobile are clients.
2. **One state root.** All modes resolve `TAMMA_HOME`, defaulting to `~/.tamma`, to the same database, blobs, profiles, worktrees, scratch workspaces, logs, and local socket/pipe metadata.
3. **Execution outlives presentation.** Closing a TUI or Desktop window detaches a client; it does not implicitly stop a workflow, provider session, or daemon.
4. **No shadow engines.** The CLI never constructs an in-process `TammaEngine` in the migrated product. Legacy TypeScript execution, where still required, runs only in the daemon-supervised TS bridge.
5. **Parity before redesign.** Existing command flags, dry-run semantics, issue selection, plan approval, state labels, layered configuration, and legacy slash commands remain recognizable and script-compatible.
6. **Daemon-side governance.** Every mutation, regardless of originating surface, passes through the same autonomy and Action Catalog policy. No CLI flag is a governance bypass.
7. **Resumable synchronization.** Clients consume projected snapshots plus monotonic event cursors. Reconnecting never requires restarting the workflow and never guesses missing history.
8. **Honest scripts.** Human output, JSON output, stderr, and process exit codes are separate contracts. A detached or queued operation is never reported as completed.

## 2. Shared state root and process topology

### 2.1 Canonical layout

```text
~/.tamma/                              # override with TAMMA_HOME
├── tamma.db                           # SQLite WAL; tammad is sole writer
├── tamma.db-wal / tamma.db-shm
├── daemon.sock                        # macOS/Linux, mode 0600
├── daemon.pid / daemon.lock           # identity + single-instance advisory lock
├── config.toml                        # native user-level settings
├── providers.json                     # legacy user provider layer; read-compatible
├── profiles/<providerInstanceId>/     # isolated account HOME/config/cache
├── worktrees/<project-hash>/<wf-id>/
├── scratch/<workflow-id>/
├── blobs/<sha256-prefix>/             # capped content-addressed payloads
└── logs/tammad.jsonl                  # rotating, bounded, secret-redacted
```

On Windows the endpoint is `\\.\pipe\tamma-<user-sid>` with a user-SID ACL rather than a filesystem socket. Repository settings remain in `<repo>/.tamma/config.json`; that directory is configuration input, not a second global state root. `TAMMA_HOME` is resolved before config loading and must be an absolute, user-owned directory after normalization.

### 2.2 Process model

```text
tamma / Desktop / deep link
          │
          ▼
 authenticated local IPC client
          │ connect → protocol hello → snapshot + after_seq subscription
          ▼
       tammad ─── owns workflows, providers, documents, DCB events, PTYs
          │
          └── lazy supervised Node bridge for legacy engines only
```

The CLI contains no direct SQLite writer, provider credential store, standalone polling engine, or independent approval state. Rendering and command parsing stay in TypeScript; the effects they request are daemon RPCs.

## 3. Daemon discovery and automatic bootstrap

Every daemon-backed command uses the same `DaemonSessionFactory`:

1. Resolve `TAMMA_HOME`, endpoint path, expected daemon version, and protocol range without reading secrets.
2. Attempt the local socket/pipe connection and perform `daemon.hello` with the client protocol range, client kind, process ID, and a random client instance ID.
3. If the endpoint refuses connection or does not exist, acquire the bootstrap lock and repeat the check. Another process may have started the daemon concurrently.
4. Validate any PID/lock metadata. A stale file is removed only after the advisory lock proves no live owner; the CLI never kills a process merely because a PID file looks old.
5. Spawn the `tammad` binary from the same signed installation/version lease as the CLI, directly rather than through a shell. Pass explicit state-root and protocol arguments; inherit only a sanitized environment.
6. Detach daemon stdio into the daemon log and wait with bounded exponential backoff for the endpoint and a successful health/protocol handshake. The default bootstrap deadline is 10 seconds; the command remains cancellable.
7. Return one connected session. Concurrent clients converge on the same daemon; a version/protocol mismatch produces a diagnostic upgrade error rather than a silent downgrade or second daemon.

The daemon runs database migrations before accepting workflow mutations. Read-only status may report `migrating` or `recovering`, but no client opens SQLite to bypass that state. Unexpected bootstrap failure preserves the original error, includes the redacted daemon log path, and exits with code `5`.

### 3.1 Connection loss

A dropped connection does not imply workflow failure. The CLI shows `Reconnecting…`, stops accepting decisions until it has fresh state, and reconnects using the same client instance ID. It requests a snapshot when the server reports a cursor gap. Mutating commands carry UUIDv7 `command_id` values so a retry returns the original receipt instead of repeating an effect.

## 4. Configuration contract

Legacy precedence remains, from lowest to highest:

```text
built-in defaults
  → ~/.tamma/providers.json (legacy user provider layer)
  → <repo>/.tamma/config.json
  → environment variables
  → CLI flags
```

Native `config.toml` stores Desktop-era settings without invalidating the legacy files. The daemon's config adapter exposes one resolved, provenance-tagged view to clients and a legacy-shaped `TammaConfig` to the supervised TS bridge. The existing fallback to `tamma.config.json`, explicit `--config`, `<ENV_VAR>_FILE`, approval and verbose flag overrides, and deprecation warnings retain their current behavior.

Rules:

- The client sends only the CLI-flag overlay and repository context; the daemon resolves the complete configuration so CLI/Desktop cannot disagree.
- Secrets are replaced with opaque keychain references at the trust boundary. Config, status, and `/config` output never print secret values.
- Each resolved field can report its source (`default`, `user`, `repo`, `env`, `flag`, or `import`) for diagnostics.
- A daemon that is already running watches supported config changes or receives an explicit reload RPC. Running workflows read policy such as the autonomy dial at decision time, not from a stale CLI snapshot.
- Invalid config fails before workflow mutation. `start --mode service` retains its legacy idle-with-health behavior where required for compatibility, but local CLI/Desktop status clearly shows that no useful work can run.

## 5. Command surface

`tamma --help` is the human index; `tamma <command> --help` documents all flags. Commands that mutate state accept a client-generated command receipt internally even when the user did not request JSON.

| Command | Behavior | Primary output / termination |
|---|---|---|
| `tamma` | Alias for interactive `tamma start`; auto-bootstraps and attaches to the local engine session. | Ink TUI; detach on ordinary client exit. |
| `tamma init` | Runs the existing interactive generator, creates user/repo layers, registers the current project, and guides OS-keychain credential setup. Preserves `--force` and the legacy `--full-stack` path where explicitly requested. | Human summary; never echoes entered secrets. |
| `tamma import-local <archive>` | Verifies and atomically imports a signed Story 47-2 `tamma-local-export-v1.tar.gz`, then offers independently retryable OS-keychain re-auth. | Per-kind counts, lineage/replay result, and paused/re-auth-pending state. |
| `tamma start` | Starts or attaches to the daemon-backed engine in interactive mode. Supports `--config`, `--approval`, `--once`, `--verbose`, `--debug`, and existing defaults. | Ink TUI unless dry-run/service. |
| `tamma start -i` | Lists eligible issues through the daemon, preserving label exclusion, the ten-item `IssueSelector`, single-candidate auto-selection, and Skip. | Selected issue becomes the same daemon workflow visible everywhere. |
| `tamma start --dry-run` | Selects, analyzes, plans, prints the legacy plan sections, then exits without approval, code changes, push, or PR creation. Dry-run still records an auditable, explicitly marked dry-run workflow. | Exit `0` after the plan or when no issue matches. |
| `tamma start --mode service` | Runs the headless polling service against the daemon: no Ink, auto-approval as in legacy service mode, structured logs, health reporting, and SIGINT/SIGTERM handling. | Foreground service client; termination stops its owned legacy service run loop, not the shared daemon or unrelated workflows. |
| `tamma start --attach <workflow-id>` | Attaches the TUI to an existing workflow and its current pending decision/log cursor. `--take-control` requests the live input lease used by Desktop handoff. | Exact same workflow, not a copied transcript or resumed fork. |
| `tamma status [--workflow <id>] [--json]` | Shows daemon/protocol health, project, engine state, issue/workflow, provider/account, quota/budget summary, uptime, processed count, and pending decisions. | Read-only; exit `0` even when idle, nonzero for unavailable/invalid state. |
| `tamma process-issue --issue <n> [--installation-id <id>] [--config <path>] [--json]` | Processes one issue to its configured terminal/waiting state for CI/worker use. Existing App-auth invocations remain valid; installation ID is mandatory for App auth and optional for an explicitly configured local PAT repository. | No interactive UI; result includes workflow ID, PR, verification and decision state. |
| `tamma desktop [--workflow <id>]` | Launches or focuses TammaDesktop and opens the selected workflow; without one, opens the Workflow Inbox. | Returns after Desktop acknowledges the route; workflow keeps running. |
| `tamma desktop --attach <workflow-id>` | Explicit live Desktop attach/handoff. The daemon routes the workflow and transfers the input lease after Desktop acknowledges. | CLI may remain as a synchronized observer or detach according to `--detach`. |
| `tamma inbox [--state <pill>] [--json]` | Lists pending decisions and workflow inbox items with state, age, issue, project, and unread count. Supports `open`, `accept`, `revise`, `reject`, and `escalate` subactions without bypassing policy. | Human table by default; stable JSON for scripts. |
| `tamma dial <0-100>` | Asks to set the global autonomy level (confirmed in Tamma Desktop). Per-document overrides were removed; Tamma uses its built-in levels. `tamma dial --show` displays the effective value and provenance. | Daemon-validated integer; always-escalate floors remain effective at `100`. |
| `tamma accounts [list\|status\|switch\|reauth]` | Lists provider instances, active role bindings, health and session/weekly/monthly quota windows; requests an explicit switch or guided re-auth. | Never prints tokens or profile secrets. |
| `tamma cost [--period <window>] [--json]` | Shows subscription/API spend, per-workflow and per-provider totals, reset windows, and configured caps. `budget` subactions update budgets through policy. | Distinguishes measured cost, estimate, and unavailable subscription pricing. |
| `tamma pair [--show] [--revoke <device-id>]` | Creates the short-lived pairing payload for Mobile, displays QR plus four-character confirmation flow, lists approved devices, or revokes one. | Pairing token expires after five minutes and is single-use. |
| `tamma replay <workflow-id> [--from <seq>] [--to <seq>] [--json]` | Opens a read-only DCB projection/time-travel view or exports ordered events. Replay never re-executes tools or rewrites live history. | Explicit `replay: true` metadata; live workflow remains unchanged. |
| `tamma upgrade [--version <v>] [--force]` | Uses the signed release channel, preserves running version leases, runs upgrade preflight and a verified state backup, then coordinates daemon restart and migrations. | Rollback instructions and migration result; no silent mid-run binary replacement. |

Legacy `server`, `api`, and `execute-agent` commands are not repurposed as local backdoors. They remain only where a separately packaged compatibility/worker context requires them; local documentation directs users to `tammad`, not an HTTP localhost server.

### 5.1 Output modes

- `--json` emits one versioned result object on stdout for non-interactive commands; diagnostics go to stderr.
- Human tables may adapt to terminal width; JSON field names and exit semantics may not.
- `--quiet` suppresses nonessential progress but never suppresses an error, required decision, or unsafe partial result.
- A workflow left waiting for a decision is reported as `waiting_for_decision`, not as success/failure of the overall issue.

## 6. Ink TUI design

### 6.1 Layout

```text
┌ Tamma Engine ─ Implementing changes… ─ #123 Fix retry loop ─ wf_01J… ┐
│ claude_work · 42% weekly · Dial 85 · $1.27 · 12m 08s · ● connected  │
├──────────────────────────────────────────────────────────────────────┤
│ Main region (one at a time)                                          │
│  • streaming activity/log viewport with bounded history              │
│  • IssueSelector for start -i                                        │
│  • PlanApproval / DecisionCard for a pending gate                    │
│  • Inbox list, account list, or read-only replay when requested      │
├──────────────────────────────────────────────────────────────────────┤
│ /help for commands · queued input: 0 · /desktop to open visual mode │
│ > /                                                                  │
└──────────────────────────────────────────────────────────────────────┘
```

The original `EngineStatus` labels and compact status information remain. The main region swaps to `PlanApproval` while a plan decision is pending and supports `y/n/s/q` and rejection feedback exactly as before. New decision kinds render through the same focus and keyboard model rather than piling modal dialogs on top of logs.

The viewport subscribes only to active-session streams. Debug logs are filtered locally with `/logs`; raw provider output remains bounded and large payloads resolve to daemon blob descriptors. Terminal resize, narrow width, no-color, and screen-reader-friendly plain output are supported.

### 6.2 Slash command registry

Legacy commands are retained alongside new daemon commands. Commands with pending state disable invalid choices instead of reporting a fake success.

| Command | Daemon-backed effect |
|---|---|
| `/status` | Refresh engine, issue/workflow, uptime, processed count, provider, cost and connection state. |
| `/approve [decision-id]` | Accept the current named plan/decision with an idempotent command receipt. |
| `/reject <feedback>` | Reject the current plan/decision and preserve feedback in the event trail. |
| `/skip` | Skip the current issue during plan approval; outside that context it explains why it is unavailable. |
| `/pause` | Pause the engine polling/workflow scheduling lease without discarding the current checkpoint. |
| `/resume` | Resume from the persisted checkpoint and latest cursor. |
| `/dial <0-100> [document-type]` | Update global or per-document autonomy and display any effective governance floor. |
| `/budget [show\|set <amount>] [scope]` | Display or update the selected budget/spend cap, subject to policy. |
| `/provider [list\|use <instanceId>\|rotate]` | Inspect accounts/quota, select an eligible instance, or request ContextHandoff failover. |
| `/desktop` | Launch/focus Desktop on this exact workflow and request live control transfer. |
| `/inbox [state]` | Replace the main region with the shared decision inbox; selecting an item attaches to its workflow. |
| `/replay [workflow-id] [seq]` | Open a read-only timeline projection; returning to live mode uses a fresh snapshot/cursor. |
| `/stop` | Gracefully stop the owned run loop/workflow after confirmation; it is not synonymous with closing the client. |
| `/logs` | Toggle debug-log visibility. |
| `/config` | Print redacted resolved config and per-layer provenance. |
| `/help` | List the commands available in the current state. |

Input without a leading `/` is a prompt only in a workflow Chat context; elsewhere it retains the legacy warning rather than being accidentally executed as shell text.

## 7. Bidirectional live handoff

### 7.1 Attachment and control model

`tammad` owns a `SessionAttachment` for each connected surface. An attachment includes `attachment_id`, `workflow_id`, `client_kind`, `last_seen_seq`, permissions, and connection state. Many attachments may observe one workflow. At most one attachment holds the interactive **control lease**, which authorizes steering/composer input; explicit decision commands are still validated independently and use first-completion-wins receipts.

A handoff is an atomic daemon operation:

1. Source client calls `session.handoff.request` with workflow ID, target surface, current attachment ID, and command ID.
2. The daemon verifies the workflow exists and records a handoff-pending event. No workflow phase or provider session changes.
3. The target launches/focuses if necessary and calls `session.attach` with its last cursor (or requests a snapshot).
4. Once the target has rendered the current projected state and pending decision, it acknowledges readiness.
5. The daemon transfers the control lease and emits `SESSION.HANDOFF.COMPLETED` with the same workflow ID and current sequence. The source becomes an observer or detaches according to the request.
6. If launch/attach/acknowledgement fails or times out, the daemon emits a failed handoff event and leaves control with the source. Execution continues throughout.

There is no export/import, transcript replay into a new session, workflow restart, duplicate provider turn, or “copy then delete” step.

### 7.2 CLI → Desktop (`/desktop`)

- With no active workflow, `/desktop` opens the shared inbox.
- With an active workflow, `/desktop` sends the workflow ID and current cursor. Desktop opens its existing Chat/Timeline/Documents selection for that workflow, resolves any pending decision, and acknowledges when interactive.
- The TUI displays `Desktop attached at seq N; this terminal is now observing` and offers `/desktop --take-control` semantics through a subsequent attach request if the user wants control back. `--detach` exits the TUI after acknowledgement.
- If Desktop is not installed or cannot launch, the TUI prints the exact `tamma://` route and install/registration guidance, remains in control, and exits with a visible error only if the invocation was a standalone `tamma desktop` command.

### 7.3 Desktop → terminal (“Open in terminal”)

Desktop asks the daemon for the current workflow attachment, then uses the OS terminal integration to run:

```sh
tamma start --attach <workflow-id> --take-control
```

No token or secret appears in the command line. Local IPC OS authentication and the daemon's same-user policy are sufficient. The TUI first renders a snapshot and pending decision, then requests control. Desktop becomes an observer only after TUI readiness is acknowledged. Closing that terminal detaches rather than cancelling the workflow; `/stop` remains the explicit stop path.

### 7.4 Disconnect, conflict, and zero-state-loss guarantees

- Source disconnect before completion cancels the pending handoff, not the workflow.
- Target disconnect after completion leaves execution running and makes the workflow controllable from any remaining authorized surface.
- Concurrent decisions use the persisted `command_receipts` table. The first valid completion wins; later attempts return `409 Conflict` and refresh the inbox.
- Provider output during handoff is appended once to the DCB stream and rendered from sequence cursors on both surfaces.
- Tests assert unchanged workflow ID, issue/document lineage, worktree HEAD, provider native thread handles, pending approvals, and last committed sequence across both directions and during active streaming.

## 8. Deep links

TammaDesktop registers `tamma://` with macOS, Windows, and supported Linux desktop environments. The OS handler forwards the URL to the running app through single-instance IPC; it does not create a second daemon.

### 8.1 Routes

| Route | Effect |
|---|---|
| `tamma://new?...` | Open a prefilled new-workflow Composer. Submission still requires normal daemon validation and policy. |
| `tamma://workflow/<workflow-id>` | Open the specified existing workflow. |
| `tamma://inbox?decision=<decision-id>` | Open the shared inbox, optionally focusing a still-pending decision. |
| `tamma://pair?...` | Open pairing UI only for a daemon-issued, unexpired pairing session; no device keys in the URL. |

`tamma://new` supports a closed parameter set:

- `repo`: a registered project ID or a canonical local path that the user confirms before registration;
- `issue`: positive tracker issue number or opaque daemon-issued issue ID;
- `workflow`: catalog definition ID, validated against the installed ADL catalog;
- `prompt`: bounded UTF-8 text, decoded once and displayed for confirmation;
- `provider`: an existing `ProviderInstanceId`, never a credential;
- `autonomy`: integer `0–100`, treated as a requested override subject to policy;
- `source`: optional analytics label such as `cli` or `terminal`.

Unknown parameters are rejected or visibly ignored, not forwarded to tools. URLs have a conservative length cap; large prompts/attachments must be staged in the daemon blob store and referenced by an opaque ID. Deep links cannot specify shell commands, environment variables, keychain values, auto-approve flags, merge instructions, or remote JavaScript destinations. External deep-link launches require a confirmation view before any mutation; CLI-initiated same-user routes can focus an already confirmed workflow directly.

## 9. Exit codes and scripting

All supported non-interactive commands use this table. Commander parse errors are normalized to code `2`; unexpected internal failures use `1`. A JSON error object includes `code`, `category`, `message`, `retryable`, optional `workflowId`, and redacted diagnostics.

| Exit | Meaning | Examples |
|---:|---|---|
| `0` | Requested operation succeeded, or a valid poll found no eligible issue. Dry-run plan printed, detach acknowledged, replay exported, or workflow intentionally skipped. | `status`, successful `process-issue`, no matching issues. |
| `1` | Unexpected internal/runtime failure not covered by a more specific code. | Unhandled provider bridge crash outside workflow result mapping. |
| `2` | Command-line usage or input validation error. | Unknown flag, invalid issue number, dial outside `0–100`. |
| `3` | Configuration is missing, malformed, or fails validation. | Invalid repo layer, unresolved provider chain. |
| `4` | Authentication/authorization needs user action. | Expired GitHub token, guided re-auth incomplete. |
| `5` | Daemon unavailable, bootstrap timed out, health check failed, or protocol is incompatible. | Socket cannot be created; upgrade required. |
| `6` | Requested object was not found. | Unknown workflow, project, account, or decision. |
| `7` | Idempotency/state conflict; another actor already changed the object. | Decision already resolved, non-fast-forward attach generation. |
| `8` | Workflow execution failed after being accepted/started. | Unrecoverable implementation or provider execution error. |
| `9` | Governance denied or refused the requested action. | Forbidden effect, missing Desktop session, non-unattended folder refusal. |
| `10` | Budget or all eligible provider quota windows are exhausted. | Spend cap reached; no failover account available. |
| `11` | Tests, CI, acceptance verification, review, or merge gate failed. | Blocking Review, failing required checks. |
| `12` | Import/upgrade integrity or migration failed without committing a partial final state. | Export checksum mismatch, unsupported export schema. |
| `130` | Interrupted by SIGINT before a normal result; conventional shell interruption. | Ctrl-C in a non-interactive wait. |

For `tamma run`, a workflow that started cleanly and is legitimately waiting for a person's decision exits `0` (`ok: true`) with `state: "waiting_for_decision"` and `pending_tasks`; exit `9` is reserved strictly for actual governance refusals/denials. A successfully completed dry-run is always `0` and never returns a special “plan found” code.

## 10. RPC and event contract

Representative methods:

```text
daemon.hello                 daemon.health
config.resolve               config.reload
workflow.start               workflow.attach             workflow.steer
workflow.pause               workflow.resume              workflow.stop
workflow.list                workflow.replay
decision.list                decision.respond
session.attach               session.handoff.request      session.handoff.ack
session.handoff.cancel       desktop.route
provider.list                provider.switch              provider.reauth
cost.summary                 budget.update
autonomy.get                 autonomy.update
pairing.create               pairing.revoke
```

Mutations include `command_id`, expected workflow generation where appropriate, and client identity. Streaming responses use monotonic `seq`; large log/diff/attachment values are blob descriptors rather than oversized frames. IPC frames are capped at 1 MiB. Initial live replay is capped at 128 events, after which the daemon sends a projected snapshot plus current cursor.

New event families include:

- `CLI.COMMAND.REQUESTED|COMPLETED|FAILED` with command kind and receipt, never secret arguments;
- `SESSION.ATTACHED|DETACHED|HANDOFF_REQUESTED|HANDOFF_COMPLETED|HANDOFF_FAILED`;
- `DESKTOP.ROUTE.REQUESTED|ACKNOWLEDGED|FAILED`;
- Autonomy changes use the governed `ACTION.POLICY.UPDATED` / document-policy event names defined by Epic D4;
- `MIGRATION.IMPORT.STARTED|PROGRESS|REAUTH_REQUIRED|COMPLETED|FAILED`;
- existing `WORKFLOW.*`, `DOCUMENT.*`, `DECISION.*`, `PROVIDER.*`, and `COST.*` families remain canonical rather than being duplicated by CLI events.

## 11. Security and privacy

- Socket permissions or Windows pipe ACLs restrict access to the current OS user. No localhost TCP listener is opened by default.
- The CLI and Tauri frontend never read raw keychain secrets for display. Guided re-auth sends credentials directly to the OS-backed secret service through a daemon RPC with no event payload logging.
- Command lines, URLs, logs, status JSON, events, and crash reports exclude credentials and pairing private keys.
- Handoff does not expand privileges. Any surface can request an action, but only the daemon can authorize and perform it.
- Attach and handoff validate workflow ownership and attachment generation. Replay is read-only and must not expose arbitrary blob paths.
- Imported files and deep links are treated as untrusted input. Archive entries, project paths, URLs, and blob hashes are canonicalized before use.

## 12. Compatibility and rollout

1. **Characterize:** snapshot existing Commander help, config layering, Ink behavior, dry-run output, slash commands, and process exit behavior.
2. **Introduce the thin client:** route existing commands through `tammad` while running old/new parity tests against golden fixtures.
3. **Move execution:** lazy-spawn legacy engines only inside the daemon's supervised TS bridge; remove direct engine construction from the CLI.
4. **Add local commands:** inbox, dial, accounts, cost, pair, replay, and Desktop routing use the same RPC/auth/receipt machinery.
5. **Enable handoff:** ship attachment/control lease and both directions behind one protocol version, not independent UI-only simulations.
6. **Import and upgrade:** enable signed legacy export import and repeatable upgrades only after crash/retry/idempotency tests pass.
7. **Deprecate deliberately:** legacy server/SaaS-specific CLI functionality follows Tamma Epic 47's worker-runner extraction and is not silently broken.

## 13. Cross-surface verification matrix

At minimum, CI and release QA cover:

- cold start with no daemon, concurrent cold starts, stale endpoint/lock, daemon crash and reconnect;
- macOS/Linux sockets and Windows named pipes, `TAMMA_HOME` override, config precedence and secret redaction;
- all legacy flags, dry-run no-mutation proof, IssueSelector, PlanApproval, EngineStatus, every slash command;
- CLI→Desktop and Desktop→CLI while streaming, while awaiting approval, while paused, and during provider failover;
- duplicate command delivery, two-client decision races, replay gap fallback, and terminal/Desktop close without workflow loss;
- deep-link validation and single-instance routing;
- every documented exit code in human and JSON modes;
- import twice, interrupted import resume, checksum tampering, re-auth, and rollback;
- no direct CLI SQLite writes, no second daemon, and no provider secrets in output.

The feature is complete only when a user can start an issue in the terminal, open it in Desktop, approve or steer there, return to a terminal on the same workflow, close either surface, and observe the same event sequence, documents, worktree, costs, and final PR without restarting or duplicating work.

## 14. Story mapping

| Story | Design responsibility |
|---|---|
| D1-1 | Package extraction, state-root resolution, config adapter, local IPC, daemon auto-bootstrap. |
| D1-2 | Legacy command/TUI/service/dry-run parity over daemon streams. |
| D1-3 | Signed local export import, idempotent migration, lineage preservation, keychain re-auth. |
| D1-4 | Inbox, dial, accounts, cost, pair, and replay commands. |
| D1-5 | Attachments, control lease, `/desktop`, terminal attach, deep links, zero-loss handoff. |
| D4-5 | Canonical autonomy, action governance, and decision semantics consumed by the CLI. |
| D5-1 | Desktop single-instance integration, protocol registration, native lifecycle, signed updates. |
