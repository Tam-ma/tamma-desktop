# D12-7 · Review, failure and notification triage

P5–P7 share evaluation machinery but have separate modes, thresholds, deadlines and outcomes.

## Implementation on main at 82983f3

1. **P5.** At `crates/tamma-workflows/src/lifecycle.rs:675` (step_review), classify each bounded issue by stable issue ID against the subject revision. After a fix, ask addresses_comment only for tracked outstanding blockers against the new revision. Add lifecycle/review_triage.rs. Feed the resulting set to the review-round decision at `crates/tamma-workflows/src/engine.rs:1097`. Preserve the explicit reject, contradictory panel and missing-review handling in `crates/tamma-workflows/src/lifecycle.rs:339`. Leave author review requirements and human acceptance intact. Avoid a repeat round for confidently nit-only feedback after a valid review; low confidence uses the reviewer's verdict.
2. **P6.** In `crates/tamma-workflows/src/engine.rs:842` evaluate a classified failure before fail_workflow at `crates/tamma-workflows/src/engine.rs:884`. Only retry an eligible, replay-safe transient operation once. Atomically persist a retry marker by workflow, stage, generation and op before redispatch. On an ambiguous side effect reconcile through existing operation receipts first. Route needs-user to the existing bookmark/task pattern at `crates/tamma-workflows/src/engine.rs:1652`; stop retains the original stable failure code and sanitized reason. Keep cancellation, deterministic denials and existing exhausted retry budgets terminal.
3. **P7.** Match candidate classes at `apps/desktop/src-tauri/src/notifications.rs:7`; preserve hidden-window and live-sequence filters at `apps/desktop/src-tauri/src/notifications.rs:35`. Add a daemon notification-decision adapter keyed by original event ID. One concrete route is a local read RPC called by the shell for eligible live notices; wire its dispatch arm at `crates/tammad/src/ipc/router.rs:824` and register the method alongside events.replay at `crates/tamma-core/src/protocol.rs:36`. Return notify/quiet/baseline with bounded timeout. Reuse cached result on duplicate delivery. Evaluate in tammad, never in the OS renderer; on old daemons or errors apply notice(). Never consume DECISION.EVALUATED as a notification candidate. Keep required human attention and real failures visible in-product.

## Acceptance and verification

- Real-daemon review runs with only nits add zero redundant rounds; a remaining blocker triggers review. Missing/invalid reviews, reject, conflicting answers and stale subject revision retain the original escalation. Measure rounds and escaped blockers on held-out cases.
- Script transient then success, transient twice, auth/permanent error, uncertain effect and cancel. Restart after the retry marker. Assert at most one extra attempt, one resulting state transition, a usable task for needs-user and the original reason for terminal failures.
- Replay the same eligible event twice and verify one P7 evaluation. With a visible window, old sequence, unknown event or decision event, verify no OS dispatch. With host disconnected or fallback, retain the current notification. Test Recommend shows evidence without suppressing the notice.
- Toggle P5/P6/P7 separately in a mixed run. Observe must keep the actual reviewer verdict, failure behavior and notification decision for D12-2 comparison.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_7.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own review portions of lifecycle.rs, review/failure portions of engine.rs, lifecycle/review_triage.rs, daemon notification adapter, notifications.rs and P5–P7 tests. Reserve only the P7 method registration/dispatch arms in shared protocol/router files; integrate after D12-1 lands. D12-4 owns produce, D12-2 owns eval, D12-8 owns general settings. Use the [shared contract](../CONTRACT.md) and [merge plan](../PARALLEL-PLAN.md).

## Risks

A crash between a side effect and its acknowledgement can duplicate work. Only reissue when idempotency/reconciliation proves it safe. Do not suppress an explicit reviewer rejection based on a comment label.
