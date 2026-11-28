# Story D11-4: Xcode IDE Automation and Computer-Use Safety Leases

Status: drafted

## User Story

As a **Apple-platform developer**,  
I want to run governed Xcode tasks and interrupt GUI control instantly,  
So that I can work with builds, Previews and diagnostics while retaining authority over signing and input.

## Priority

P1

## Scope

Structured Xcode operations, Previews and dialogs, Lease lifecycle, Emergency revocation, Selectable safety default.

## Architectural Context

Follow the capability and trust boundaries in the [native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) and use the [implementation plan](implementation-plan.md) for verification.

## Acceptance Criteria

1. **D11-4.AC1 · Structured Xcode operations.** Typed xcodebuild, simctl and SwiftPM operations resolve the chosen project, scheme and destination, with diagnostics and capability-scoped MCP interop.

2. **D11-4.AC2 · Previews and dialogs.** Previews use structured support or leased AX. New windows require consent and signing/credential prompts go to the human.

3. **D11-4.AC3 · Lease lifecycle.** An expiring app/window lease shows an active border and pauses on human mouse movement.

4. **D11-4.AC4 · Emergency revocation.** The global macOS ⌘⇧Esc shortcut and platform equivalents revoke leases, flush input and release synthetic pressed state.

5. **D11-4.AC5 · Selectable safety default.** Policy can require scoped leases, confirmation per mutating GUI action or isolated desktop only. Hard exclusions apply in every mode.

## Dependencies

- [D11-3](../story-D11-3/D11-3-governed-native-os-computer-use-accessibility-and-input.md)

## Estimated Effort

8–12 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-28 | 1.0.0 | Initial story draft | Codex |
