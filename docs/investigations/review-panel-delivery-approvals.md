# Workflow review and delivery investigation

Source locations refer to the v0.1.5 baseline (ddd120c).

* The workflow seals each implementation revision in crates/tamma-workflows/src/engine.rs:1470 and saves the checkpoint ID. The desktop reader in apps/desktop/src/lib/stores/projection.ts:794 indexes capture events. The independent workspace IPC path emits that event in crates/tammad/src/ipc/workspace.rs:391. The local forge returns its merge receipt in crates/tammad/src/workflow_forge.rs:107, while the workflow completion event at engine.rs:1650 omits the result.
* The provider receives a steer in crates/tamma-providers/src/turns.rs:566 and drops the acknowledgement receiver after 350 ms at line 639. The dock stores the initial result in apps/desktop/src/lib/components/dock/SubThreadView.svelte:24 and places it after the form at line 96. The conversation projects replies only for explicit reply events at projection.ts:436.
* The dock filters on stage status in apps/desktop/src/lib/stores/daemon.svelte.ts:87. Its live approval poll at line 454 already has the project and child IDs. The conversation filter in apps/desktop/src/lib/components/canvas/Approvals.svelte:7 selects only root prompts by default.
* SubThreadView.svelte:76 renders output verbatim, and line 94 reuses the textbox label on the submit control. The acceptance gate in crates/tamma-workflows/src/lifecycle.rs:1047 uses only the document revision even though engine.rs:944 assigns a separate stage ID to each diff review round.
* The repository discovery announcement at apps/desktop/src/lib/components/welcome/WelcomeView.svelte:53 counts worktrees before considering the registered projects displayed by the same view.
