# Implementation Plan — Story D1-4: CLI Inbox, Dial, Accounts, Cost & Pair Commands

## Scope & Deliverable

Deliver the six extended CLI command families, their TUI adapters, stable human/JSON renderers, and daemon application-service bindings for decisions, autonomy, providers/quotas, cost/budgets, pairing, and replay. The CLI remains a presentation layer: policy evaluation, quota rotation, cryptographic pairing, and replay queries execute in canonical daemon services with receipts and audit events.

## Pre-Reading

- `docs/stories/epic-D1/story-D1-4/D1-4-cli-inbox-dial-accounts-cost-and-pair-commands.md` — command acceptance criteria.
- `docs/design/CLI-MODE-AND-HANDOFF-DESIGN.md` — command flags, slash commands, output and exit contracts.
- D1-2 command dispatcher and D1-1 receipt/cursor machinery.
- Epic D3 provider-instance, usage-window, ContextHandoff, cost and budget contracts.
- D4-1 document keys and D4-5 autonomy, Action Catalog, Task View, and first-completion-wins semantics.
- D5-2 Workflow Inbox state-pill definitions and D7 pairing/device security contracts.
- Epic D2 DCB query/replay pagination and blob-reference rules.

## Design Decisions

- **D1 — Commands call application services, not raw tables.** `InboxService`, `AutonomyService`, `AccountService`, `CostService`, `PairingService`, and `ReplayService` expose DTOs shared with Desktop. Formatters never derive policy or aggregate quotas independently.
- **D2 — One result schema per command family, with explicit availability.** Optional quota/cost/relay fields carry `status: available | stale | unavailable | unsupported` and `observedAt`; absent telemetry is not rendered as zero.
- **D3 — Decision responses name an immutable revision.** `accept/revise/reject/escalate` require decision ID and expected revision. Feedback/reason is sent over IPC, not placed in event tags or command-line output after submission.
- **D4 — Account switching is a governed orchestration request.** Explicit switch selects an eligible instance and invokes the same checkpoint/ContextHandoff path as automatic failover. It does not kill provider processes or erase native thread IDs.
- **D5 — Replay pins an upper cursor.** First request resolves `to` or current sequence into `upperSeq`; every page uses that bound. Live appends therefore cannot reorder/duplicate an export.
- **D6 — Pairing display is an explicit, short-lived secret-bearing action.** The QR payload is returned only to the requesting same-user session, never persisted in CLI audit payload or shell history by the application. Device private keys never leave the device; daemon private keys never enter the payload.
- **D7 — Decimal and time formats are canonical at the application boundary.** Money uses decimal strings/minor units and currency; quota percentages use bounded numeric values; timestamps are UTC ISO 8601 with local formatting only in human tables.

## Implementation Steps

1. **Define command DTOs and result envelopes.** Add versioned list/action/replay schemas, availability metadata, continuation cursors, error categories, and JSON snapshots. Bind them in `packages/contracts` and generate/validate TS types using the workspace's established contract toolchain.
2. **Implement inbox queries and actions.** Add pending/default and ten-state filters, project/issue/document/action fields, decision badges, and stable sorting. Implement revisioned accept/revise/reject/escalate with UUIDv7 receipts and conflict refresh. Wire `/inbox` selection back to workflow attach.
3. **Implement autonomy display/update.** Add global and 17-document-key parsing, override set/clear, effective provenance, and current action-floor summaries. Enforce integer `70–100`; keep AlwaysHuman as internal policy representation, not a user dial input. Wire `/dial` and live policy refresh.
4. **Implement account list/status/switch/reauth.** Render driver/instance/role/chain/quota/health metadata; request governed switch with ContextHandoff status; start secure re-auth and report pending/completed without credential values. Wire `/provider list|use|rotate` to the same service.
5. **Implement cost and budget commands.** Add period/workflow/provider filters, measured/estimated/unavailable aggregation, quota reset/cap display, decimal formatting, and budget show/set/scope operations with governance. Wire `/budget` and exit `10` for operations blocked by exhaustion.
6. **Implement pairing/device commands.** Add create/show/list/revoke flows, QR rendering library already selected by the workspace or a minimal approved encoder, fingerprint/four-character confirmation instructions, host approval wait, expiration, single use, and active-session revocation. Do not persist QR output in generic files/logs.
7. **Implement replay query/export.** Resolve workflow and range, pin `upperSeq`, stream bounded pages/events/blob descriptors, include imported provenance and document/decision transitions, and mark `replay: true`. Implement `/replay` as a read-only TUI subview with clean return to live snapshot.
8. **Build human and JSON formatters.** Implement width-aware tables, no-TTY/no-color behavior, stderr diagnostics, versioned JSON stdout, safe ID shortening with full IDs in JSON, and all relevant exit codes. Ensure feedback, prompts, and QR payloads are not accidentally pretty-printed after completion.
9. **Wire TUI facades and cross-surface refresh.** Reuse D1-2 registry, suspend active viewport subscriptions where needed, restore cursor after subviews, and update inbox badges/account/dial/cost from daemon deltas rather than client-side assumptions.
10. **Run built CLI E2E and degradation tests.** Execute every command against real daemon services and doubles, race decisions/switches/revocations across clients, replay while appending, inspect secret-free output, and verify standard workspace tests/typecheck/lint/build on all three operating systems.

## Data/Schemas

```text
ListEnvelope<T> {
  schemaVersion: 1, items: T[], nextCursor?: string,
  observedAt: string, staleAsOf?: string
}

InboxItem {
  workflowId, decisionId?, decisionRevision?, projectId, issueId?,
  title, statePill, documentType?, actionKey?, requestedAt,
  unreadCount, decisionCount, snoozedUntil?, pinned, settled, archived
}

ProviderAccountView {
  providerInstanceId, driverKind, displayName, accentColor,
  roles, chainPosition?, health, active,
  windows: [{ kind: session|weekly|monthly, status, usedPercent?, resetsAt?, observedAt }]
}

MoneyAmount { decimal: string, currency: "USD", basis: measured|estimated }
CostLine { scope, amount?: MoneyAmount, unavailableReason?, usage?, budget?, cap? }

ReplayPage {
  schemaVersion: 1, replay: true, workflowId, upperSeq,
  events: DomainEventView[], nextCursor?: string
}
```

Autonomy updates reference `documentTypeKey` and expected policy generation. Pairing creation returns an expiring display payload plus `pairingSessionId`; device list returns device ID, safe name, public-key fingerprint, approval/last-seen timestamps, and revoked timestamp only.

## Events

Use canonical families rather than CLI-specific duplicates:

- `DECISION.REQUESTED|RESOLVED|CONFLICTED|ESCALATED` and inbox projection changes.
- `ACTION.POLICY.UPDATED` / document acceptance-policy update events with old/new safe thresholds and provenance.
- `PROVIDER.INSTANCE.SWITCH_REQUESTED|SWITCHED|REAUTH_REQUIRED|REAUTH_COMPLETED`, quota probe status, and ContextHandoff events.
- `COST.BUDGET.UPDATED|EXHAUSTED` and measured usage events; no secret provider response bodies.
- `PAIRING.SESSION.CREATED|EXPIRED|APPROVED|FAILED`, `DEVICE.APPROVED|REVOKED`; never QR token/private key material.
- `REPLAY.REQUESTED|PAGE_SERVED|COMPLETED` with range/count/duration, no tool execution events.
- `CLI.COMMAND.COMPLETED|FAILED` for duration/exit category.

## TDD Test Plan

- **Parser/formatter golden tests** — all six families/subactions, flags, widths/no-TTY, stable JSON, stderr separation, shortened IDs, and documented exit codes.
- **Inbox contract tests** — all ten state filters, sorting/badges, four decision actions, exact revision, duplicate command receipt, competing client conflict, and TUI/Desktop logical equivalence.
- **Dial tests** — boundaries `70/100`, `69/101/non-integer`, all 17 keys, override clear/show/provenance, fresh-read behavior, and AlwaysHuman/always-escalate non-bypass at 100.
- **Accounts tests** — multiple accounts per driver, unknown/ambiguous IDs, active chain rendering, unavailable/stale quota windows, ContextHandoff switch continuity, re-auth cancellation/retry, and canary secret non-leakage.
- **Cost tests** — decimal rounding/aggregation, mixed measured/estimated/unknown lines, period filters, reset/cap display, policy-gated budget update, and exhaustion exit `10`.
- **Pairing tests** — QR only on explicit request, five-minute expiry, single use, wrong four-character confirmation, explicit host approval, revocation closing sessions, expired/replayed payload, offline relay, and no token/private key logs.
- **Replay tests** — empty/single/multiple pages, sequence/time ranges, pinned upper bound under live appends, imported original sequence, invalid workflow/range, blob bounds, read-only store/provider spies, and `replay: true` JSON.
- **Mutation fault injection** — drop response after commit for every action; retry returns original result without duplicate decision/switch/budget/policy/pairing effects.
- **TUI facade tests** — `/inbox`, `/dial`, `/budget`, `/provider`, `/replay` parser parity, cursor restoration, and no fake success when service is unavailable.
- **Cross-platform E2E** — packaged binary against real daemon for core happy paths and dependency-degraded errors, including Unicode/wide terminal and Windows output encoding.

## DoD

| AC | Satisfied by | Verified by |
|---|---|---|
| 1 — shared inbox/actions | Step 2 | Filter/action/race and cross-surface contract tests |
| 2 — safe dial management | Step 3 | Boundary/17-key/floor tests |
| 3 — secret-free account operations | Step 4 | Multi-account/switch/re-auth/quota tests |
| 4 — truthful cost/budget | Step 5 | Decimal/availability/exhaustion tests |
| 5 — secure pairing/revocation | Step 6 | Expiry/replay/approval/revocation and leak tests |
| 6 — bounded read-only replay | Step 7 | Pagination/concurrent-append/no-effect tests |
| 7 — stable output | Steps 1, 8 | Human/JSON golden and exit-code matrix |
| 8 — idempotent governed mutations | Steps 2–6 | Fault-injected receipt and policy tests |
| 9 — TUI/standalone/Desktop agreement | Step 9 | Facade parity and logical-state comparisons |
| 10 — explicit degradation | Steps 2–10 | Unavailable/offline/not-found/denied E2E matrix |

## Risks & Mitigations

- **CLI develops subtly different decision or policy semantics.** Mitigation: shared application services/DTOs and cross-surface contract tests, not independent CLI business logic.
- **Quota or price absence is displayed as zero.** Mitigation: explicit availability/observation metadata and unknown-value test cases.
- **Account switch disrupts native thread continuity.** Mitigation: invoke D3 ContextHandoff/failover service and retain per-instance thread handles; assert continuity in integration tests.
- **Pairing payload leaks through terminal capture or audit.** Mitigation: display only on explicit request, exclude from generic result logging, use short expiry/single use, and scan canary payloads across artifacts.
- **Replay export grows unbounded or changes under pagination.** Mitigation: pinned upper sequence, bounded pages/blob descriptors, streaming output, and concurrent-append tests.
- **Command-line feedback is exposed in shell history.** Mitigation: support secure stdin/editor input for sensitive long text, avoid echoing submitted content, and document that pairing secrets are never accepted as arguments.
