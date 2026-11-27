# Implementation Plan — Story D4-4: Resident Local Orchestrator Agent & Toolset

## Scope & Deliverable

Deliver the daemon-resident Orchestrator actor, durable ordered Chat/workflow mailboxes, bounded grounded context builder, native and MCP tool gateway, acceptance routing integration, and D3 multi-account continuity/failover. Include command/tool journals, redacted observability, restart/redelivery handling, and deterministic fake-model tests proving that only committed daemon receipts—not model prose—represent actions.

## Pre-Reading

- `docs/stories/epic-D4/story-D4-4/D4-4-resident-local-orchestrator-agent-and-toolset.md` — acceptance criteria and trust boundaries.
- `docs/stories/epic-D4/README.md` — resident-agent, Chat-front-door and acceptor-as-actor principles.
- D4-2 AcceptanceRequest/bookmark protocol and D4-5 policy/Task View APIs.
- D2 DCB channels, process supervision, leases/fencing, blobs and replay; D3 provider chains/profiles/ContextHandoff/quota/cost APIs.
- Companion repo `Tamma/docs/stories/epic-39/README.md` §resident agent and Stories 39-17/18/19 design/tests where available.
- Companion repo Tamma Epic 43 MCP governance limitations, tool-loop gate and acceptance-routing guidance.
- D4-3 workflow commands/graph projections and D5-3 Chat/composer contract needs.

## Design Decisions

- **D1 — Durable actor, replaceable model process.** The Orchestrator actor/mailbox lives in `tammad`; provider subprocesses are leased/restartable D3 resources. Conversation identity, summaries, checkpoints and pending work live in SQLite/DCB.
- **D2 — Two typed channel namespaces.** `user` messages carry explicit local-principal intent; `workflow` messages carry run/bookmark/acceptance context and require daemon provenance. The context builder labels both so workflow evidence cannot impersonate user instructions.
- **D3 — Mailbox transport may redeliver, logical processing is deduplicated.** Stable message IDs + unique processing journal/result ensure one logical turn/tool operation. A response retry returns the recorded result or an honest uncertain state.
- **D4 — Tool gateway is the only model I/O effect path.** Native tools and MCP names resolve to typed descriptors; every call passes scope, schema, output cap, redaction and governance. No provider process receives ambient daemon keychain/environment or a generic privileged shell.
- **D5 — Reads are scoped and cited; mutations are commands.** Read tools accept explicit project/workflow/issue scopes and return source IDs/cursors/revisions. Mutations call canonical application services with command IDs and expected revisions; orchestrator text references those receipts.
- **D6 — Acceptance routing uses policy outcomes, not an LLM-invented threshold.** D4-5 supplies effective rules/dial/floors and eligible principal. The model reasons within that context, but deterministic guardrails validate its self/human route and final response before lifecycle resume.
- **D7 — Context compaction never deletes source history.** Summaries reference `[fromSeq,toSeq]` and document IDs; original DCB/documents remain. Pending decisions, blocking Reviews and open bookmarks are injected as structured state even if old chat is compacted.
- **D8 — MCP is conservatively governed.** Static descriptors cannot enumerate remote MCP capabilities. Coarse `effect:mcp.tool.invoke` defaults AlwaysHuman; server/tool names and arguments are validated/redacted, and no unclassified dynamic name silently becomes automated.

## Implementation Steps

1. **Define channel, mailbox and actor contracts.** Add message IDs/kinds, correlation/causation, workflow/bookmark/acceptance references, attachment blob descriptors, delivery/processing states, sequence ordering, bounded queue policies and Chat/Acceptance API schemas.
2. **Add Orchestrator persistence and supervision.** Create local agent config, mailbox, processing run, summary/checkpoint and tool invocation tables; implement actor startup/recovery, ordered dispatch, backpressure, cancellation, heartbeat and fenced provider generations.
3. **Implement durable Chat ingress/egress.** Accept prompts/attachments/queue-vs-steer intent, emit `CHAT.*`, persist assistant deltas/final responses with citations/receipts, and connect CLI/Desktop subscribers using standard cursor sync. Never expose raw provider credentials.
4. **Implement the context builder and compactor.** Query visible project/workflow/document/event state, include fresh rules/dial/quotas/pending decisions, cap logs/diffs/attachments, produce source-cited summaries and preserve structured open gates/blocking findings across compaction.
5. **Implement native read tools.** Add typed project/Git/event/document/workflow/log/inbox/quota/cost/policy queries with project authorization, page/byte limits, blob references, revision/cursor citations, redaction and deterministic error results.
6. **Implement governed mutation tools.** Bind workflow start/pause/resume/stop/steer, decision response, account switch and effect requests to application services and command receipts. Validate expected generation/revision, record requested vs committed outcome, and prevent direct document/stage/shell bypass.
7. **Implement MCP gateway integration.** Configure explicit local servers through existing/approved MCP client facilities, enumerate names for display, map calls to the coarse governed action, require default human approval, bound/sanitize inputs/results and audit server/tool/arguments by safe hash/schema.
8. **Integrate provider chain and failover.** Resolve orchestrator role account chain, start isolated native sessions, stream fenced deltas, persist native thread handles/checkpoints, and invoke D3 ContextHandoff on quota/error policy with delta summary and source ranges. Keep accounts' native continuity separate.
9. **Implement AcceptanceRequest consumption/routing.** Deduplicate requests, load full lineage and fresh D4-5 policy, request model reasoning, validate self/human route and decision, create/find one Task View item when assigned, and resume the exact lifecycle bookmark with guardrails/receipts.
10. **Implement recovery and reconciliation.** On restart redeliver unprocessed mailbox/acceptance messages, fence old provider streams, reconcile in-flight tool operations by command ID/remote state, preserve pending human tasks, and resume only safe operations. Projection rebuild remains effect-free.
11. **Expose status/observability.** Add safe queue/turn/account/tool/decision/cost/resource DTOs and structured logs/metrics with message IDs and durations but no raw prompt/diff/credential bodies. Add diagnostic export with explicit redaction.
12. **Run standard and adversarial verification.** Execute Rust/workspace checks, deterministic scripted-model suites, real SQLite restart/redelivery/soak, multi-account failover, MCP approval/denial, prompt-injection/secret tests, and three-OS Chat/acceptance E2E with CLI/Desktop consumers.

## Data/Schemas

```text
orchestrator_agents {
  agent_id TEXT PRIMARY KEY, local_principal_id TEXT UNIQUE,
  provider_chain_json TEXT, config_version TEXT,
  active_provider_instance_id TEXT NULL, active_generation INTEGER,
  summary_from_seq INTEGER NULL, summary_to_seq INTEGER NULL,
  summary_blob_sha256 BLOB NULL, updated_at TEXT
}

orchestrator_messages {
  message_id TEXT PRIMARY KEY, channel_kind TEXT CHECK(user|workflow),
  conversation_id TEXT, workflow_id TEXT NULL, acceptance_id TEXT NULL,
  correlation_id TEXT, causation_id TEXT NULL, seq INTEGER,
  payload_sha256 BLOB, payload_json TEXT NULL, payload_blob_sha256 BLOB NULL,
  delivery_state TEXT, processing_state TEXT, created_at TEXT, processed_at TEXT NULL
}

orchestrator_tool_calls {
  tool_call_id TEXT PRIMARY KEY, message_id TEXT, operation_id TEXT UNIQUE,
  tool_key TEXT, action_key TEXT NULL, generation INTEGER,
  arguments_sha256 BLOB, state TEXT CHECK(proposed|awaiting_approval|in_flight|unknown|committed|denied|failed),
  command_id TEXT NULL, result_blob_sha256 BLOB NULL,
  error_code TEXT NULL, started_at TEXT, completed_at TEXT NULL
}

orchestrator_acceptance_inbox {
  acceptance_id TEXT PRIMARY KEY, message_id TEXT UNIQUE,
  run_id TEXT, subject_document_id TEXT, policy_generation TEXT,
  route TEXT CHECK(undecided|orchestrator|human),
  task_id TEXT NULL, resolution_receipt TEXT NULL, updated_at TEXT
}
```

Chat history is a projection of `CHAT.*`; original source events are not replaced by summaries. Tool arguments/results use bounded blobs with secret redaction and safe hashes. Native provider thread references are opaque and per-instance.

## Events

- `CHAT.MESSAGE.RECEIVED|QUEUED|STEERING_APPLIED|RESPONDED|FAILED` — conversation/message/correlation, attachments by hash and command receipts.
- `ORCHESTRATOR.ACTOR.STARTED|RECOVERED|STOPPED`, `ORCHESTRATOR.TURN.STARTED|COMPLETED|FAILED` — actor/provider generation and source ranges.
- `ORCHESTRATOR.CHANNEL.MESSAGE_APPENDED|REDELIVERED|ACKNOWLEDGED` — channel kind/message/acceptance IDs and delivery state.
- `TOOL.CALL.PROPOSED|APPROVAL_REQUIRED|DENIED|STARTED|COMPLETED|FAILED|RECONCILED` — tool/action/operation/command ID and bounded outcome metadata.
- `ACCEPTANCE.ROUTED.SELF|HUMAN|FAILED`, existing `DECISION.*` and `DOCUMENT.ACCEPTANCE.*` — policy generation, actor kind and task/receipt.
- Existing `PROVIDER.*`, `CONTEXT_HANDOFF.*`, `WORKFLOW.*`, `DOCUMENT.*`, `COST.*` events remain canonical.

## TDD Test Plan

- **Mailbox ordering/dedupe** — user/workflow isolation, correlation/causation, sequence gaps, duplicate delivery, backpressure, cancellation, attachment bounds and replay/projection purity.
- **Resident recovery** — restart with idle/active provider, compacted summary, open chat and pending acceptance; identity/history/tasks survive and stale deltas are fenced.
- **Context golden tests** — citations/source ranges, current rules/dial/quota, all relevant lineage, pending gates retained after compaction, log/diff caps, cross-project exclusion and secret-canary absence.
- **Read-tool contract tests** — every native query's schema/scope/page/output/redaction/citation behavior, invalid IDs, large histories and unauthorized cross-project attempts.
- **Mutation-tool tests** — receipts, expected generations/revisions, policy denial, result reconciliation, duplicate retry, and source scans proving no direct lifecycle/stage/document/shell bypass.
- **Scripted Chat E2E** — inspect/start/queue/steer/pause/resume/stop/revise/decision flows; model claims without receipt are labeled uncommitted/failed and never shown as completed.
- **Acceptance routing matrix** — all document types, dial 70/100 and overrides, self/human eligible routes, AlwaysHuman floor, blocking Review, full lineage, one task per request and competing decision first-wins.
- **Provider failover** — multiple accounts per driver, session/weekly exhaustion, sustained errors, ContextHandoff source ranges/workspace checkpoint, native thread preservation/reset return and credential isolation.
- **MCP security** — unapproved server/tool, malicious schema/output, default human approval, approval receipt, denial, output cap, dynamic tool not auto-allowlisted and no secret args in events/logs.
- **Crash/uncertain tool matrix** — kill after model output/tool remote effect/before journal/response commit; reconcile by operation/command ID, no duplicate logical action and honest unknown result.
- **Soak/performance** — long conversations, many pending workflows, slow tools/providers and repeated restarts; bounded queues/memory, no deadlocked acceptance, 50 ms p95 committed-event-to-client streaming and standard three-OS checks.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — resident logical actor | Steps 1–2 | Restart/identity/history/provider-generation tests |
| 2 — distinct ordered channels | Steps 1, 3 | Mailbox/channel isolation and dedupe tests |
| 3 — bounded grounded context | Step 4 | Context/citation/compaction/secret golden tests |
| 4 — complete native read tools | Step 5 | Per-tool scope/schema/citation contract tests |
| 5 — governed mutations/MCP | Steps 6–7 | Policy/receipt/bypass/MCP security tests |
| 6 — fresh-policy acceptance routing | Step 9 | Dial/override/floor/lineage/task matrix |
| 7 — functional Chat front door | Steps 3, 6, 12 | Scripted end-to-end command/receipt tests |
| 8 — multi-account continuity/failover | Step 8 | ContextHandoff/native-thread/profile isolation tests |
| 9 — no duplicate decisions/effects | Steps 2, 9–10 | Crash/redelivery/reconciliation/race matrix |
| 10 — security/observability/soak | Steps 11–12 | Adversarial, resource, latency and three-OS suites |

## Risks & Mitigations

- **The model claims an action that was not committed.** Mitigation: response composer attaches actual receipts and differentiates requested/denied/unknown/committed; tests inject false model claims.
- **Remote MCP tools bypass static governance.** Mitigation: coarse AlwaysHuman default, typed gateway, explicit server config and audit; no automatic threshold reduction when a new tool appears.
- **Long-running context grows memory without bound.** Mitigation: cited compaction, structured injection of open decisions/blocking reviews, bounded logs/blobs and soak benchmarks.
- **Workflow content prompt-injects user authority.** Mitigation: separate channel labels, local-principal intent only from user channel, tool authorization independent of model instructions and adversarial tests.
- **Failover leaks account state.** Mitigation: D3 isolated profiles/environment, structured ContextHandoff without credentials/native cross-account handles, and canary isolation tests.
- **Retry duplicates an external effect.** Mitigation: stable operation/command IDs, uncertain state reconciliation and no generic shell/MCP bypass; crash matrix covers each effect type.
- **Resident actor becomes a second workflow executor.** Mitigation: tool surface only calls workflow commands; D4-3 owns stage execution and structural source tests forbid direct stage/document mutation.
