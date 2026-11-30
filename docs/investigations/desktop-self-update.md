# Manual desktop updates

Evidence from the main branch before implementation:

- apps/desktop/src-tauri/tauri.conf.json:4 pins the installed version. tauri.release.conf.json:3 adds the executable staged by .github/workflows/release.yml:162. The build and installer staging steps at lines 179 and 200 feed the merged publish directory at line 253.
- apps/desktop/src-tauri/src/daemon_link.rs:161 searches beside the executable first. Line 229 discards the child handle. Line 313 attempts an attachment before spawning, so a connection alone cannot establish ownership. Line 908 requests graceful shutdown and returns on acknowledgement, before process exit.
- apps/desktop/src/lib/components/settings/SettingsView.svelte:34 defines general settings and line 130 renders About. CommandPalette.svelte:26 builds the searchable actions. apps/desktop/src/lib/app-effects.ts:32 routes native actions. apps/desktop/src-tauri/src/shell.rs:46 assembles the tray, line 64 dispatches actions and line 94 builds the macOS application menu.
- T3 Code's apps/desktop/src/updates/updateMachine.ts:18 tracks availability, download progress and retry state independently of view lifetime. Its check-start transition at line 45 preserves downloaded updates.

## Plan

Sign the native bundles during the tag build, collect platform-specific filenames, then validate all four signatures and bundles before publishing a single manifest. Add explicit check, download and restart actions with escaped notes and a link for Debian packages. Keep download state when settings closes. At restart, identify the still-running child and connected endpoint before asking it to drain. Wait for exit while serializing reconnects across installation. Route menu and palette checks to the same panel.

## Integration with real Quit

The merged Quit implementation records the service instance in desktop-service and verifies it on attachment. Quit and installation now share that ownership check, the daemon.activity result, the working-agents dialog and the graceful drain. Installation returns a retryable error if the service misses the drain deadline. The tray retains Quit’s four actions and adds Check for updates after Settings.
