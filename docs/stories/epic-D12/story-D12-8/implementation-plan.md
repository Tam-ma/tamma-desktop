# D12-8 · Settings, consent and explanations

The optional “Fast decisions (TypeSafe Jev)” page explains what leaves the device and lets the user control each point.

## Implementation on main at 82983f3

1. In `apps/desktop/src/lib/settings/pages.ts:43` and `apps/desktop/src/lib/settings/pages.ts:188` filter the new page from the catalog, search, navigation and saved routes unless the host reports jev. Use the existing flag source at `apps/desktop/src/lib/stores/daemon.svelte.ts:141`; `apps/desktop/src-tauri/src/ipc.rs:102` already handles CLI and environment flag parsing.
2. Implement the local settings RPC read/update arms plus a daemon settings module. Round-trip the contract’s nested decisions object in the D12-8 RPC tests. Serialize concurrent changes, validate point/action IDs and probability bounds, and atomically replace TAMMA_HOME/decisions.json. Preserve unknown fields on upgrades. The daemon evaluation path consumes these settings through the D12-1 configure hook. Mount a new FastDecisionsPanel.svelte at the page switch near `apps/desktop/src/lib/components/settings/SettingsView.svelte:199`. Before any transmission, display: “Tamma will send short summaries (your request, tool commands, review comments) to TypeSafe to decide faster. Code files are not sent.” Require a positive choice. Use a masked transient key input, clear it on success/unmount, show only configured status. Use D12-1's vault RPCs and daemon-validated config; disabling consent takes effect even if a key is still present.
3. Provide seven plain-English switches with optional per-point mode controls (“Compare only”, “Show suggestions”, “Use when confident”). Persist the exact mode, show missing-key and unavailable states, and round-trip on restart. Enable actionable modes only with calibrated thresholds. Do not elevate a user's previous mode on upgrade.
4. Render explanations from local evaluation plus actual outcome (including overrides) in a recent decisions section. Example: “Tamma judged this a small change (92%), so it used Claude Haiku.” Render baseline/fallback and suggestion-only cases truthfully. Leave approval-card hints to D12-6. Add docs/guides/FAST-DECISIONS.md describing sent fields, redaction, size rejection, consent, disable/delete, keychain, and TypeSafe retention/region uncertainty as described in the epic.

## Acceptance and verification

- Test with flag absent, env-only flag, CLI flag and a saved deep link/search match. Without the flag there is no visible switch or reachable panel. Without a key or after decline/revocation the daemon transport receives zero requests, including Observe.
- Exercise key save/check/clear, denied vault access and restart against real daemon config. Verify persisted data and logs contain no key. Toggle each point without changing its neighbors. Cover legacy settings with all points off.
- Component-test pending/no-data, shadow, recommendation, applied and fallback explanations, including a blocked P4 suggestion. Run the desktop copy guard at `apps/desktop/src/lib/copy-guard.test.ts:112` with the new UI included; keep guard rules intact.

Run the existing desktop-to-daemon suite with `cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path`. Preserve all three scenarios, including the governed local merge and publishing to the bound account. Add story-specific coverage in `crates/tammad/tests/d12_8.rs`. Start a real daemon using `crates/tammad/tests/common/mod.rs:29` and make RPC calls with the client at `crates/tammad/tests/common/mod.rs:34`. Inject scripted decisions or a recorded transport at composition; use no vendor credentials in CI.

## Ownership and dependencies

Own settings catalog, SettingsView, new panel and its tests, recent-decision presentation and user guide. D12-8 also owns daemon settings read/update registration and persistence. D12-1 owns key RPC, flags, Usage and vault; D12-6 owns the approval card. Use recorded evaluation events while producer stories land. Do not alter runtime policy or mobile. Use the [shared contract](../CONTRACT.md) and [merge plan](../PARALLEL-PLAN.md).

## Risks

Navigation filtering alone can leak a hidden page through search or restore. Test all three. Treat UI toggles as preferences and independently enforce consent and flag in the daemon.
