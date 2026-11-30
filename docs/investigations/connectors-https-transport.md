# Connector HTTPS transport

Investigation against main at 5fbb33b.

- crates/tamma-connectors/src/http.rs:143 defines the synchronous transport port. Its fallback at line 150 reports every request offline. Api::send at line 331 resolves authentication before dispatch and Budgets::observe at line 213 consumes response headers.
- crates/tamma-connectors/src/service/mod.rs:134 installs the fallback. crates/tammad/src/daemon.rs:159 selects this configuration and line 499 opens it on a blocking worker. crates/tammad/src/ipc/connectors.rs:97 dispatches connector calls on blocking workers too.
- Cargo.toml:63 already selects reqwest 0.12 with rustls and WebPKI roots. Cargo.lock:1871 pins 0.12.28. Reuse its blocking client and connection pool so the adapters retain their synchronous interface and existing proxy environment support.
- Keep injected transports and support an explicit offline daemon with TAMMA_CONNECTORS_OFFLINE=1. Bound connection time, request time, redirects, transient read retries and streamed body size. Only replay operations the adapter identifies as reads. Stop redirects across origins to protect both credentials and private request bodies.
- crates/tamma-connectors/src/service/linear.rs:264 returns partial sync outcomes in successful RPC replies. apps/desktop/src/lib/components/connectors/ConnectorsView.svelte:80 currently discards that reply. Display the outcome and preserve the existing host mapping at apps/desktop/src-tauri/src/daemon_ops.rs:1604.
- Exercise the real adapters through a loopback TLS listener with a test-only trust root. Keep live checks opt-in.

The desktop host also rejected repository selectors because its resource validator at apps/desktop/src-tauri/src/daemon_ops.rs:867 excluded slashes. The host now accepts repository path segments and passes the selector through to the existing sync RPC.

To probe an existing local binding, set TAMMA_SMOKE_CONNECTORS_DIR to the connector state directory and TAMMA_SMOKE_ACCOUNT_ID to the binding ID, then run `cargo test -p tamma-connectors --lib http::https::tests::live_account_identity -- --ignored --exact`. The probe uses the binding’s normal vault reference and updates its health.
