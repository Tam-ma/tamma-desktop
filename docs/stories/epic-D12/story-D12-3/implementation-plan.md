# D12-3 · Chat intent and flow selection

P1 should save a catalog-discovery turn on an issue-to-PR chat while preserving the proposal, approval and transcript.

## Implementation on main at 82983f3

1. In `crates/tamma-workflows/src/orc.rs:765` (orc_project_chat, #55), evaluate after duplicate receipt and identity checks, before the first provider reply. Compare intent with the first useful tool/reply in Observe. Register Choice over answer/work/settings. For work, run a second Choice over IDs from `crates/tamma-workflows/src/engine.rs:119` within the same time budget. Revalidate the selected ID against the current catalog.
2. Main already names the default flow in the prompt at `crates/tamma-workflows/src/orc.rs:510` and enumerates definitions at `crates/tamma-workflows/src/orc.rs:528`. Measure actual baseline reply counts on the paired demo. In Recommend add the suggestion only as context. In Act seed the chat prompt with the selected definition and required inputs so the coding tool can propose the existing workflow.start directly. Keep question answering, settings changes, argument generation and streamed replies in the existing loop. For empty/oversized catalogs, ambiguous intent or missing flow evidence, run the original prompt.
3. Preserve `crates/tamma-workflows/src/orc.rs:636` (orc_tool) and `crates/tamma-workflows/src/orc.rs:737` (orc_approve_start) as the governance boundaries. workflow.list lists runs; use the definition catalog as the classification vocabulary. Never synthesize a shell command or a workflow start from an option label.

## Acceptance and verification

- Script the baseline chat to request catalog discovery, then propose work; with a confident flow provide the same proposal in one fewer provider reply. Count actual chat calls and compare definition, arguments and approval state. A flow absent from the catalog or a low second-stage score takes the baseline loop.
- Repeat a command ID, ask a question, request settings, and supply a hostile request to skip approval. Assert no duplicate evaluation/proposal, no unintended start or settings mutation, and matching Observe transcript. Test an already-direct baseline separately without claiming a saved turn.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_3.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own orc.rs, optional adjacent orc/intent.rs and the P1 daemon test. Read catalog and governance. D12-2 supplies thresholds and paired cases. Leave engine.rs, approval classifier and shared chat ports to their owners. Use the [shared contract](../CONTRACT.md) and [merge plan](../PARALLEL-PLAN.md).

## Risks

The catalog can change between prediction and proposal. Resolve by stable ID on dispatch. Check evidence for both decisions.
