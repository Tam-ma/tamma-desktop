# Story D10-2: Opaque-Origin Sandbox, Bridge, and Media Viewer

Status: drafted

## User Story

As a **reader reviewing interactive pages**,  
I want to inspect pages and media with familiar reading controls,  
So that I can review a page without exposing app authority to it.

## Priority

P0

## Scope

Isolated frame, Version grant, Bridge and locale, Media viewer.

## Architectural Context

Start after D10-1 fixes manifest and grant scope. Native WebView parity is required for D10-4. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Isolated frame.** Artifact JavaScript runs in an opaque-origin frame. Direct document navigation returns 404 and content has no application credentials or native IPC.

2. **Version grant.** A URL grants only its specified live version for at most four hours and fails after access or version revocation.

3. **Bridge and locale.** The reader switches theme and English/Arabic direction without giving the page a comment or decision command.

4. **Media viewer.** Image, SVG, canvas and picture open in a separate sandbox with zoom, pan, fit, navigation and focus return.

## Technical Notes

Browser policy differs by engine. Record WebRTC/DNS residuals and block native rollout where mandatory containment checks fail. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D6](../../epic-D6/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)

## Estimated Effort

8–11 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |
