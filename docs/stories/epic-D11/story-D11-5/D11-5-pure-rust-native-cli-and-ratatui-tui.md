# Story D11-5: Pure-Rust Native CLI and ratatui TUI

Status: drafted

## User Story

As a **developer using Tamma from a terminal**,  
I want to install a native CLI/TUI with the commands and automation interfaces I already use,  
So that my workflows remain portable on a machine without Node.js.

## Priority

P0

## Scope

Command parity, Native distribution, Daemon and terminal behavior, Performance targets.

## Architectural Context

Follow the capability and trust boundaries in the [native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) and use the [implementation plan](implementation-plan.md) for verification.

## Acceptance Criteria

1. **D11-5.AC1 · Command parity.** init, start, status, inbox, dial, accounts, threads, cost, pair, replay and desktop preserve supported flags, config, output and exit behavior.

2. **D11-5.AC2 · Native distribution.** One native executable includes the tammad entry mode and supports platforms without Node.js.

3. **D11-5.AC3 · Daemon and terminal behavior.** CLI and ratatui attach through authenticated IPC, recover subscriptions and restore terminal state on exit. Replay reads existing history.

4. **D11-5.AC4 · Performance targets.** Reference cold startup is below 15 ms and CLI RSS is approximately 10 MiB.

## Dependencies

- [D2](../../epic-D2/README.md)

## Estimated Effort

8–12 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-28 | 1.0.0 | Initial story draft | Codex |
