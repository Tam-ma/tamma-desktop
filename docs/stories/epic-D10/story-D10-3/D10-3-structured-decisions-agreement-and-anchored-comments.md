# Story D10-3: Structured Decisions, Agreement, and Anchored Comments

Status: drafted

## User Story

As a **project decider**,  
I want to record attributable, revision-bound decisions and discuss specific sections,  
So that review history remains usable after republish.

## Priority

P0

## Scope

Revision lifecycle, Concurrent answers, Agreement and Inbox, Anchored comments.

## Architectural Context

Land tenant-local authorization first. D10-4 and D10-5 consume the effective-answer and comment projections. [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)

## Acceptance Criteria

1. **Revision lifecycle.** Publish supports open, answered, stale and withdrawn states with preserved wording and answers.

2. **Concurrent answers.** Only an authorized human can append an answer. Stale revision or last-seen answer number returns 409.

3. **Agreement and Inbox.** Threshold 1–5 counts distinct eligible deciders with the same active option. The Inbox distinguishes actionable and waiting decisions.

4. **Anchored comments.** Page and section threads survive republish with an Earlier sections fallback and server-derived fromDecider provenance.

## Technical Notes

An old settled answer can remain visible after changes. Gate consumers validate current revision and a fresh bookmark binding before acting. [Implementation plan](./implementation-plan.md)

## Dependencies

- [Epic D4](../../epic-D4/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)

## Estimated Effort

8–11 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-27 | 1.0.0 | Initial story draft | Codex |
