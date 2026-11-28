# Story D11-3: Governed Native OS Computer-Use Accessibility and Input

Status: drafted

## User Story

As a **developer supervising native UI automation**,  
I want to scope inspection and input to an approved app and window,  
So that the agent can perform a bounded task while I retain control.

## Priority

P0

## Scope

Platform adapters, Semantic and visual targeting, Hard exclusions, Governed effects.

## Architectural Context

Follow the capability and trust boundaries in the [native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) and use the [implementation plan](implementation-plan.md) for verification.

## Acceptance Criteria

1. **D11-3.AC1 · Platform adapters.** Qualified hosts expose AXUIElement, IUIAutomation or AT-SPI2 for semantic inspection and actions.

2. **D11-3.AC2 · Semantic and visual targeting.** Snapshot refs target the current leased window. Vision fallback binds a fresh target frame and verified hit test.

3. **D11-3.AC3 · Hard exclusions.** Credential apps, secure controls and unlisted windows reject inspection, capture and input.

4. **D11-3.AC4 · Governed effects.** Action Catalog and Autonomy Dial evaluate each request. Audit and recovery preserve effect uncertainty.

## Dependencies

- [D2](../../epic-D2/README.md)

## Estimated Effort

12–17 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-28 | 1.0.0 | Initial story draft | Codex |
