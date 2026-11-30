# D12-5 · Model size within the configured route

P3 chooses a model size only when the user allows it for the role and existing admission accepts it.

## Implementation on main at 82983f3

1. Follow `crates/tamma-providers/src/hub.rs:2193` (select) and `crates/tamma-providers/src/hub.rs:2290` (run_turn_inner). Both use admission at `crates/tamma-providers/src/hub.rs:779`; adding a hint only to the select RPC misses actual turns. Evaluate complexity once per logical task at a safe boundary before taking the hub lock. Retain explicit model overrides.
2. Add hub/model_size.rs to resolve the Score into small/large using only a user-configured role/model pair. Read the pair through D12-1’s forthcoming role_model_pair(role) accessor for decisions.P3.role_models. If no opt-in or pair exists, retain the configured role model. Apply a model hint to the eligible entry; keep chain tier, reviewer exclusions, capabilities, quota/budget and manual switches intact. Recheck chain revision after evaluation.
3. Preserve default-chain resolution at `crates/tamma-providers/src/hub.rs:2104` and #47 company admission at `crates/tamma-providers/src/hub.rs:754`. Never signal exhaustion to enable model sizing. A different company may be selected only by ordinary chain eligibility. Emit selected model, role, evidence and actual routing result for D12-8's explanation.

## Acceptance and verification

- In real daemon turns, allowed easy and hard cases choose the configured small/large models. Explicit override, absent pair, insufficient evidence, unavailable model and Recommend keep the normal route. Verify the same constraints on select and execution.
- Configure two healthy same-company subscriptions and an eligible different-company fallback. Repeated small/large hints must never rotate the first two. Genuine exhaustion still follows the existing chain. Confirm the explanation names the model actually used.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_5.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own hub.rs admission/turn sections, new hub/model_size.rs and P3 daemon test. Read chains.rs and #47 policy. D12-1 owns engine port wiring and D12-8 owns settings; agree role model pair settings with D12-8 before exposing controls. D12-2 supplies size cutoffs. Do not edit settings, turns.rs or approval UI. Use the [shared contract](../CONTRACT.md) and [merge plan](../PARALLEL-PLAN.md).

## Risks

Selection and execution can occur separately. Bind cached evidence to task, role and chain revision and invalidate stale model choices.
