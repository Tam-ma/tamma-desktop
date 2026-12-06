# Local Event Sourcing, Typed Work Documents, and Workflow Execution

**Status:** Proposed implementation design  
**Owners:** Epics D2 (durability and execution substrate) and D4 (documents, lifecycle, and ADL)

The daemon owns one SQLite database, the writer, the effects dispatcher, and the workflow scheduler. The CLI, desktop, and mobile clients exchange commands, snapshots, and cursors with the daemon. Workflows execute in Rust using persisted definitions and stage transitions. The transitional TS bridge runs legacy calls as supervised effects. [System design](./SYSTEM-DESIGN.md) · [Product specification](../spec/PRODUCT-SPEC.md) · [Epic D2](../stories/epic-D2/README.md)

## 1. SQLite WAL and the DCB write model

Use a local filesystem beneath the owner-only state root. Enable foreign keys on every connection, use WAL and `synchronous=FULL` on the writer, pin a patched SQLite release, and use a small pool of short-lived read transactions. Checkpoint passively under normal load and track blocked checkpoints and WAL growth. Back up with the SQLite backup API and a manifest of referenced durable blobs pinned against collection during export. Test restoration against the running schema version. [SQLite WAL](https://sqlite.org/wal.html)

Dynamic Consistency Boundary (DCB) commands declare the event types and tags that define their decision boundary. For example, a document decision checks the current workflow generation, specific approval request, and document revision. The read captures the global committed head as its watermark. In the write transaction, reject if a relevant event has appeared beyond that watermark, including the first event for a previously empty scope. Conflicts return the latest decision reference and watermark so the caller can refresh. Two commands on different workflows can succeed from the same watermark. The server derives boundary selectors from the typed command and verified relationships.

### Storage layout

| Table | Keys and content | Indexes and invariants |
|---|---|---|
| `events` | `seq INTEGER PRIMARY KEY AUTOINCREMENT`, immutable UUID `event_id`, `type`, `schema_version`, UTC `recorded_at`, `correlation_id`, optional `causation_id` and `command_id`, bounded JSON `payload` | UNIQUE event ID, indexes `(type,seq)` and `(correlation_id,seq)`. Use `AGGREGATE.ACTION.STATUS`, for example `DOCUMENT.VALIDATE.FAILED`. Map existing imported types through versioned decoding. |
| `event_tags` | `(seq,tag_key,tag_value)` primary key, foreign key to event | `(tag_key,tag_value,seq)` lookup. Stable keys include `issueId`, `workflowId`, `repoId`, `providerInstanceId`, `documentId`. Resolve tags from canonical scope. |
| `projections` | `(name,scope_key,generation)`, `reducer_version`, `last_seq`, bounded state or active table reference | Rebuildable state. Typed read tables hold projects, inbox, provider accounts, usage, approvals, and paired devices. Each cursor denotes the exact state folded into its row or generation. |
| `document_instances` | `document_id` PK, `workflow_id`, `issue_id`, `type`, schema and definition versions, `lineage_id`, `revision`, optional parent document, status, provenance, body or durable blob ref, `last_seq` | Unique `(lineage_id,revision)`. Index `(issue_id,type,status,last_seq)` plus workflow-aware lineage lookup. Document bodies are immutable per revision. Cross-workflow reuse requires an explicit input reference. |
| `workflow_instances` | `workflow_id` PK, `issue_id`, `definition_id`, `definition_version`, `generation`, execution position, policy references, accepted inputs, status, `last_seq` | Index status and next wake. Generation fences callbacks from cancelled or superseded executions. |
| `bookmarks` | `bookmark_id` PK, workflow and generation, gate, subject and revision, bounded response schema version, opening and optional closing seq, optional deadline | Unique canonical gate coordinates per workflow generation and attempt. One successful consumption via conditional update inside the writer transaction. |
| `command_receipts` | `(principal_id,command_id)` PK, canonical request digest, outcome, first/last event seq when relevant, completion status | Same ID and digest replay the committed outcome. Different digest returns an ID-reuse conflict. Keep compact receipts for the lifetime of their identifier namespace. |
| `effect_intents` | `effect_id` PK, workflow and generation, step/attempt key, payload ref, state, dispatch fence, external idempotency reference | Unique step/attempt key. Indexed pending and reconciliation states. Durable handoff to I/O dispatcher. |
| `replay_checkpoints` | `(scope_key,reducer_version,seq)` PK, reducer state, digest | Rebuildable seek index. Bounded checkpoints reside outside the canonical event stream. |

Sequence numbers order committed writes, and gaps are legal. SQLite uses positive signed 64-bit values. JSON serializes sequence numbers as decimal strings to preserve precision in JavaScript. Commands use UUIDv7 independently of sequence ordering. Tags support intersecting filters by sequence and disjunctive selector groups for a DCB boundary.

### Commit protocol and side effects

1. Parse and authorize the request. Admit it to a bounded writer mailbox or return retryable overload. Prepare any required blob before entering the transaction. Carry authorization scope and the observed head.
2. On a dedicated blocking writer thread, open `BEGIN IMMEDIATE`, check the receipt first, verify currently authorized action and DCB preconditions, then allocate and append events with tags. Causal links refer to explicit IDs.
3. Apply affected reducers in sequence order, update domain rows, create or consume bookmarks, record effect intents, and persist the command result in the same transaction. Commit before responding, publishing sync hints, or dispatching I/O. A failed boundary check or reducer error leaves domain rows untouched. A definitive domain conflict can commit a receipt alone.
4. Poll the committed outbox in addition to listening for notifications. An effect carries its durable ID and attempt fence to Git, provider, bridge, or scheduler adapters. Persist a result via another command. Recover an interrupted call through provider idempotency, verified external state, or an explicit `outcome_unknown` bookmark. If the external service lacks a safe reconciliation path, the operator resolves the ambiguity before retry.
5. Keep append-only event history. Use content-addressed blobs for large artifacts: write a private temp file, fsync, publish by SHA-256 with durable directory metadata, then reference it in the transaction. A crash before commit can leave an orphan. Garbage collection rechecks references under a writer-coordinated pin before deletion. Evict expendable logs/render caches under a storage cap and expose missing artifacts as expired. Durable document, checkpoint, or effect inputs are pinned. Insufficient space for a mandatory blob fails the operation before dispatch.

### The event store is never deleted

The event store (store A: `dcb_events` and `dcb_event_tags`) is the system's long-term memory. No row in either table is ever deleted, pruned, compacted, rewritten or expired. That holds for every setting, size limit, cleanup job, project removal, thread removal and any future "delete everything" action. Triggers in the database (`dcb_events_immutable_update`, `dcb_events_immutable_delete`, `dcb_event_tags_immutable_update`, `dcb_event_tags_immutable_delete`) refuse every update and delete.

- **Blobs.** Only expendable blobs (logs, scrollback, render caches) are evicted under the storage cap. An event that references an evicted blob stays. The blob reads as `Expired`.
- **Removal.** Removing a project or thread removes it from the read models and lists. Every event of it stays in store A.
- **Archive and deletion by period.** These apply only to the separate context store (store B, #525), which is meant to hold payloads. Store A is meant to hold acts and decisions, never payloads. **It does not yet.** `PROVIDER_RUN.TURN.STREAMED` events carry the streamed chunks of every turn: assistant text, tool inputs and output, and the turn's final output. Some family events carry message text too (for example `THREAD.STEER.APPLIED`). That content stays in store A, and is never deleted, until STREAMED and those fields move to store B. `ACT.*` events already hold no content ([ACT events](../spec/ACT-EVENTS.md)).
- **Guards.** `crates/tamma-store/tests/event_store_forever.rs` allows only the store's own files (append, query, migrations) to name the event tables. Any other production file that names them fails, however the statement is spelled. In those files, SQL with comments, quotes, brackets and schema prefixes removed may not drop the triggers; alter, rename, drop or rebuild the tables; delete from, update, or replace rows in them; or copy them. No production file may make the schema writable. At run time, the test checks that the database refuses updates and deletes of both tables, and that all six triggers (no update, no delete and no replacing insert, on each table) exist after every migration has run. `crates/tammad/tests/threads.rs` (`removing_a_project_keeps_every_event_of_it`) checks that `project.remove` leaves every event of the project in place.

## 2. CQRS, replay, and the scrubber

Reducers are pure and versioned. The event store records time, policy decisions, input versions, and effect results required by the fold. A projector receives persisted values and sequence order and performs no I/O, implicit clock reads, or model calls. Normal writes update only affected projections. A migration rebuilds into shadow generations, catches up through the serialized writer, and swaps the generation at an exact head. An unsupported event version prevents the affected reducer from advancing past that event.

- `event.query` filters by scope, event type, and exclusive `after_seq`, with an optional fixed inclusive `through_seq`. Use keyset paging and return at most 128 events per page, also constrained by the frame size.
- `replay.stateAt` validates scope and target seq, selects the nearest compatible checkpoint at or before the target, then folds matching events through that seq. A cold fold starts at genesis. Historical reads never enqueue effects or move the live cursor.
- `replay.timeline` returns sequence ranges and counts, with milestone markers for workflow stages, document decisions, rollback, and checkpoint changes. Provisional checkpoint interval is 512 relevant events. Prefer indexed workflow/tag seeks and cached bins. Anchor to a fixed upper seq for each scrub session. UTC labels display time, while seq resolves ties and clock changes. Selected historical blobs may have expired.
- `sync.subscribe` atomically captures the projection state and common high-water cursor or replays a small relevant gap. Start tailing from the returned cursor, deduplicate by stream and seq, and reconnect on overflow. A 129th matching event or excess bytes triggers a fresh compact snapshot. Filtered streams advance through explicit high-water messages. PTY byte offsets use a separate epoch/cursor. Large selections hydrate lazily through bounded pages.

## 3. Typed Work Documents

The Rust registry binds each wire type and schema version to one decoder, deterministic validator, generated prompt contract, and valid and invalid examples. A build gate pins 17 entries, checks stable wire names and fixtures against shared document contracts, and type-checks every declared workflow input/output edge. A document envelope carries document, lineage, workflow, issue and repo IDs, producer role/action, parent revision and input IDs, schema version, and content digest. Each violation includes stable code, JSON Pointer, and repairable reason where applicable. Validators use bounded input, stable iteration and error ordering, and explicit reference sets passed by the caller.

| Document type | Deterministic checks beyond shape |
|---|---|
| `Findings` | Evidence references resolve, scores are in [0,1], ranking is stable. |
| `AmbiguityAssessment` | Score in [0,1], typed ambiguities, an empty list is valid for a clear assessment. |
| `Clarification` | Questions have unique IDs and open-ended form by declared type. A resolution references its questions and states the clarified requirement. |
| `Decomposition` | Unique task IDs, an acyclic dependency graph, resolvable references, and 2–8 hour estimates. |
| `Plan` | Every task has a file and test intent, dependencies resolve, and the graph is acyclic. |
| `Design` | Alternatives explain tradeoffs and the recommendation names one listed alternative. |
| `Review` | Subject and revision resolve. Issues have severity, category, and proposed action. Blocking issues forbid approval. |
| `TriageDecision` | Classifications use closed enums and reasoning is present. |
| `Diagnosis` | Ranked, evidence-linked hypotheses with bounded confidence and affected-file references. |
| `TestSpec` | Unique cases bind to known tasks and each declares one behavior and expected outcome. |
| `AcceptanceCriteria` | Stable criterion IDs map to requirements and define observable outcomes. |
| `BacklogOrdering` | Items are unique, prerequisites precede dependents, and ordering rationale is present. |
| `SprintPlan` | Tasks are assigned once and estimates fit declared capacity, with explicit dependency and carryover references. |
| `TestPlan` | Cases map to criteria or risks and specify execution method and evidence. |
| `ThreatModel` | Threats reference declared assets/boundaries and mitigations or explicit risk decisions. |
| `UxSpec` | Flows reference known screens and specify empty, loading, error and accessibility behavior where applicable. |
| `Prose` | Bounded Markdown body and an audience tag. The envelope carries provenance while the contents remain prose. |

Git retains source code. Reviews can reference a Git checkpoint/diff through the same subject contract. Human judgment evaluates evidence, completeness and tradeoffs beyond the executable rules.

## 4. DocumentLifecycle and restart

| Stage | Durable transition |
|---|---|
| Produce | Record an effect intent for the pinned inputs and producer role/action. A successful result creates the next immutable revision. |
| Validate | Validate that revision deterministically. Return structured violations to a bounded repair turn. Exhaustion yields `ValidationExhausted`. |
| Review | Single or panel reviewers produce the unified Review against the precise revision digest. Aggregate using recorded policy and membership. Missing or irreconcilable evidence yields `ReviewUndecidable`. |
| Revise | Bind notes and validated inputs to a fresh revision. Revalidate and rereview. Revision exhaustion yields `RoundsExhausted`. High ambiguity yields `AmbiguityAboveThreshold` or opens clarification under policy. |
| Accept | Always persist an acceptance request and bookmark. The resident orchestrator consults current acceptance rules and dial 70–100, resolving where authorized or routing to the local Task View. The writer enforces approval scope, the blocking-review invariant, and Action Catalog floors when the response commits. |
| Complete / escalate | Update the accepted lineage and schedule the next stage atomically, or record a typed escalation with document, review, evidence, and attempt lineage. Reject and cancel are explicit outcomes. |

Bookmark identity is derived from workflow ID, generation, gate, subject/revision, and attempt using an unambiguous encoding. Persist stable request ID and the expected response schema. Accept a typed response only from the authenticated authorized principal. The first valid response consumes the bookmark and commits its transition, receipt, and any next effect together. Stale revision, generation, expiry, or concurrent different responses conflict. Identical retried commands return the stored receipt.

On restart, recover WAL, read active workflow position and latest accepted lineage in scope, then fold the relevant tail if necessary. Reuse produced drafts pending validation, validated drafts pending review, reviews pending revision, and existing open bookmarks. Reconcile dispatched effects via the durable attempt fence. A newer definition may resume old work through an explicit state migration or the retained definition version. If neither works, suspend with an actionable version mismatch. The structural test enumerates workflow definitions to assert each wait uses the canonical bookmark path and each effectful stage declares a durable resume key. [Tamma Epic 39 resumability standard](../../../Tamma/docs/stories/epic-39/resumable-workflow-standard.md)

## 5. ADL, local agent execution, and operations

An ADL run chains issue selection and triage → context/research and ambiguity assessment → clarification if required → decomposition/design/plan → task and test generation → local Git worktree execution/TDD → local build/test verification & bounded diagnosis/retry → diff and criteria review → PR creation → remote CI check watch → merge gate. Unlike Tamma SaaS (which dispatches agents to ephemeral GitHub Actions / cloud CI workers via `tamma-worker.yml`), **every TammaDesktop agent role and parallel fan-out subagent executes directly on the local machine** inside `tammad`-managed Git worktrees using local personal-subscription CLI/ACP/BYOK provider adapters (`tamma-providers`), local PTYs (`tamma-pty`), and local build/test caches—bounded by configurable machine CPU/RAM/provider-account concurrency caps. Remote CI is used strictly for post-push PR validation checks watched via `tamma-connectors`, never as the agent runtime.

Each stage declares document inputs and output, checkpoint or bookmark behavior, and allowable effects. Project settings pin a definition version. Scheduled runs use a unique schedule ID and due instant so restarts do not dispatch the same occurrence twice. A resident orchestrator routes decisions and proposes actions through authenticated tools. The workflow scheduler remains the deterministic execution owner and calls local provider/tool adapters outside SQLite transactions.

Release verification uses a real WAL store, failure injection before/after commit and effect launch, DCB write-skew and first-event races, duplicate decisions after restart, and snapshot/live catch-up at the same head. Compare a 100k-event incremental projection with genesis replay and checkpoint-assisted historical reads. Record replay timings and memory with D2's CI harness. Prove a killed ADL fixture skips accepted stages and resumes the same pending approval.
