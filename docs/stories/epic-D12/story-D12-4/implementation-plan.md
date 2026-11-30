# D12-4 · Clarity before planning

P2 substitutes a typed ambiguity assessment for one generative produce turn when evidence is sufficient.

## Implementation on main at 82983f3

1. Follow the ambiguity stage at `crates/tamma-workflows/src/engine.rs:134` and its policy key at `crates/tamma-workflows/src/governance.rs:167` to `crates/tamma-workflows/src/lifecycle.rs:476` (step_produce). At its produce operation boundary, after replay lookup and before dispatching the agent, evaluate only AmbiguityAssessment. Use the issue request and short research summary. Batch the 0–4 Score and both gap Nouls.
2. In a new lifecycle/clarity.rs map score/4 into the document scale. Use calibrated action confidence separately from the document's ambiguity threshold. Map confident missing gaps to stable IDs and templated questions such as “What should happen after the change?” Contradictory signals, unrecognized gaps or insufficient evidence defer to existing production.
3. Return a normal body through the same op completion, document validation, acceptance and persistence path. Honor `crates/tamma-workflows/src/documents/semantic.rs:240` and reuse the existing clarify/escalate branch at `crates/tamma-workflows/src/lifecycle.rs:639`. Ensure the same op ID replays a completed body after restart.

## Acceptance and verification

- With Act and a clear issue, validate the normal ambiguity document, advance to planning and count one fewer analyst call. A missing expected behavior creates one plain question, then resumes on answer. Escalation stays governed.
- Compare held-out decisions and downstream outcomes against generative assessments using D12-2 gates. Exercise fractional score, opposite-direction Nouls, low confidence, oversize state and crash after op completion. Observe runs the generative assessment exactly once.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_4.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own lifecycle.rs only at step_produce/produce dispatch and new lifecycle/clarity.rs plus the P2 daemon test. D12-7 exclusively edits review portions of lifecycle.rs. Read engine.rs, schemas and governance. Depend on D12-1 injection and D12-2 calibrated evidence. Use the [shared contract](../CONTRACT.md) and [merge plan](../PARALLEL-PLAN.md).

## Risks

A shortcut that returns a bare boolean loses the document downstream planning consumes. Test document lineage and bookmarks across restart.
