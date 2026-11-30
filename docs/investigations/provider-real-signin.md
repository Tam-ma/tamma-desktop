# Provider sign-in investigation

Line references are against d03eaec0.

* crates/tamma-providers/src/launch_env.rs:196–228 replaces host account paths for every instance. hub.rs:1313 builds that environment for driver runs, hub.rs:3052 passes it to detection, and hub.rs:3094 passes it to login. Windows run 46427249356 found native Claude under the real user profile and lost it when the profile was replaced.
* registry.rs:53 records an account label and configuration but no separate-account intent. The desktop wizard (AddProviderInstanceDialog.svelte:192) did not record such intent. Infer additional legacy accounts from overlapping registrations of the same driver, as described below, and support explicit isolated registration. Keep Tamma's private working directory and vault for both.
* detect.rs:64 and :172 omit agy, OpenCode's home bin, the Windows Codex installer directory and the npm prefix. Resolve real installation paths independently of account storage for runs and probes.
* detect.rs:317 passes a path and arguments individually to cmd /S /C. Use Rust's Windows batch-file command support so paths and arguments are escaped together.
* tammad/src/ipc/providers.rs:232 starts the normal terminal with a restricted environment overlay. tamma-pty/src/terminal.rs:211 inherits ambient variables before applying it. Clear the base for login. portable-pty 0.9 uses the Windows ConPTY inherit-cursor flag (win/psuedocon.rs:87). The text-only terminal strips cursor queries without replying (session.ts:24, ProviderAuthTerminal.svelte:137). Handle the initial cursor report and exercise real CLI output in Windows CI.
* drivers/acp.rs:168 forces private credential storage even after environment construction. Preserve system account storage and launch the canonical CLI with the acp subcommand.
* ProviderAuthenticationSection.svelte:80 refreshes on exit only. Poll while signing in, and display the selected account home.

Legacy registries record the driver, creation time and removal time. For rows without an explicit mode, retain the private login if another instance of that driver already existed when this one was added. At equal creation times, registry ID breaks ties. An explicit mode always wins.

When no routing chain matches, the hub checks active, enabled subscription instances in case-insensitive instance ID order. It checks sign-in before dispatch and applies the normal admission policies. The first configured model on the selected account wins. With an empty catalog the official CLI selects its default model. This version of Settings has per-instance model favorites and ordering stored locally, but no global default provider/model setting. Explicit routing chains retain precedence.

On macOS, the same Claude executable and home reported signed out when launched with only the base environment. Adding USER alone restored the CLI's signed-in response and account email. System mode therefore includes the operating system account name as well as account directories.
