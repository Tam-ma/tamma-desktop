# Epic D5: Cross-Platform Desktop Shell (Tauri 2) & Core Workspace Surfaces

## Overview

Epic D5 delivers the native graphical control plane for TammaDesktop. A Tauri 2 shell hosts a React/TypeScript workspace over the same authenticated local `tammad` used by CLI and Mobile. It adds native lifecycle/tray/notifications/keychain/updater integration, multi-project navigation, a decision-oriented Workflow Inbox, four central canvas modes, deep code/PR inspection, integrated execution/preview/device panes, and keyboard/theme/performance infrastructure.

The Desktop app is a synchronized projection and command surface—not another workflow engine, event store, credential vault, or provider supervisor. Closing it leaves work running. Every view uses cursor-based daemon data and every mutation uses receipted daemon commands and D4-5 governance.

## Design principles

- **Native shell, thin client.** Tauri 2 provides OS integration; React renders daemon projections. No frontend SQLite, provider secrets, workflow state machine, or direct privileged shell.
- **Detach is not stop.** Closing windows, quitting the UI, or switching workflows leaves execution resident in `tammad` until an explicit governed stop.
- **Inbox before feed.** Running, waiting, decision, failure, snooze, settle and archive states are scannable without opening every workflow. Decision badges are distinct from unread activity.
- **Four views, one workflow.** Chat, Timeline, DAG and Documents share selection, cursors and Composer intent; they are different projections of the same DCB/document/Git history.
- **Review is turn-scoped.** Diffs, comments, tests, CI and PR gates bind to immutable base/head/document revisions so feedback resumes the right lifecycle rather than becoming detached chat.
- **Execution panes are worktree-bound.** PTY, preview and simulator panes discover and control only explicitly owned/authorized resources, with bounded streams and clear writer ownership.
- **Keyboard and accessibility are foundational.** Command Palette, rebindable shortcuts, F6 area cycling, focus restoration and reduced motion are designed with each surface, not added after polish.
- **Performance is a release gate.** Idle memory, cold open, event latency, workflow switching, 5k-line diffs and streaming frame budgets are measured on real system WebViews across macOS, Windows and Linux.

## Stories

| Story | Title | Priority | Status | Est. Effort |
|---|---|---|---|---|
| D5-1 | [Tauri 2 Native Shell, Tray, Keychain & Updater](./story-D5-1/D5-1-tauri-2-native-shell-tray-keychain-and-updater.md) | P0 | drafted | 7–9 days |
| D5-2 | [Multi-Project Sidebar, Scratch & Workflow Inbox](./story-D5-2/D5-2-multi-project-sidebar-scratch-and-workflow-inbox.md) | P0 | drafted | 6–8 days |
| D5-3 | [Four-Mode Central Canvas: Chat, Timeline, DAG, Docs](./story-D5-3/D5-3-four-mode-central-canvas-chat-timeline-dag-docs.md) | P0 | drafted | 8–10 days |
| D5-4 | [Turn-Scoped Diff Viewer & PR/CI Inspector](./story-D5-4/D5-4-turn-scoped-diff-viewer-and-pr-ci-inspector.md) | P0 | drafted | 7–9 days |
| D5-5 | [Integrated PTY Terminal, App Preview & Device Pane](./story-D5-5/D5-5-integrated-pty-terminal-app-preview-and-device-pane.md) | P1 | drafted | 8–10 days |
| D5-6 | [Command Palette, Keybindings, Themes & Perf Gates](./story-D5-6/D5-6-command-palette-keybindings-themes-and-perf-gates.md) | P1 | drafted | 6–8 days |

**Total estimated effort:** 42–54 days.

## Dependency flow

```text
D2 daemon / Git / PTY / streams ──► D5-1 native shell ──► D5-2 projects + inbox ──► D5-3 canvas
D1-5 handoff / deep links ────────────┘                     │                       │
D4 documents / workflows / governance ──────────────────────┼───────────────────────┤
D3 providers / quotas / costs ──────────────────────────────┤                       ▼
                                                            ▼                    D5-4 diff / PR / CI
D2 PTY / ports / native device bridges ───────────────► D5-5 terminal / preview / device
All surfaces + design tokens ─────────────────────────────► D5-6 palette / themes / performance
```

D5-1 must establish single-instance/deep-link behavior before D1-5 handoff E2E. D5-2 defines the canonical ten inbox state pills consumed by D1-4. D5-3/D5-4 use the same revision IDs and command services, while D5-6 cross-cuts every surface and therefore lands incrementally with a final release-gate pass.

## Epic-level acceptance evidence

1. Signed Desktop packages launch on macOS, Windows and Linux, auto-start/connect to one daemon, survive UI close without stopping work, meet idle/cold-open budgets, and update without replacing running version leases unsafely.
2. Users can register/pin multiple repositories, promote scratch work, triage the ten-state inbox, resolve decisions, and maintain accurate unread watermarks across restart/surface changes.
3. Chat, Timeline/scrubber, DAG and Documents remain synchronized on one workflow; Composer queue/steer, attachments and drafts are durable and auditable.
4. Turn/document diffs and inline comments map to exact revisions; PR/CI/merge views never claim success without daemon/remote reconciliation and governance.
5. PTY, preview and device panes enforce worktree/resource ownership and stream limits, fail honestly when a platform/runtime is unavailable, and do not expose credentials.
6. All surfaces are reachable by keyboard/Palette/F6, themes preserve contrast, and real-WebView performance CI enforces streaming/diff/workflow-switch budgets.
