# D12-6 · Approval hints that can only tighten

P4 can suggest why a command needs review and promote a deterministic run to an interactive request.

## Implementation on main at 82983f3

1. Keep the #63 classifier at `crates/tamma-providers/src/approvals.rs:13` authoritative. Compute the ordinary outcome first (including noninteractive deny), then use minimal tool name and redacted argument summary for one Choice. In Act a baseline run becomes ask only if either P(ask) or P(refuse) meets its calibrated threshold. Baseline ask stays ask; baseline refuse stays refuse. A model refusal cannot independently deny a call.
2. Both `crates/tamma-providers/src/turns.rs:328` (event announcement) and `crates/tamma-providers/src/turns.rs:347` (handler) currently consult allows. Cache a single effective result per turn/request ID across both paths. Register the interactive response slot before publishing the card. Enforce timeout/cancel via existing handler; never auto-run a tightened call if interaction is unavailable.
3. Add a local optional structured hint to the existing approval event, and render its three probabilities and short explanation at `apps/desktop/src/lib/components/canvas/ApprovalCard.svelte:8`. Show only in Recommend/Act when a card already needs a decision. Preserve existing approve/deny controls and absence-compatible decoding.

## Acceptance and verification

- Property-test all baseline outcomes, modes and generated probability vectors/thresholds, including ties and exact cutoffs. Only Act may change enforcement, only run → ask. Include secrets, network, destructive git and outside-worktree fixtures. A missing or malformed prediction returns baseline.
- Real-daemon provider turn: a permitted read tightened to ask blocks pending response; race an immediate answer against announcement and assert one prompt/evaluation. Deterministic ask plus confident run still waits; disabled interaction and timeout fail closed. Component test the visible percentages and copy guard.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_6.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own approvals.rs, turns.rs approval paths, ApprovalCard.svelte and P4-specific tests. Read driver.rs and D12-1 event adapters; coordinate any shared event additions with the adapter owner. D12-8 owns general explanations outside the card. Do not edit routing. Use the [shared contract](https://github.com/Tam-ma/tamma-desktop/blob/85814fbfeb6cfdf26992becca5f9345bba414b45/docs/stories/epic-D12/CONTRACT.md) and [merge plan](https://github.com/Tam-ma/tamma-desktop/blob/85814fbfeb6cfdf26992becca5f9345bba414b45/docs/stories/epic-D12/PARALLEL-PLAN.md).

## Risks

The two policy checks can disagree if evaluated independently. Exercise both event-first and handler-first order, repeated IDs, cancellation and missing slots.

P4 governs requests that reach the live turn approval handler. Each provider continues to enforce its tool allowlist and any explicit session permission the user already granted. A hint carries no permission. The existing approval controls handle the user's answer.
