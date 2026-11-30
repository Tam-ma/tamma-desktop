# Desktop quit and background work

Evidence on the starting revision:

- Desktop shell.rs:32 builds the tray. Lines 71 and 101 take different quit paths from the tray and macOS application menu. Lines 184–203 detach on close and suppress last-window exit.
- Desktop ipc.rs:69 and 291 and CommandPalette.svelte:57–58 expose the old split between exiting the window and stopping the service.
- Desktop daemon_link.rs:207–231 discards the spawned child handle. Lines 314–331 dial first, then spawn on failure. Daemon lock.rs:68–98 ensures a single service per state root and publishes attach metadata.
- Daemon router.rs:446 acknowledges shutdown and cancels the drain token. Daemon daemon.rs:9–11 describes the ordering of drain, unlink and lock release.
- Threads service.rs:305 selects running thread_attempts. Workflows engine.rs:586–600 lists workflows by status but caps the list. Count running records directly to avoid truncation and stale window projections.
- Desktop daemon_link.rs:526–618 already forwards live updates with a sequence cursor. Threads tree.rs:244 and 1512 emit state changes and completed turns with thread identifiers.

## Implementation plan

Route menu, shortcut and window requests through one ownership-aware quit decision. Persist the identity of the exact spawned service instance in the private state root and compare it with the live connection after relaunch. Keep a child handle for bounded fallback. Hide the window and retain the four-action tray when the user chooses background operation. Use the existing native tray process and its subscription for system notifications while hidden. A click can focus the window and navigate through the existing thread-selection action without launching another process.
