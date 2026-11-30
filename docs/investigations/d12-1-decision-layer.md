# D12-1 decision layer investigation

- Transport: crates/tamma-connectors/src/http.rs:160 defines the synchronous port. http/https.rs:21 builds the rustls client, applies redirect policy and caps response reads. Add a single-attempt timeout method so a decision deadline also bounds socket I/O. Call this port on a blocking worker.
- Secrets: crates/tamma-connectors/src/vault.rs:71 defines SecretVault. Its production implementation at line 100 stores private files, so the Jev credential needs an OS-backed implementation behind this interface.
- Flags: apps/desktop/src-tauri/src/ipc.rs:102 parses both spellings and the environment. Share it with tammad and pass the selected flags to the spawned daemon.
- Redaction: crates/tamma-core/src/redact.rs:88 is the structured log scrubber.
- Ledger: crates/tammad/src/ipc/providers.rs exposes the daemon Store event sink. crates/tamma-providers/src/hub.rs:2752 emits turn usage, and line 2766 emits cost with the account, usage ID and USD amount.
