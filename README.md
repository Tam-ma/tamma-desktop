# Tamma

Tamma is a desktop app that runs your own local coding tools on your own projects. It can gather requirements, plan changes, implement with TDD, run verification and visual checks, review diffs, and prepare pull requests — while keeping you in control of every approval threshold.

## What you can do

- **Use your own subscriptions and multiple accounts.** Connect Claude Code, Codex, Gemini CLI, Google Antigravity (`agy`), OpenCode, Cursor, Pi, and ACP agents (Kimi Code, GLM, Qwen, Goose) in **Settings → AI accounts → Accounts**. Reuse existing sign-ins or isolate separate account folders, choose which accounts and models do each kind of work (**Roles**, which lists the kinds of work your tier runs: local, Lite or Full), monitor usage limits, and automatically fail over when an account hits a quota limit (**When one runs out**).
- **Start work from a conversation.** Add a local Git repository (or start a scratch thread without a project) and describe the change. Small, clear tasks take a lean fast path; larger work runs structured requirements, planning, one-session TDD coding, deterministic verification, and diff review inside an isolated Git worktree.
- **Answer structured questions cleanly.** When requirements or agents need clarification, Tamma renders formatted interactive question cards with clickable suggestions, an open-text option, and step-by-step tabs for multi-question flows.
- **Keep and search full cross-provider context.** Every turn stream is preserved on disk in per-project files with an FTS5 search index, incremental projections (`context-snapshot`, `decisions`, `files-touched`, `timeline`, `summary`), and tiered recall for cross-provider handoffs. Search past sessions from the Command Palette (`⌘K` / `Ctrl+K`) or `tamma context search|recall|reindex|threads`.
- **Recover interrupted work.** Tamma saves interrupted runs and checkpoints so resuming or failing over to another provider continues from the existing working copy without redoing finished work.
- **Control approvals and reduce noise.** At autonomy **75** and above, Tamma can edit its own working copy, run confirmed test/lint checks, and execute safe read-only commands without interrupting you, while showing clean diffs and plain-language cards when a decision is needed.
- **Connect tools and trackers safely.** Configure GitHub, Linear, Jira, Lawh decision pages, Juice visual design, and custom MCP servers (**Settings → Connectors → MCP servers**) with OS keychain or 1Password secret references — agents only reach external tools through Tamma's governed gateway.
- **Choose optional online features.** Tamma works locally without a Tamma account. Tamma AI, decisions on the web (**Settings → Tamma AI → Connection**), mobile companion pairing, and experimental fast decisions (**Settings → Automation → Fast decisions (TypeSafe Jev)**) are separate opt-in features, off by default.

## Install

Download the latest installer from [desktop.tamma.dev](https://desktop.tamma.dev) or [GitHub Releases](https://github.com/Tam-ma/tamma-desktop/releases/latest).

| Platform | Installer |
|---|---|
| macOS (Apple Silicon) | [DMG](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-arm64.dmg) |
| macOS (Intel) | [DMG](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-x64.dmg) |
| Windows (x64) | [EXE](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64-setup.exe) · [MSI](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64.msi) |
| Linux (x64) | [AppImage](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.AppImage) · [DEB](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.deb) |

Each release includes `SHA256SUMS.txt` so you can verify the download.

The installers are not signed with an Apple or Microsoft certificate yet, so your system may warn you the first time:

- **macOS** blocks the app at first. See [Open Tamma for the first time on a Mac](docs/user-guide/getting-started.md#open-tamma-for-the-first-time-on-a-mac).
- **Windows** may show a SmartScreen warning.

In-app updates are different: each update file carries Tamma's own signature, and the app checks it before installing.

## Getting started

1. **Add a project.** Add an existing local Git folder, create a new project, or clone a repository from the main window, the File menu, or **Settings → Projects**. Tamma lists only folders you add — it does not scan your disk.
2. **Connect your coding tools.** Open **Settings → AI accounts → Accounts**. Detect installed CLIs (or pick a binary with **Choose the file…**), reuse an existing sign-in or sign in through the tool's official flow. Tamma uses your own subscriptions and never sees your password or token.
3. **Set the autonomy dial.** The range is **0–100** (default **75**). At **0**, Tamma asks before every action it controls. A coding tool can also run commands by its own rules, inside its own sandbox. Higher numbers let Tamma do more without asking; critical actions always ask.
4. **Send a request.** Use the main message box to describe what you want. Tamma streams progress, questions, plans, reviews, and approval requests in order. You can steer or queue follow-ups while work is running.

Read the full [Getting started guide](docs/user-guide/getting-started.md) and [Coding tools and accounts](docs/user-guide/coding-tools-and-accounts.md).

## Autonomy at a glance

These are the default rules. Custom approval settings and environment labels can make more actions ask.

- **0:** Tamma asks before every action it controls. A coding tool can also run commands by its own rules, inside its own sandbox.
- **75:** Tamma can edit its own working copy, run declared/confirmed tests and linters, and perform safe reads. It still asks to accept plans and reviews, push branches, update issues, open pull requests, run arbitrary commands, send external messages, and merge pull requests.
- **94:** Tamma still asks to merge pull requests and for actions that always need approval.
- **95–100:** Tamma can merge pull requests without asking. Merging into your local starting branch only applies in a local-only repository with no remote (never after a refusal or an opened pull request) and requires level 100. Actions that always need approval still ask.

Force-pushes, deleting a repository or branch, production deploys, revealing or rotating secrets, and calls to dynamic external tools always ask. See [Autonomy and approvals](docs/user-guide/autonomy-and-approvals.md) for the command rules and thresholds.

## User guide

- [Getting started](docs/user-guide/getting-started.md)
- [Coding tools and accounts](docs/user-guide/coding-tools-and-accounts.md)
- [Autonomy and approvals](docs/user-guide/autonomy-and-approvals.md)
- [Reviews](docs/user-guide/reviews.md)
- [Tamma AI](docs/user-guide/tamma-ai.md)
- [Fast decisions](docs/user-guide/fast-decisions.md)
- [Juice connector](docs/user-guide/juice-connector.md)

The [mobile companion guide](docs/guides/MOBILE-COMPANION.md) covers pairing a phone, following runs, and answering decisions away from your computer.

## Build from source

You need Rust 1.89 or newer, Node.js 22 or newer, and pnpm 10 or newer.

On Linux, install the native packages used by the desktop CI job:

```sh
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf \
  libssl-dev libxdo-dev libgtk-3-dev build-essential pkg-config
```

```sh
git clone https://github.com/Tam-ma/tamma-desktop.git
cd tamma-desktop
pnpm install --frozen-lockfile
cargo install --locked --path crates/tammad
pnpm --filter @tamma/desktop tauri dev
```

The `cargo install` step builds `tammad` and installs it in Cargo's binary directory. Keep that directory on `PATH`; the desktop host looks for `tammad` there or beside its executable.

To build a native installer:

```sh
pnpm --filter @tamma/desktop tauri build
```

Read the [product specification](docs/spec/PRODUCT-SPEC.md) for technical design notes.
