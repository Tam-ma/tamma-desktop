# Getting started

## 1. Install Tamma

Download the app for macOS, Windows, or Linux from [desktop.tamma.dev](https://desktop.tamma.dev) or [GitHub Releases](https://github.com/Tam-ma/tamma-desktop/releases/latest). Open the installer and follow the usual steps for your system.

## 2. Add a project

Add a local Git folder as a project. Then select it in the project picker.

Tamma lists only folders you add. It does not scan your disk. Project work runs in a separate working copy, so you can review the changes before they are published.

If an interrupted run has a saved checkpoint, resume it to restore its checkout and continue from the saved state.

## 3. Connect your coding tools

Open **Settings → Providers → Accounts**. Check the tools installed on your computer and complete their official sign-in flows.

Tamma uses your own coding-tool subscriptions. You do not need a Tamma account for local work. See [Coding tools and accounts](coding-tools-and-accounts.md).

## 4. Choose how often Tamma asks

The autonomy dial runs from **0 to 100** and starts at **75**. At **0**, every action asks. At **75**, Tamma can edit its own working copy and run declared tests, while still asking for higher-risk steps such as pushes and pull requests.

At **94**, merging a pull request still asks. At **95–100**, merges can run without asking. Force-pushes, destructive deletion, production deploys, and secrets always ask.

See [Autonomy and approvals](autonomy-and-approvals.md).

## 5. Start work

Type your request in the main message box. Tamma can propose a plan, make changes, run checks, and request reviews.

You can send another message while work is running. After you accept a plan, later requests are included as requirements for the reviewer. Use the review card to accept the result or ask for changes.

## Coming in v0.1.10

- Add project from the main window, the File menu, and the Projects settings page.
- Connectors from Settings.
