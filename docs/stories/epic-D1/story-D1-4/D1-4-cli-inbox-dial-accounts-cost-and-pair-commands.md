# Story D1-4: CLI Inbox, Dial, Accounts, Cost & Pair Commands

Status: drafted

## User Story

As a **terminal-first power user managing autonomous work and multiple subscriptions**,
I want native `tamma inbox`, `dial`, `accounts`, `cost`, `pair`, and `replay` commands,
So that I can handle decisions, tune autonomy, rotate/re-authenticate accounts, inspect budgets, pair mobile devices, and investigate history without opening Desktop or creating a separate CLI-only control plane.

## Priority

P1 — These commands complete the extended local CLI after core parity. They are primary terminal workflows, but each builds on canonical services from provider, governance, scheduler, and mobile epics.

## Scope

- Implement human-table and versioned JSON forms of the six command families and their `/inbox`, `/dial`, `/budget`, `/provider`, and `/replay` TUI bindings.
- Expose the shared Task View decision semantics and Workflow Inbox filtering, not a reduced CLI-only inbox.
- Expose global/per-document autonomy and effective Action Catalog governance without allowing floor bypass.
- Surface provider instances, quota windows, account switching/failover, measured/estimated cost, and budget controls.
- Initiate/revoke secure mobile pairing and inspect approved device metadata.
- Provide read-only DCB replay with bounded pagination and JSON export.

Out of scope: provider driver implementation (D3), Task View/orchestrator internals (D4-4/D4-5), relay/mobile cryptography implementation (D7), and graphical time-travel/diff views (D5).

## Acceptance Criteria

1. **`tamma inbox` is the shared decision inbox.** Default output lists pending decisions with decision/workflow IDs, project/issue, document or action, age, state, and decision badge. Filters cover the ten Desktop inbox state pills and pending-only views; `accept`, `revise <feedback>`, `reject <feedback>`, and `escalate <reason>` resolve the exact revision through daemon receipts. A competing surface's earlier resolution returns exit `7` and refreshed state.
2. **`tamma dial` manages effective policy safely.** `tamma dial 70` through `100` updates the global integer; `--document-type` accepts each of the 17 canonical keys and manages per-type overrides; `--show` displays global value, overrides, source, and relevant action floors. Out-of-range/non-integer/unknown keys exit `2`, and setting `100` never lowers an always-escalate/AlwaysHuman floor.
3. **`tamma accounts` exposes multi-account state without secrets.** `list`/`status` show driver kind, instance ID, display name/accent, role bindings, active/health state, session/weekly/monthly usage where known, reset times, and failover order. `switch` uses the ordered chain/ContextHandoff path without deleting native provider thread continuity; `reauth` launches a secure per-instance flow. Output never contains tokens, raw profile paths with sensitive names, or ambient environment values.
4. **`tamma cost` and budget controls are truthful.** Period and workflow/provider filters return measured API cost, known subscription usage, estimates clearly labeled as estimates, unknown prices as unavailable, totals, reset windows, and configured caps. Values use decimal-safe serialization. Budget changes require daemon policy and are immediately visible to other surfaces; exhausted budget/quota maps to exit `10` when it prevents requested work.
5. **`tamma pair` follows the secure host-approval flow.** Pairing creates a five-minute, single-use payload containing the daemon fingerprint and displays QR plus the four-character confirmation process. It requires explicit host approval, lists non-secret device metadata, supports revocation that immediately invalidates active remote sessions, and never logs the pairing token/private keys. Expired/replayed/revoked attempts fail with a typed result.
6. **`tamma replay` is complete and read-only.** Given a workflow ID and optional sequence/time range, it returns ordered DCB events with target sequence, original/imported occurrence metadata, tags, documents/decisions/transitions, and bounded continuation cursor. It can export versioned JSON but never invokes providers/tools, changes projections, resolves decisions, or resumes workflows; replay output is explicitly marked `replay: true`.
7. **Human and machine output are stable.** Every command supports documented `--json` behavior for non-interactive use, writes diagnostics to stderr, avoids ANSI when not attached to a TTY, and uses design-doc exit codes. List schemas include `schemaVersion`, continuation cursor, and honest `staleAsOf`/availability metadata where data is cached.
8. **All mutations are authorized and idempotent.** Inbox decisions, dial/budget changes, account switches, pairing creation/revocation, and device actions carry UUIDv7 command IDs, are executed only by `tammad`, emit canonical audit events, and return original receipts on transport retry. CLI flags cannot bypass Action Catalog policy or pairing host approval.
9. **TUI and standalone commands agree.** `/inbox`, `/dial`, `/budget`, `/provider`, and `/replay` call the same application services as their standalone counterparts; switching between TUI subview and normal session refreshes the correct cursor. Desktop/CLI queries against the same daemon return equivalent logical state.
10. **Built CLI integration covers degraded dependencies.** Missing pairing support, unavailable quota/cost probes, unknown workflow/account/decision, offline relay, and policy denial produce explicit nonzero results or visible unavailable fields rather than invented values or successful no-ops.

## Dependencies

- **Prerequisite:** D1-1 client/bootstrap and D1-2 output/slash dispatcher.
- **Prerequisite:** D3 multi-account quotas, failover, cost/budget monitor; D4-5 autonomy/action governance/Task View.
- **Prerequisite for pairing:** D7 cryptographic pairing and device registry; D1-4 exposes rather than reimplements it.
- **Prerequisite:** D2 replay/event query and D4-1 document lineage projections.

## Estimated Effort

5–7 days

## Dev Notes

- Build one command application service per family and keep output formatting separate. Desktop, TUI, and standalone CLI should not each implement decision or account semantics.
- Usage percentages and reset timestamps are point-in-time observations, not guarantees. Always carry probe status and observation time.
- Monetary values must not accumulate in binary floating point in aggregation code; use the daemon's decimal/minor-unit representation and serialize as strings in JSON where required.
- QR output is intentionally sensitive while valid: display only when explicitly requested, avoid persisting it, and redact it from generic diagnostics.
- Replay pagination should be stable under concurrent live appends by pinning an upper bound sequence for each export/query session.
