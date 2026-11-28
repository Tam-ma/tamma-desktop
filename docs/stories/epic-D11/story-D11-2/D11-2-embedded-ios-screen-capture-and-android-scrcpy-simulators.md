# Story D11-2: Embedded iOS Screen Capture and Android scrcpy Simulators

Status: drafted

## User Story

As a **mobile developer**,  
I want to operate my chosen simulator or handset in the Desktop pane,  
So that I can reproduce and inspect a mobile workflow without losing my task context.

## Priority

P0

## Scope

Local iOS, Remote iOS, Android transport, Device tools, Performance evidence.

## Architectural Context

Follow the capability and trust boundaries in the [native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) and use the [implementation plan](implementation-plan.md) for verification.

## Acceptance Criteria

1. **D11-2.AC1 · Local iOS.** A selected Simulator window renders inside the pane with 60 fps target and one-click pop-out. Supported input and deep links reach its device.

2. **D11-2.AC2 · Remote iOS.** An authenticated Mac with an active GUI session exposes the same qualified capabilities and stops accepting input on disconnect.

3. **D11-2.AC3 · Android transport.** The pane handles a headless emulator or authorized USB/Wi-Fi phone on all three Desktop hosts.

4. **D11-2.AC4 · Device tools.** orc and children discover device operations with explicit host/device binding and one controller.

5. **D11-2.AC5 · Performance evidence.** Reference runs show iOS 60 fps and Android 60–120 fps where supported, with a sub-30 ms Android local latency target.

## Dependencies

- [D9](../../epic-D9/README.md)

## Estimated Effort

12–18 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-28 | 1.0.0 | Initial story draft | Codex |
