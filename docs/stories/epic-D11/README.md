# Epic D11: Native Browser, Devices, Computer-Use, and CLI

Status: in-planning

## Overview

Desktop embeds a persistent browser and mobile devices, offers governed native OS and Xcode control, and pairs with a native CLI/TUI over the existing daemon. [Native runtime architecture](../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Product specification](../../spec/PRODUCT-SPEC.md)

## Design Principles

- Separate persistent browser profiles, ephemeral browsing, external tab sessions and the opaque-origin Reading Room.
- Qualify media and input independently by device backend. Preserve a human handoff when a capability fails.
- Bind inspection and input to explicit targets with live policy checks, visible control, instant pause and auditable revocation.
- Preserve command and event compatibility with the local daemon, including machines without Node.js on the native path.

## Scope & Release Demonstration

Sign into two persistent browser profiles and verify separation after restart. Open a test page externally, grant a single tab, and verify that the Reading Room cannot see test cookies. Drive a local iOS Simulator, reconnect a remote Mac, and run an Android fixture with a frame and latency report. In Xcode, build a test project, inspect diagnostics, pause agent input by moving the mouse and revoke it through the kill switch. Inspect the resulting DCB history. Run the CLI parity suite and attach the TUI on a machine without Node.js.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D11-1 | [Persistent Native Child Browser and External CDP Bridge](story-D11-1/D11-1-persistent-native-child-browser-and-external-cdp-bridge.md) | [Implementation plan](story-D11-1/implementation-plan.md) | P0 | drafted | 8–12 days |
| D11-2 | [Embedded iOS Screen Capture and Android scrcpy Simulators](story-D11-2/D11-2-embedded-ios-screen-capture-and-android-scrcpy-simulators.md) | [Implementation plan](story-D11-2/implementation-plan.md) | P0 | drafted | 12–18 days |
| D11-3 | [Governed Native OS Computer-Use Accessibility and Input](story-D11-3/D11-3-governed-native-os-computer-use-accessibility-and-input.md) | [Implementation plan](story-D11-3/implementation-plan.md) | P0 | drafted | 12–17 days |
| D11-4 | [Xcode IDE Automation and Computer-Use Safety Leases](story-D11-4/D11-4-xcode-ide-automation-and-computer-use-safety-leases.md) | [Implementation plan](story-D11-4/implementation-plan.md) | P1 | drafted | 8–12 days |
| D11-5 | [Pure-Rust Native CLI and ratatui TUI](story-D11-5/D11-5-pure-rust-native-cli-and-ratatui-tui.md) | [Implementation plan](story-D11-5/implementation-plan.md) | P0 | drafted | 8–12 days |

## Dependencies and Decisions

Use the [D2 daemon](../epic-D2/README.md), [D9 tool discovery and thread model](../epic-D9/README.md), and [D10 reader isolation](../epic-D10/README.md). D11-4 depends on D11-3 for native control and can develop structured Xcode operations in parallel. The Desktop shell, CLI runtime and default computer-use policy are open choices on [Lawh Page 2](https://lawh.hamzalabs.dev/p/tamma/desktop-architecture-and-runtime). Resource and latency figures are release targets to measure on reference hardware.
