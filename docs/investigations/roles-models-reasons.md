# Workflow routing, model settings and failure reports

Investigated against aa96c0c.

- Workflow agents pass the role and a shared workflow ID to the hub at `crates/tamma-workflows/src/ports.rs:215`. The default chain at `crates/tamma-providers/src/hub.rs:2048` lists signed-in subscriptions in registry order. Selection at `hub.rs:779` retains the workflow's previous account when it occurs anywhere in the next chain. The review request at `crates/tamma-workflows/src/lifecycle.rs:658` carries the subject but omits its producer account.
- The installed Claude CLI documents model aliases and full names under `--model`. The direct driver already passes the selection at `crates/tamma-providers/src/drivers/claude.rs:936`, and usage takes the selected model at `crates/tamma-providers/src/hub.rs:2605`. Claude inherits the unsupported discovery response at `crates/tamma-providers/src/driver.rs:466`.
- Add model at `apps/desktop/src/lib/components/settings/providers/ProviderInstanceCard.svelte:441` writes presentation preferences. The daemon bridge already accepts model updates at `apps/desktop/src-tauri/src/daemon_ops.rs:1331`. Refresh replaces the entire account catalog at `crates/tamma-providers/src/hub.rs:3135`.
- Workflow failure at `crates/tamma-workflows/src/engine.rs:779` records a message on the run event but emits only a status on the agent event. Stage titles at line 358 include an internal issue identifier.
