# Fewer decisions and clean local merges

Source locations below refer to the v0.1.5 baseline, ddd120c6.

* The live provider registry parks every tool request before publishing it and waits for an operator (crates/tamma-providers/src/turns.rs:316,333). Scope automatic decisions to the daemon-selected directory and confirmed verification commands.
* The engine gates push and pull request creation before asking the forge whether it can publish (crates/tamma-workflows/src/engine.rs:1572). Determine local-only skips before creating tasks and persist their results. The task summary currently exposes the catalog threshold (engine.rs:1179).
* The engine selects the checkpoint commit as the review subject (engine.rs:1477). Create one squash commit from that exact tree with the pinned base as parent before review. This preserves fast-forward integration and ensures review, push and merge name the same object.
* Local merge returns immediately after fast-forward (crates/tammad/src/workflow_forge.rs:103). The existing safe removal path checks for dirty files and preserves advanced branches (crates/tamma-git/src/worktrees.rs:240,275). Clean only the reviewed managed branch after integration.
* Composer provides a natural-language tool list while the start validator rejects unknown arguments (crates/tamma-workflows/src/orc.rs:231,489). Normalize natural request and project aliases while keeping project selection and approval routing daemon-owned.
