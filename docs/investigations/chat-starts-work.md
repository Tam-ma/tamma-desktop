# Starting project work from chat

## Before the change (aa96c0c)

- crates/tamma-workflows/src/orc.rs:405 builds the chat prompt from status and recent messages. The shipped definitions already have descriptions in engine.rs:119.
- orc.rs:542 calls the model once. The gateway executes its requests, then orc.rs:578 saves only the number of results in conversation history.
- orc.rs:212 restricts start parameters. The gateway needs a trusted project source for the folder and commands.
- apps/desktop/src/lib/components/canvas/Composer.svelte:88 waits for a reply before clearing the draft. stores/projection.ts:145 writes through a plain array on first insertion.
- crates/tamma-workflows/src/ports.rs:788 already uses an interactive provider turn. apps/desktop/src/lib/stores/daemon.svelte.ts:437 locates it for Stop but only reads its approval requests.

## After the change

- crates/tamma-workflows/src/orc.rs:433 builds the prompt from the shipped catalog and a project root resolved by crates/tammad/src/ipc/workflows.rs:114. The latest folder-bearing root thread supplies its title and canonical folder.
- crates/tamma-workflows/src/orc.rs:658 feeds each tool result into the following model step. Each user request gets four tool calls and one final response opportunity.
- crates/tamma-workflows/src/orc.rs:222 pins start arguments to the active project. A human decision or a proposed command creates a stored proposal. At line 577 the desktop approval rechecks policy and starts that exact proposal using an idempotent command.
- On this base the engine reads test argv from `test_command`. Confirmed lint argv is preserved in `input.lint_command` for the run. Executing lint and selecting the coding provider's working directory belong to the project execution change.
- apps/desktop/src/lib/stores/daemon.svelte.ts:394 echoes the request with a client command id. At line 438 the desktop reads incremental text and cancellation handles from the active provider turn. apps/desktop/src/lib/stores/projection.ts:300 folds tool events into activity rows, including approvals and run details.
