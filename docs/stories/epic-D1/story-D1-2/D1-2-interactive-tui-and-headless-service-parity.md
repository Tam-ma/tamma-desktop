# Story D1-2: Interactive TUI & Headless Service Parity

Status: drafted

## User Story

As a **developer or CI operator already using Tamma CLI**,
I want `init`, `start -i`, `start --mode service`, `status`, `process-issue`, `--dry-run`, the Ink issue/plan/status components, and slash commands to behave consistently over daemon streams,
So that migration to TammaDesktop does not change my terminal workflow or automation while giving me reconnectable, persistent daemon-backed sessions.

## Priority

P0 — This is the functional compatibility gate for the CLI extraction. A thin client that cannot run the familiar issue-to-plan workflow or preserve headless behavior is not CLI Mode parity.

## Scope

- Port legacy command handlers and Ink components onto D1-1's `DaemonClient` and versioned workflow/decision streams.
- Preserve interactive selection, single-candidate behavior, label filtering, plan presentation and keyboard decisions, engine state/status information, polling controls, dry-run, once, debug, and approval options.
- Preserve headless service behavior, structured logs, health reporting, and owned-run-loop shutdown semantics without putting a second engine in the CLI.
- Provide idempotent daemon RPC implementations for all legacy slash commands and bindings for the extended command registry.
- Normalize non-interactive results and exit codes for scripting.

Out of scope: concrete implementations of accounts/cost/pair/inbox policy services (D1-3/D1-4 and their owning epics), Desktop launch/handoff mechanics (D1-5), and the full ADL engine redesign (D4-3).

## Acceptance Criteria

1. **Legacy command flags remain valid.** `tamma`, `tamma start`, `start -i`, `--mode interactive|service`, `--dry-run`, `--approval cli|auto`, `--once`, `--verbose`, `--debug`, `--config`, `status`, `process-issue`, `init`, and `upgrade` parse with their legacy spelling and defaults. Old valid invocations execute without requiring a new daemon-management flag.
2. **Interactive issue selection is preserved.** `start -i` obtains open issues through the daemon using configured include/exclude labels, displays at most ten candidates with number/title/labels/relative age plus Skip, auto-selects a sole candidate, reports an empty set without error, and starts exactly one workflow for the selected issue. Reconnecting cannot reselect or duplicate it.
3. **Dry-run is select → analyze → plan → print → exit.** The output retains Summary, Approach, File Changes, Testing Strategy, Complexity, and Risks. Dry-run forces planning approval internally as legacy does, never requests implementation/push/PR/merge, leaves the source worktree untouched, records only explicitly marked audit/dry-run artifacts, and exits `0` for a plan or no eligible issue.
4. **Engine status remains recognizable.** The TUI maps daemon workflow phases to the legacy labels for Idle, Selecting Issue, Analyzing, Planning, Awaiting Approval, Implementing, Creating PR, Monitoring CI, Merging, and Error. It shows issue, uptime, processed count, and cost, while adding daemon connection, workflow ID, provider/quota, and dial without removing legacy fields.
5. **PlanApproval behavior is complete over IPC.** Pending plans survive TUI reconnect and render the same plan fields. `y` approves, `n` collects optional feedback then rejects, `s` skips, and `q` invokes the documented exit/stop behavior. A stale/already-resolved decision refreshes state and returns conflict rather than resolving twice.
6. **All slash commands dispatch to daemon operations.** `/status /approve /reject /skip /pause /resume /stop /logs /config /help` preserve legacy behavior; `/dial /budget /provider /desktop /inbox /replay` use typed RPC adapters and current-state availability rules rather than local engine mutation. Invalid context produces an explanatory message, unknown input produces the legacy warning, and every mutation has a command receipt.
7. **Headless service parity is explicit.** `start --mode service` renders no Ink, applies legacy auto-approval, emits structured logs, processes/polls through the daemon, honors pause/shutdown signals, and exposes a healthy/idle/config-invalid state. The legacy health sentinel contract is available for compatibility, while normal local service health derives from `tammad`. SIGTERM stops only the service-owned run loop; it does not kill the shared daemon or other clients' workflows.
8. **`status` and `process-issue` are automatable.** Status reports daemon health and current projected engine state without mutating it. `process-issue` accepts all legacy required options, validates positive issue numbers, preserves App-auth installation requirements, supports configured local PAT operation, returns a stable result with workflow/PR/decision state, and uses design-doc exit codes including `9` for a required decision and `11` for verification/merge-gate failure.
9. **Streams recover without state loss.** A client disconnect/reconnect during logs, provider streaming, issue selection completion, or a pending approval resumes from `after_seq` or a snapshot; no log line is duplicated in the persisted stream, no plan is regenerated solely because the TUI disconnected, and no pending decision disappears.
10. **The built artifact passes parity and platform tests.** Existing CLI unit/integration tests that remain applicable pass without a Docker dependency, new daemon-stream tests pass on all three OS families, and interactive/service/process-issue smoke tests run against the packaged `tamma` binary and a real `tammad`.

## Dependencies

- **Prerequisite:** D1-1 package, config resolver, RPC client, daemon bootstrap, receipts, and cursor synchronization.
- **Prerequisite:** Epic D2 workflow control, TS bridge, streams, and process/health supervision.
- **Prerequisite for real execution:** D3 provider instances and D4 workflow/document services; test doubles may characterize the UI earlier.
- **Feeds:** D1-4 concrete new subcommands and D1-5 live attach/handoff.

## Estimated Effort

6–8 days

## Dev Notes

- Reuse the migrated `IssueSelector`, `PlanApproval`, `EngineStatus`, `SessionLayout`, `LogArea`, and `CommandInput`; adapt their inputs/outputs rather than rewriting their visual language.
- Replace mutable `CommandContext` engine callbacks with a typed command dispatcher plus a projected read model. Do not let a rendered snapshot become an authority over daemon state.
- The legacy `skip` behavior is intentionally narrower than a generic workflow cancel: outside plan approval it explains that no skippable approval exists.
- Pausing stops polling/scheduling at a persisted safe boundary. It must not be implemented as a 500 ms client loop, because the TUI may disconnect.
- Service auto-approval does not override D4-5's always-escalate governance floor. Such actions become waiting decisions and a machine-readable result, not silent approvals.
- Keep update checks fire-and-forget and non-blocking, with failures invisible to JSON stdout.
