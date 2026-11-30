# D12-2 · Observe and measure

Collect paired predictions, current actions and eventual outcomes for each eligible P1–P7 occurrence. Operators need evidence before enabling an action.

## Implementation on main at 82983f3

1. Add `scripts/decisions/evaluate.py` and versioned `docs/stories/epic-D12/eval/v1/` with redacted cases, label definitions, split manifest, anonymization procedure and report. Each case identifies point, phase, question-schema version, minimal state, options, baseline action and adjudicated outcome. Extract summaries locally with explicit permission. Do not reconstruct state from an input hash.
2. Consume paged events using the semantics of `crates/tammad/src/ipc/router.rs:903` and the cursor loop at `crates/tamma-cli/src/model.rs:378`. Deduplicate event IDs and join by run, operation, generation and phase. Record missing labels and denominator counts, including abstentions, separately. Never pair by nearest timestamp. Point owners instrument the actual call sites in D12-3…7. D12-2 owns the label schema, join and cross-point coverage test.
3. In consenting Observe runs, point owners submit each batch once, run baseline once, and attach the actual decision and eventual result locally. Schedule shadow work off the critical path, bound concurrency and record dropped observations. Preserve real wall-clock latency including retries. Sample paired outcomes for approval overrides, clarification, retries, review rounds, failures and notifications.
4. Split by run/project before fitting thresholds. Sweep action-specific evidence cutoffs on the tuning partition and freeze them with model, schema and dataset revisions. On held-out cases permute Choice order repeatedly using recorded seeds and report action flips and first-position frequency. Keep unsupported actions observation-only.

## Acceptance and verification

- Version a curated redacted real-run sample. Include hard negatives, fallback and incomplete runs. Keep synthetic transport fixtures visibly separate. Replay offline twice and assert identical report counts.
- Report per point sample size, coverage, agreement, confusion counts, p50/p95 latency and cost (sum input tokens × 0.042 / 1,000,000). Group costs and turn savings by run. Distinguish measured vendor latency from fixture timing.
- For P1/P2 require ≥90% held-out agreement and no worse failed-run rate or review rounds before Act. Gate rollout on vendor p95 <1 s, fallback within 1.5 s, cost <$0.01/run and combined ≥3 fewer generative turns on paired issue-to-PR demos. Record insufficient evidence as pending.
- In a real-daemon fixture drive scenarios covering P1–P7, including a failure and an approval. Compare domain results and provider turn counts against Off. Assert one correlated event per eligible batch and zero calls with no consent. Enable this full coverage test once all hooks land.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_2.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own the eval directory, script, its unit tests and the cross-point daemon test. Depend on D12-1 for emission and on each hook for complete live coverage. Do not patch runtime call sites, transport fixtures or UI. Use the [shared contract](https://github.com/Tam-ma/tamma-desktop/blob/docs/d12-implementation-plans/docs/stories/epic-D12/CONTRACT.md) and [merge plan](https://github.com/Tam-ma/tamma-desktop/blob/docs/d12-implementation-plans/docs/stories/epic-D12/PARALLEL-PLAN.md).

## Risks

Agreement can reward a bad baseline. Report outcome quality and manual labels alongside agreement. Prevent leakage between tuning and validation, and count unmatched joins.

## Implementation investigation

Main is still at 82983f3. The daemon serializes replay cursors as decimal strings. D12-1 supplies DecisionPoint.correlation_id and preserves it in the stored envelope. Each batch needs a unique operation UUID in a local case index identifying its run, generation, point and phase. Reject ambiguous identities. No additional engine field is needed.

The checked-in v0.1.5 real-tools summary contains baseline observations only. Keep unknown outcomes and missing evaluations visible. Vendor calibration, order-permutation captures and paired Off/Observe/Act runs require consented measurements. All-point runtime comparisons depend on the point-owner hooks. Keep replay transport coverage executable independently.

The final D12-1 policy uses daemon-wide layered catalog settings through config.resolve/config.set_local. Following the integration owner's instruction, add a narrowly scoped tamma export-decisions command for permission-cleared local operations. Publish no private run logs. The initial corpus uses only the two already-published historical observations.
