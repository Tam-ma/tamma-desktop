# Story D11-1: Persistent Native Child Browser and External CDP Bridge

Status: drafted

## User Story

As a **developer testing an authenticated web app**,  
I want to keep my test session in the Browser pane and optionally use my external browser,  
So that I can inspect the app with the right browser and profile.

## Priority

P0

## Scope

Native child lifecycle, Profile continuity, Reading Room isolation, External browser, Preview tools.

## Architectural Context

Follow the capability and trust boundaries in the [native runtime architecture](../../../architecture/NATIVE-BROWSER-DEVICES-AND-COMPUTER-USE.md) and use the [implementation plan](implementation-plan.md) for verification.

## Acceptance Criteria

1. **D11-1.AC1 · Native child lifecycle.** Both shell hosts mount, resize, focus and dispose a child view without covering adjacent panes.

2. **D11-1.AC2 · Profile continuity.** Default and work retain site sessions across restart. Ephemeral starts clean and the UI reports passkey capability.

3. **D11-1.AC3 · Reading Room isolation.** An artifact runs in a separate nonpersistent opaque-origin reader with zero cookies and no privileged IPC.

4. **D11-1.AC4 · External browser.** One click opens the URL externally. Agent attachment requires a tab grant and reports the supported feature subset.

5. **D11-1.AC5 · Preview tools.** Supported backends expose snapshots, click/type/select, screenshot, console/network logs, presets, theme and recording.

## Dependencies

- [D10](../../epic-D10/README.md)

## Estimated Effort

8–12 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-28 | 1.0.0 | Initial story draft | Codex |
