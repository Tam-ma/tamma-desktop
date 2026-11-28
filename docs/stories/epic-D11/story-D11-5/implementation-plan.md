# Implementation Plan — Story D11-5: Pure-Rust Native CLI and ratatui TUI

## Scope & Deliverable

Install a native CLI/TUI with the commands and automation interfaces I already use. Estimated effort is 8–12 days, including platform verification.

## Pre-Reading

- [Story D11-5](D11-5-pure-rust-native-cli-and-ratatui-tui.md)
- [Native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md)
- [D2](../../epic-D2/README.md)

## Implementation and Acceptance Traceability

| Criterion | Work package | Verification and evidence |
|---|---|---|
| D11-5.AC1 | Command parity | Inventory the existing CLI and capture golden fixtures for help, JSON, errors, redirects and existing data. Implement clap parsing and run compatibility fixtures against both clients. |
| D11-5.AC2 | Native distribution | Build signed native packages with daemon aliases where needed. Run smoke tests with Node absent; exercise an optional legacy bridge separately under the chosen migration policy. |
| D11-5.AC3 | Daemon and terminal behavior | Use resumable sequence cursors and shared projections. Exercise daemon absent, disconnected, restarted and mismatched protocol states, plus redirected IO and terminal resize. |
| D11-5.AC4 | Performance targets | Record p50/p95 startup and peak RSS on qualified macOS, Windows and Linux systems. Measure help, daemon-attached status and TUI separately from daemon bootstrap. |

## Sequencing

Establish the target and capability contract, then integrate each backend through the normal feature entry point. Run the listed verification against the packaged client. Capture platform versions, fixture results and observed failure states with the release evidence.

## Release Gate

Ship native CLI after parity and performance evidence. Keep existing data readable and follow the selected CLI and bridge decisions.
