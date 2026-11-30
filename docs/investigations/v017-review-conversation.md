# Review conversation

Verified against main at c0ad9a3.

* Plan review writes the verdict, summary and issues to an immutable review in crates/tamma-workflows/src/lifecycle.rs:788. Its dock status event at line 434 carries the reviewer title and status. It carries no comments.
* The planner receives feedback at crates/tamma-workflows/src/lifecycle.rs:869. Its next document links the preceding review at line 578. The plan contract at packages/document-contracts/src/documents/bodies.ts:158 has no place for a per-comment response.
* Diff review produces a Review document in its own lifecycle stage at crates/tamma-workflows/src/engine.rs:157. Later rounds get distinct stage IDs at line 1009. The implementation saves the fix report at line 1505.
* The desktop event projection at apps/desktop/src/lib/stores/projection.ts:53 subscribes to sub-thread updates. The dock renders output lines at apps/desktop/src/lib/components/dock/SubThreadView.svelte:76. Its formatter at apps/desktop/src/lib/lawh/document-view.ts only recognizes a JSON object when it starts the message.
* The acceptance card at apps/desktop/src/lib/components/lawh/DecisionCard.svelte:154 renders the decision subject. The conversation at apps/desktop/src/lib/components/canvas/OrcRow.svelte has no review row.
