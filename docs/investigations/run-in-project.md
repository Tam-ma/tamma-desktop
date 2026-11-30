# Workflow execution trace

## Before

- CLI dispatch in crates/tamma-cli/src/ops.rs:92–114 sent repo_path and dry_run. It exposed no test or lint argv.
- crates/tamma-workflows/src/engine.rs:500 stored the path. Stage context at line 951 dropped it, as did the hub agent request at crates/tamma-workflows/src/ports.rs:215.
- Both turn entry points reached crates/tamma-providers/src/hub.rs:2353, which built a context with cwd unset at line 1417. Claude selected its account profile at drivers/claude.rs:225.
- crates/tammad/src/daemon.rs:443–451 installed document and chat ports. The implementation and forge defaults in crates/tamma-workflows/src/service.rs:75 remained in place.
- crates/tamma-workflows/src/engine.rs:1077 required a test argv, line 1154 invoked the implementer, and line 1405 invoked the forge. Line 813 let dry runs execute document stages. Cancellation at line 684 only updated durable state.
