# Story D1-5: Bidirectional CLI↔Desktop Live Handoff

Status: drafted

## User Story

As a **developer who moves between terminal and graphical review surfaces**,
I want `/desktop`, `tamma desktop --attach <workflow>`, Desktop **Open in terminal**, and `tamma://` deep links to attach to the same live daemon session,
So that I can use the best surface for steering, approvals, diffs, DAGs, or preview without restarting work, copying transcripts, losing decisions, or duplicating provider turns.

## Priority

P1 — This is the defining interoperability feature after CLI parity and the Desktop shell exist. It must be built on durable attachment/cursor primitives rather than UI-specific session transfer hacks.

## Scope

- Implement multi-surface workflow attachments, sequence synchronization, and a fencing-token control lease for interactive steering.
- Implement `/desktop`, `tamma desktop [--workflow]`, `tamma desktop --attach`, `tamma start --attach --take-control`, and Desktop **Open in terminal**.
- Add atomic handoff request/ready/complete/fail flows, observer/detach behavior, timeout/cancellation, and reconnect recovery.
- Register and validate `tamma://new`, workflow, inbox, and pairing routes with single-instance Desktop forwarding.
- Prove zero state loss during active streaming, pending decisions, pause, reconnect, and provider failover.

Out of scope: duplicating workflows for time travel, general remote/mobile handoff UI (D7), transferring PTY writer ownership (D2/D5-5), and allowing unauthenticated deep links to execute work.

## Acceptance Criteria

1. **Attachments identify one shared workflow.** CLI and Desktop call `session.attach` with workflow ID and last cursor, receive the same projected snapshot/pending decisions/current sequence, and subscribe to the same canonical stream. Attaching never creates a workflow, fork, provider session, worktree, or document revision.
2. **`/desktop` and Desktop attach are live and atomic.** `/desktop` and `tamma desktop --attach <workflow-id>` launch/focus the single Desktop instance, route the exact workflow, wait for a rendered-ready acknowledgement, then transfer the steering control lease. Success records source/target attachments and sequence; failure/timeout leaves the source in control and execution running.
3. **Desktop “Open in terminal” performs the reverse handoff.** Desktop launches an allowed local terminal with direct argv `tamma start --attach <workflow-id> --take-control`, without a secret-bearing command line or shell interpolation. The TUI renders current state/pending decisions before requesting control; Desktop becomes an observer only after TUI acknowledgement.
4. **Observer and detach behavior are explicit.** Multiple surfaces can observe the same ordered events, but only the control-lease holder can submit ordinary steering/composer input. Decisions remain independently authorized and first-completion-wins. The source can remain a synchronized observer or detach after handoff; closing either surface never implicitly stops the workflow or daemon.
5. **No events or turns are duplicated or lost.** Handoff while provider text, tool output, document events, or CI updates are streaming preserves monotonic sequence and uses replay/snapshot gap recovery. Tests assert unchanged workflow ID, issue/document lineage, worktree HEAD, provider native thread handles, pending decision IDs, current cursor, and exactly one provider turn across both directions.
6. **Races and failures resolve honestly.** Simultaneous handoff requests use fencing tokens and command receipts; only one control lease generation succeeds. Target crash, source disconnect, daemon restart, stale readiness, or timeout produces a recoverable failed/expired handoff and a valid controlling/observer state. Duplicate decision responses return the original receipt or `409 Conflict` without overwriting the first result.
7. **Deep links open validated routes.** Registered `tamma://workflow/<id>`, `tamma://inbox?decision=<id>`, `tamma://new?...`, and daemon-issued pairing routes reach the running Desktop via single-instance IPC. `new` supports the closed repo/issue/workflow/prompt/provider/autonomy/source parameter set, validates values, and opens a confirmation Composer rather than auto-executing external input.
8. **Deep links cannot become an execution or secret channel.** Unknown/oversized/malformed parameters, unknown document/workflow/provider IDs, dial outside `70–100`, arbitrary paths/commands/environment, embedded credentials, and remote JavaScript destinations are rejected or visibly ignored according to contract. Large content uses an authenticated daemon blob reference; secrets and auto-approve/merge instructions are prohibited.
9. **Launch failures preserve a useful terminal path.** If Desktop is unavailable or protocol registration fails, `/desktop` remains attached in the TUI and prints the validated route plus installation/registration guidance. Standalone `tamma desktop` returns a typed error and nonzero exit; neither case cancels or forks the workflow.
10. **Real cross-process E2E passes on every desktop OS.** Packaged CLI, daemon, and Desktop complete terminal → Desktop → terminal during an active turn and a pending approval, survive closing/reopening both surfaces, maintain event-to-render latency within the 50 ms local p95 target after attachment, and leave one final audit trail and PR/result.

## Dependencies

- **Prerequisite:** D1-1/RPC receipts and D1-2 `start --attach`, TUI streams, decisions.
- **Prerequisite:** D2 session/stream infrastructure and D5-1 Desktop single-instance, native launch, and protocol handler.
- **Prerequisite for target views:** D5-2 inbox and D5-3 central canvas/composer; D3 provider thread continuity for failover tests.
- **Related:** D7 remote attachment must reuse these semantics without weakening same-user/security boundaries.

## Estimated Effort

6–8 days

## Dev Notes

- Model handoff as a small daemon state machine, not a Desktop deep-link fire-and-forget. The readiness acknowledgement is what prevents a blind transfer to a window that failed to render.
- Control lease governs steering, not workflow execution and not whether another authorized surface can resolve a decision. Keep those concurrency domains separate.
- Attachment connectivity is ephemeral; workflow state is durable. A daemon restart can invalidate leases safely without invalidating documents/bookmarks.
- Validate workflow IDs before using them in direct process arguments. Never build a terminal command string from URL/user input.
- A ready acknowledgement should mean the target has a coherent snapshot and visible pending decision, not that every lazy diff/preview stream has loaded.
