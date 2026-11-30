# Desktop settings and daemon ownership

## Before (5fbb33b)

- Routing. ConfigStudio.svelte:104 sends the Studio document to daemon.svelte.ts:250 and daemon_link.rs:1010, which submits an event. Provider dispatch instead resolves registered orders and the signed-in fallback in tamma-providers/src/hub.rs:1977,2029. The existing dry-run RPC is named provider.routing.simulate (tammad/src/ipc/providers.rs:264).
- Dial. AutonomyDial.svelte:49 and WelcomeView.svelte:101 call daemon.svelte.ts:234 and daemon_link.rs:971. The workflow service reads its own persisted dial via tamma-workflows/src/policy.rs:137 and writes it at line 206. Thread governance reads that policy in tammad/src/ipc/threads.rs:38.
- Configuration. ConfigStudio.svelte:104 bypasses tamma-threads/src/catalog.rs:441, the validated layer writer. ConfigLayersPanel.svelte:27 already reads resolution and provenance. The assistant form calls daemon_link.rs:1023, which publishes an unhandled request.

## After

- Settings preview reads the selected task's canonical role in ConfigStudio.svelte:175,181. The host maps these operations in daemon_ops.rs:1478,1506. The daemon exposes the resolved order and dry run in tammad/src/ipc/providers.rs:263–265. ProviderHub::effective_chain (hub.rs:2033) uses the same signed-in fallback (hub.rs:1993) as dispatch. The read creates no saved orders.
- Apply starts at ConfigStudio.svelte:99. daemon.svelte.ts:468 translates model preferences and switching settings into a revision-checked routing write. daemon_ops.rs:1482 constructs the allowed policy fields. The daemon dispatches to ProviderHub::set_chain at providers.rs:264. hub.rs:1958 validates the complete set before saving any order. The preview reads the saved result by role.
- AutonomyDial.svelte:49 and WelcomeView.svelte:103 use daemon.svelte.ts:396. The host maps both dial operations at daemon_ops.rs:1469. workflows.rs:68–69 dispatches to the policy service, which commits to SQLite at policy.rs:208. The store displays the readback. Thread governance uses the policy in ipc/threads.rs:39 and the orchestrator reads it in orc.rs:408.
- daemon.svelte.ts:449 validates the catalog document and line-maps diagnostics to the editor. The write at line 472 uses config.set_local (daemon_ops.rs:1605, service.rs:286, catalog.rs:442). The catalog commits Studio preferences and catalog autonomy together. Resolution and provenance are read in daemon.svelte.ts:420. Provider settings, the governance DB and the catalog have separate commits. An error prevents the UI from reporting a completed Apply.
- The configuration assistant is hidden. Main's desktop composer did not yet call orc.chat at implementation time. Its unhandled command was removed from the host.
- daemon_ops.rs:2107 checks complete host-generated requests against the same wire inputs sent over a real temporary daemon socket by tammad/tests/providers.rs:768. Tests verify persistence, simulated selection and the orchestrator prompt (tests/workflows.rs:378). The thread governance test in ipc/threads.rs:125 reopens the persisted policy and checks actions on either side of the selected threshold.
