# Implementation Plan — Story D10-3: Structured Decisions, Agreement, and Anchored Comments

## Scope & Deliverable

Land tenant-local authorization first. D10-4 and D10-5 consume the effective-answer and comment projections.

## Pre-Reading

- [Story D10-3](./D10-3-structured-decisions-agreement-and-anchored-comments.md)
- [Reading Room architecture](../../../architecture/READING-ROOM-AND-DECISION-SERVER.md)
- [System design](../../../architecture/SYSTEM-DESIGN.md)

## Design Decisions

- Canonicalize wording and ordered options. Apply transition rules atomically with version publish and retain links to matching resolved revisions.
- Bind thread to page/project, capture bounded anchor snapshot, handle retry IDs and authorize reply, resolution and tombstones. Present all comment content as untrusted.

## Implementation Steps

1. **Revision lifecycle** (AC1). Canonicalize wording and ordered options. Apply transition rules atomically with version publish and retain links to matching resolved revisions.

2. **Concurrent answers** (AC2). Check the revision, sequence and live role inside the transaction. Prevent normal updates/deletes of answer rows and key writes by idempotency receipt.

3. **Agreement and Inbox** (AC3). Use newest vote per person and revision inside the writer. Maintain the settled answer until replacement agreement and project typed status into Inbox.

4. **Anchored comments** (AC4). Bind thread to page/project, capture bounded anchor snapshot, handle retry IDs and authorize reply, resolution and tombstones. Present all comment content as untrusted.

## Data & Schemas

`Decision{pageId, key, currentRevision, status, effectiveAnswerId}; Revision{digest, wording, options}; Answer{revision, seq, member, option, notes}; Comment{pageId, threadId, version, anchor, fromDecider}.`

## Events

READING_ROOM.DECISION.REVISED, READING_ROOM.ANSWER.RECORDED, READING_ROOM.DECISION.SETTLED and READING_ROOM.THREAD.CHANGED. Include tenant and applicable project coordinates on durable records. Keep raw credentials and artifact contents out of logs.

## TDD Test Plan

Exercise each contract through the normal route, IPC command or browser entry point with disposable fixtures.

- **`decision_transition_matrix` (AC1).** Cover unchanged, changed, withdrawn and returning keys with unvoted, split-vote and settled prior revisions.
- **`answer_compare_and_swap` (AC2).** Race two deciders, publish and removal against an answer. Replay a lost response and verify one answer and stable history.
- **`agreement_and_inbox` (AC3).** Exercise split votes, changed votes, removal, threshold updates, notes-only validation and role-filtered inbox state.
- **`comment_anchor_and_authority` (AC4).** Republish with moved and removed headings, retry comment IDs, forge fromDecider and reattach to another page. Exercise author, decider and agent roles.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Revision lifecycle | 1 | `decision_transition_matrix` |
| 2 — Concurrent answers | 2 | `answer_compare_and_swap` |
| 3 — Agreement and Inbox | 3 | `agreement_and_inbox` |
| 4 — Anchored comments | 4 | `comment_anchor_and_authority` |

## Dependencies & Sequencing

- [Epic D4](../../epic-D4/README.md)
- [D10-1 tenant boundary](../story-D10-1/D10-1-multi-tenant-reading-room-isolation-and-storage.md)

Land tenant-local authorization first. D10-4 and D10-5 consume the effective-answer and comment projections.

## Risks & Mitigations

- An old settled answer can remain visible after changes. Gate consumers validate current revision and a fresh bookmark binding before acting.
