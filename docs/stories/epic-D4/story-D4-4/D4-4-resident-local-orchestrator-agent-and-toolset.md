# Story D4-4: Resident Local Orchestrator Agent & Toolset

Status: drafted

## User Story

As a **developer using Chat as the front door to autonomous work**,
I want a long-running local Orchestrator agent with persistent context, access to my configured multi-account subscriptions, and governed MCP/native tools over Git, events, documents, workflows, logs, quotas, and acceptance rules,
So that I can converse, initiate and steer work, and have acceptance/escalation decisions routed intelligently without losing context on restart or giving the model an ungoverned execution backdoor.

## Priority

P0 — The universal lifecycle always submits acceptance to the Orchestrator, and Chat/Task View depend on its routing. A stateless per-request agent or unsafe tool bridge would break both product behavior and governance.

## Scope

- Implement a daemon-resident Orchestrator actor/mailbox with durable conversations, workflow↔orchestrator channels, native provider thread continuity, and restart recovery.
- Implement bounded, cited context assembly and a versioned native/MCP tool bridge with policy, receipts, output limits, and audit.
- Implement Chat initiation/inspection/steering and AcceptanceRequest self-versus-human routing using fresh rules/dial.
- Integrate D3 orchestrator provider chains, multi-account isolation, quota failover, ContextHandoff, and cost accounting.

Out of scope: workflow phase execution (D4-3), autonomy evaluator/policy storage (D4-5), Desktop Chat rendering (D5-3), remote/mobile channels (D7), and unrestricted MCP server installation or arbitrary shell access.

## Acceptance Criteria

1. **The Orchestrator is logically resident.** `tammad` supervises one local-principal Orchestrator actor with durable configuration, mailbox, conversation/workflow channels, current provider run and checkpoint metadata. Provider processes may restart or remain idle, but logical identity and history survive daemon restart through DCB events/projections rather than relying on model memory.
2. **Chat and workflow channels are distinct and ordered.** User↔orchestrator Chat carries prompts, attachments, replies, steering and citations; workflow↔orchestrator carries AcceptanceRequest, escalation, guidance and decision messages. Both use typed envelopes, monotonic sequences, correlation/causation IDs, bounded payloads and delivery state; workflow messages cannot be spoofed as user intent or vice versa.
3. **Context is persistent, bounded, and grounded.** Each turn assembles relevant project/issue/workflow summaries, typed document lineage/Reviews, recent Chat, current acceptance rules/dial, quotas/costs and prior decisions with stable references. Large history is incrementally summarized/checkpointed with source event ranges; model prompts never include raw keychain secrets, unsanitized provider environments, or unbounded logs/diffs.
4. **Native read tools cover the platform.** Authorized tools can query projects/repos, Git status/log/diff/worktrees, DCB events/replay, documents/lineage, workflows/DAG/bookmarks, capped logs/test/CI evidence, Task View, provider/quota/cost state, and current acceptance/action policy. Results are typed, bounded, redacted, project-scoped and cite source IDs/sequences/revisions.
5. **Mutating tools are governed workflow commands.** Start/pause/resume/stop/steer, decision responses, account switches and external effects use command IDs, expected generations/revisions and the daemon Action Catalog. The Orchestrator decides/routes but does not execute workflow stages, edit documents outside the lifecycle, or bypass Git/PR/merge effects through generic shell/MCP calls. Unknown native tools fail closed; dynamic MCP invocation maps to the MCP governance family and defaults to human approval until granular trust/catalog support exists.
6. **Every AcceptanceRequest is routed by fresh policy.** The resident agent reads the subject/Review/full lineage, acceptance rules, per-document override, current dial `70–100`, action floors and provider/quota state through tools. It either records its own reasoned decision where policy permits or assigns a human Task View item for the local eligible principal. It never widens visibility, skips guardrails, or treats dial 100 as permission for AlwaysHuman actions.
7. **Chat is a functional front door.** A user can ask about visible work, initiate a catalog workflow, attach files/blob references, request revision, queue or steer a turn, pause/resume/stop, and resolve a pending decision conversationally. Every request calls the same canonical services as CLI/Desktop and emits `CHAT.*` events; a model prose claim without a committed command receipt is never presented as an effect completed.
8. **Multi-account continuity and failover work mid-run.** The Orchestrator uses its configured ordered provider chain and isolated `ProviderInstanceId` profiles. Quota exhaustion or sustained eligible errors trigger D3 ContextHandoff with delta summary/source ranges/workspace checkpoint while preserving each provider's native thread handle for reset. No account credential or profile data crosses instances.
9. **Restart and duplicate delivery do not duplicate decisions or effects.** Mailbox messages and tool calls have stable IDs and processing journals. Crash/timeout after model/tool output but before response commit is reconciled or safely retried under the same logical operation; stale provider generations are fenced, pending AcceptanceRequests are redelivered without duplicating Task View items, and first valid decision completion wins.
10. **Security, observability, and soak gates pass.** Tests cover prompt-injected tool requests, cross-project data attempts, secret canaries, MCP denial/approval, provider failover, daemon restart, backpressure and long conversations. Status exposes active account, queue depth, current turn, tool/decision receipts and resource usage; event-to-client streaming meets the local 50 ms p95 target after model/daemon output is committed.

## Dependencies

- **Prerequisite:** D2 event store/process supervision/leases/blobs; D3 multi-account provider chains/quotas/failover; D4-1/D4-2 documents/lifecycle/acceptance channel.
- **Policy partner:** D4-5 Action Catalog, dial resolver, Task View and decision receipts.
- **Consumers:** D4-3 workflows and D5-3 Chat/Timeline; D1 CLI uses the same commands.

## Estimated Effort

8–10 days

## Dev Notes

- “Resident” describes a durable daemon actor and native provider continuity, not a requirement to keep an idle model subprocess at high memory forever. The supervisor may lazily restart provider processes from checkpoints.
- Model-generated text is not authoritative state. Only daemon receipts/projections can substantiate claims about started workflows, approvals, account switches, or merges.
- Keep user and workflow channels separate even when they share transport code. Their authorization, retention, and prompt-context roles differ.
- MCP tool enumeration is remote/dynamic and not covered by static catalog drift checks. Retain the conservative AlwaysHuman default until per-server/per-tool cataloging exists.
- Context summaries must cite compacted source ranges so replay can distinguish original evidence from generated summaries and never silently drop pending decisions.
