# Run recovery and worktree approvals

Investigated on main at c0ad9a3.

* crates/tamma-workflows/src/ports.rs:494 decodes the coding turn before the verification runner at engine.rs:1461 can run. Reuse the implementation turn context for a report-only follow-up, then record Git-observed paths and local verification if the response still cannot be decoded.
* crates/tamma-workflows/src/engine.rs:885 locates the checkout on failure. crates/tamma-git/src/worktrees.rs:377 archives sealed checkpoints only after integration. Failure cleanup needs a sealed snapshot and retained pins for diff paging.
* crates/tamma-workflows/src/engine.rs:1194 already selects a managed cwd. The diff review at engine.rs:987 supplies a revision but omits its base. Bind this stage to its implementation output and exercise both refs inside the review provider process.
* crates/tamma-providers/src/approvals.rs:14 gates reads on an exact dial value. Scope write permission to implementation turns because the same policy also handles regular project checkouts.
* crates/tamma-workflows/src/engine.rs:1581 builds a subject from request text. The accepted plan schema exposes task titles, with no top-level title. Use the first task title and retain the full brief in the commit body.
