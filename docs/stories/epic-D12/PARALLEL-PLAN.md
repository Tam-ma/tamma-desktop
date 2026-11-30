# Parallel implementation and integration

Base anchors refer to main at `82983f3e8b7ec88da96c36d60a58b9d882081ff9`. The [contract](CONTRACT.md) pins the D12-1 Rust surface separately. Each row owns its point definitions, local action mapping and uniquely named daemon integration test. Each owner implements Observe at their call site before enabling behavior changes. D12-2 owns how those observations are compared across runs.

| Story | Write ownership | Read or consume |
|---|---|---|
| D12-1 | tamma-decide, its transport fixtures, manifests/lockfile, service construction and injected ports, effective point configuration, daemon flag/consent enforcement and key RPC, ledger/Usage integration | Existing transport, vault, flag parser, redactor |
| [D12-2](story-D12-2/implementation-plan.md) | scripts/decisions, eval/v1 dataset/report, cross-point daemon scenarios | Evaluation events, operation labels, paged replay |
| [D12-3](story-D12-3/implementation-plan.md) | orc.rs and orc/intent.rs | Workflow definition catalog, policy, existing tool loop |
| [D12-4](story-D12-4/implementation-plan.md) | lifecycle.rs produce dispatch and lifecycle/clarity.rs | Engine catalog, governance, ambiguity schema and clarification routing |
| [D12-5](story-D12-5/implementation-plan.md) | hub.rs admission and real-turn paths, hub/model_size.rs | Role chains, model config, #47 eligibility |
| [D12-6](story-D12-6/implementation-plan.md) | approvals.rs, turns.rs approval paths, ApprovalCard.svelte | Deterministic classifier, existing approval slots and dial |
| [D12-7](story-D12-7/implementation-plan.md) | lifecycle.rs review only, lifecycle/review_triage.rs, engine.rs review/failure, daemon P7 method, notifications.rs | D12-4 produce path, existing review verdicts, bookmarks, live events |
| [D12-8](story-D12-8/implementation-plan.md) | daemon settings read/update RPCs and persistence, settings/pages.ts, SettingsView, FastDecisionsPanel, explanation display and guide | Daemon consent/key/point config, ledger and actual outcomes |

Each story owns `crates/tammad/tests/d12_N.rs` with N replaced by its number. Keep test fixtures next to the owning scenario. Run the golden path as a consumer. Avoid unrelated formatting or reorganizing shared imports. Put narrow helper modules under their parent module to avoid competing edits to crate roots. D12-8 owns only settings-related dispatch/registration arms; D12-7 owns only notification-related arms. D12-1 centralizes dependency edges, service constructor fields and defaults. D12-7's new P7 registration in protocol/router is additive and should be rebased after D12-1's RPC wiring. D12-1 and D12-5 coordinate any ProviderHub field/constructor additions separately from admission changes.

## Merge and activation order

1. Land docs and D12-1. Before downstream runtime merges, compile a tiny fixture against the pinned API; verify a scripted response, governed dispatch, one correlated ledger event and zero outbound traffic with gates closed. Verify the configure hook and daemon test-injection field from the D12-1 follow-up.
2. Develop all seven stories concurrently. Merge D12-2's offline harness, cases, join format and initial report first. Point integration coverage matures as each producer lands; its acceptance requires a final all-point run. D12-8 can build against fixtures immediately.
3. Integrate P1 and P2 independently, then P3, P5–P7, and P4 per the epic. Rebase P5–P7 after P2, preserving produce and review changes in lifecycle.rs. Run both suites after rebase. Merge settings when the daemon config/consent RPC and event schema pass its round-trip tests.
4. Run all story daemon suites and the existing golden path together. Capture paired demo runs and publish the D12-2 report. Keep defaults off. Roll out Observe with consent first, then Recommend and calibrated Act per action. Lack of held-out evidence blocks Act for that action only. P4's exhaustive tighten-only property is a separate gate.

## Integration dependencies

Parallel drafting and isolated tests can start at the pinned API. D12-1 provides injected ports and the operation correlation ID. Each point owner must use the same UUID on its evaluation and local outcome. D12-8 writes the nested settings object that the D12-1 configure hook consumes. A real-run redacted corpus and consented vendor measurements are needed to qualify behavior changes. Neither a successful fake transport run nor a synthetic data set supplies rollout evidence.
