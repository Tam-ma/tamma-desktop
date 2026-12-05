# Tamma

Tamma is a desktop app that runs your coding tools on your own projects. It can plan changes, edit files, run checks, review diffs, and prepare pull requests. You choose how often it asks before acting.

## What you can do

- **Start work from a conversation.** Choose a project and describe the change. Tamma works in its own working copy and shows progress, requests, and results in the conversation.
- **Recover interrupted work.** Tamma saves failed runs as checkpoints. Resuming restores the checkout so you can inspect and continue the work.
- **Review with context.** Reviewers see the accepted plan, the exact changes, and requests you add during the run. Review cards show verdicts, numbered comments, replies, and later verdicts.
- **Reduce repeated approvals.** At autonomy 75 and above, Tamma can edit its own working copy and run declared tests. Safe read-only commands and pipelines can also run without asking.
- **Read requests clearly.** Edit requests show a diff instead of raw tool data. Card titles use plain step names. Decision actions stay visible while you scroll, and brief approval flickers are suppressed.
- **Choose optional online features.** Tamma works on this computer without a Tamma account. Tamma AI and experimental fast decisions (**Settings → Agents → Fast decisions (TypeSafe Jev)**) are separate opt-in features, off by default.

## Install

Download the latest signed installer from [desktop.tamma.dev](https://desktop.tamma.dev) or [GitHub Releases](https://github.com/Tam-ma/tamma-desktop/releases/latest).

| Platform | Installer |
|---|---|
| macOS (Apple Silicon) | [DMG](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-arm64.dmg) |
| macOS (Intel) | [DMG](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-macos-x64.dmg) |
| Windows (x64) | [EXE](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64-setup.exe) · [MSI](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-windows-x64.msi) |
| Linux (x64) | [AppImage](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.AppImage) · [DEB](https://github.com/Tam-ma/tamma-desktop/releases/latest/download/TammaDesktop-linux-x64.deb) |

Each release includes `SHA256SUMS.txt` so you can verify the download.

## Getting started

1. **Add a project.** Add a local Git folder as a project, then choose it in the project picker. Tamma lists only folders you add. It does not scan your disk.
2. **Connect your coding tools.** Open **Settings → Providers → Accounts**. Check a tool and sign in through its official flow. Tamma uses your own subscriptions and never sees your password or token.
3. **Set the autonomy dial.** The range is **0–100** (default **75**). At **0**, nothing is automatic and every action asks. Higher numbers let Tamma do more without asking. Some actions always need you.
4. **Send a request.** Use the main message box to describe what you want. Tamma shows plans, reviews, and approval requests as needed. You can send more requests while work is running.

Read the full [Getting started guide](docs/user-guide/getting-started.md) and [Coding tools and accounts](docs/user-guide/coding-tools-and-accounts.md).

## Autonomy at a glance

These are the default rules. Custom approval settings can make more actions ask.

- **0:** Nothing is automatic; every action asks.
- **75:** Tamma can edit its own working copy, run declared tests, and perform safe reads. It still asks to accept plans and reviews, push branches, update issues, open pull requests, run arbitrary commands, send external messages, and merge pull requests.
- **94:** Tamma still asks to merge pull requests and for actions that always need approval.
- **95–100:** Tamma can merge pull requests without asking. Actions that always need approval still ask.

Force-pushes, deleting a repository or branch, production deploys, revealing or rotating secrets, and calls to dynamic external tools always ask. See [Autonomy and approvals](docs/user-guide/autonomy-and-approvals.md) for the command rules and thresholds.

## Coming in v0.1.10

These items are separate from the merged features described above:

- Account folders and more than one account per coding tool.
- Per-account model choices and automatic model discovery.
- Automatic limit checks.
- ACP agents, including Kimi Code, GLM, Qwen, and Goose.
- Starting Tamma AI from the message box, with a one-time data notice.
- Connectors from Settings.
- Add project from the main window, the File menu, and the Projects settings page.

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
