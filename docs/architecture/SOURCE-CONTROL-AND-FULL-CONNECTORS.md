# Local Source Control, Multi-Forge PR/CI, and Full Issue Tracker Connectors

Status: drafted

## Scope and Authority

`tammad` owns connector accounts, durable command receipts, the SQLite WAL cache and background workers. Desktop, CLI and mobile use the same authenticated command and subscription contracts. Git owns refs and worktree registration, forges own PR and CI facts, trackers own their native entities, and the local document lifecycle plus the bound repository own accepted Tamma specifications. Replay rebuilds local projections without performing external effects. [Product specification](../spec/PRODUCT-SPEC.md) · [System design](SYSTEM-DESIGN.md) · [Event sourcing and workflows](EVENT-SOURCING-AND-WORKFLOWS.md) · [Epic D8](../stories/epic-D8/README.md)

## Connector SDK and Identity

`crates/tamma-connectors/` contains protocol-neutral identity, capability and error types, connector registry, adapters, vault port, scheduler and projection/outbox ports. `tamma-git` retains system Git, checkout locking and checkpoint attribution. The daemon supplies an authenticated caller, project, binding generation, command ID and policy decision to effect handlers. Clients receive redacted capabilities, receipts and state.

| Port | Operations |
|---|---|
| `ForgeConnector` | Discover repository and effective capabilities, page PRs and review threads, create/update PR, read merge readiness, post/reply/resolve review, list checks, stream or fetch log chunks, rerun check, merge with head precondition, reconcile changes |
| `TrackerConnector` | Discover org/team/site and field metadata, enumerate typed entities and edges, apply typed mutations with preconditions, reconcile changes, negotiate document CRUD and attachment transfer |
| Shared services | Vault access, account-scoped transport, pagination, retry classification, periodic reconciliation, event ingress, capability discovery |

An operation's capability is the intersection of adapter API version, installed features, authenticated scopes, resource permissions and binding policy. Report readable/writable support independently, with a reason and observation time. Expose unsupported, denied, expired, stale, conflict, throttled and uncertain outcomes as typed errors. Refresh capabilities after credential or metadata changes and recheck permissions for effects. Keep provider payload schema version and namespaced extensions alongside typed fields so unknown options survive round trips.

Account identity is provider + normalized origin + stable authenticated principal + installation or tenant scope. Resource identity adds provider-native org/repository/team IDs and external entity ID. A project can bind separate forge, tracker and publication accounts. An explicit project binding wins over an explicitly selected matching org default, which wins over an unambiguous user selection during setup. Resolve the effective binding to a durable ID and generation before queuing an effect. Missing or ambiguous bindings require selection. Relinking quarantines pending intents from the previous generation. Resolve Git fetch/push URLs separately, including fork ownership, and verify the repository against the binding before use. Remote display names and issue keys are aliases.

Use authorization code with PKCE S256 and state where supported, with a one-shot loopback or registered callback. Provider-required confidential exchanges use a registered broker when needed. Keep client secrets out of binaries. Store PATs, refresh tokens, GitHub App private keys and SSH secrets or references in macOS Keychain, Windows Credential Manager or Linux Secret Service. Derive short-lived installation tokens on demand. Bind SSH agent identities or isolated SSH config to the selected account and verify host keys. Supply HTTPS credentials through an account-scoped helper or GCM context with verified host, path and account isolation. Ignore ambient credential fallback for managed effects. Stage vault replacements before committing the new credential generation, serialize refresh per principal, and invalidate leases on disconnect. SQLite contains opaque handles only. Redact OAuth callbacks, signed log URLs, attachment URLs and secret material from IPC, events and logs.

## Cache, Effects and Sync

| SQLite table | Identity and invariants |
|---|---|
| `connector_accounts` | Account ID, provider/origin, principal, installation, vault reference, generation and auth status |
| `project_bindings` | Project or org scope, purpose, account ID, remote IDs, generation and approved publication mapping |
| `cached_prs` | Account and repo scoped remote ID, head/base OIDs, review summary, source version, observed time, tombstone |
| `cached_ci_checks` | PR/head, provider run/job/check ID and attempt, required flag, status and bounded log artifact reference |
| `cached_tracker_entities` | Account, tenant, kind and external ID, source version, typed fields, searchable text, tombstone. Indexed edge projection stores source, target, type and scope |
| `sync_cursors` | Per account/resource/stream cursor, bootstrap state, watermark, last successful sync and next eligible reconciliation |
| `outbox_mutations` | Command ID, actor, action, binding generation, target, payload digest, precondition, lease, retry state and receipt |

Update a page, its indexes and its cursor in one transaction. Bootstrap and reconcile with bounded pages, an overlapping update watermark and stable IDs for deduplication. For streams without reliable ordered deltas, refetch changed IDs and rotate scoped inventories. Apply deletes from validated events or completed authoritative inventory sweeps. Keep existing rows through failed or partial GraphQL pages. Index account/scope/state and pagination keys and use scoped full-text search. Target p95 under 20 ms for cached PR/check, issue filter and search pages with 100k tracker entities, 10k PRs and concurrent sync on release reference hardware. Measure SQLite query and decode, report IPC/render separately, and return cached data immediately with hydration, freshness and coverage metadata.

Durably admit a mutation and its audit event before dispatch. Recheck Action Catalog, current binding generation and resource preconditions when dequeued. After remote acknowledgment commit cache, terminal receipt and event together. Outbox leases serialize conflicting writes per entity and survive daemon restarts. Use provider idempotency when supported. Otherwise recover using a stable correlation marker or lookup of a uniquely identifiable result. After ambiguous dispatch without positive reconciliation, mark uncertain and require inspection before retry. Do the same for merges and reruns. Back off retryable failures with jitter, provider reset and Retry-After. Hold auth failures until reauthorization and present conflicts with the remote observation.

Budget by effective provider quota principal, including shared limits across local account aliases. Linear uses request, endpoint and hourly complexity buckets, explicit page sizes and an estimator capped at 10,000 per query. Split nested fan-outs into child streams and track reported complexity. GitHub accounts for GraphQL points, REST resource buckets and secondary limits separately. Reserve capacity for foreground refresh and merge preflight and defer bootstrap ahead of active work. [Linear rate limiting](https://linear.app/developers/rate-limiting)

Webhook ingress accepts signed HTTPS deliveries through an opt-in Cloudflare Durable Object relay or a local tunnel. Verify provider authentication over raw bytes and freshness at ingress, dedupe delivery IDs and bind the subscription to account and tenant. The relay forwards a minimal authenticated invalidation envelope with sequence/expiry to the outbound-connected daemon and retains a bounded backlog. Keep API tokens and document bodies local. Tunnel mode verifies signatures in the daemon. Acknowledge after durable ingress and verify scope again before fetching canonical data. Startup, backlog gaps, missed deliveries and uncovered entities schedule coalesced bounded repair jobs. No webhook permission is required to use cached reads and adaptive reconciliation. [Linear webhooks](https://linear.app/developers/webhooks)

## Local Git and Multi-Forge Execution

`worktree_handoff` resolves the intended base to a full OID and records intent, path, branch, workflow and ownership generation before Git I/O. Use explicit base first. For independent work use the configured origin/default branch with `startFromOrigin`, fetching that exact tracked ref before resolution. For local-only repositories use the local default. For unpublished dependencies and stacks choose the local parent ref with `startFromOrigin=false`. Fetch failures surface before checkout. An explicit ref with incompatible refresh semantics yields a resolution error. The caller can attach an existing registered checkout after identity and ownership checks. Dirty paths stay in place. An explicit checkpoint/transfer operation can carry staged, unstaged and eligible untracked data after preview and validation. Never silently stash, reset, force-move or prune a dirty or foreign checkout. D2 owns common-directory locking, checkpoint refs and attribution for incoming changes. [T3 worktree service](../../../t3code/apps/server/src/mcp/WorktreeMcpService.ts)

Each stack node records repo/fork, branch ref, expected tip, parent node, intended base ref and optional PR identity. Reject cycles and stale graph generations. Create PRs root-first with each child targeting its parent branch. In a stack merge, refresh each leg after its parent lands, retarget and reconcile the child against the landed base, and require fresh head/check/review observations. Squash/rebase parents can require a planned restack. Stop on a conflicted or externally rewritten leg and preserve committed progress. Restacks and force-with-lease pushes have separate approvals and observed ref preconditions.

| Forge | Planned adapter | Negotiation boundary |
|---|---|---|
| GitHub | PR REST/GraphQL, review threads, Actions runs/jobs, checks, installation events | Job rerun applies to supported Actions jobs. External checks remain linked to their provider |
| GitLab | Merge Requests, discussions, pipelines/jobs and project hooks | Discover merge strategy, head guard, pipeline/job retry and discussion resolution for installed version |
| Gitea/Forgejo | Pulls, reviews, status/Actions surfaces and hooks | Probe each product/version independently for log access, review resolution, rerun and guarded merge |
| Bitbucket | Pull requests, inline comments/tasks, build status and Pipelines on supported Cloud scopes | Detect Cloud separately from Data Center and expose only confirmed server-specific actions |

PR link/unlink and watch/unwatch are durable, idempotent workflow associations. Watches survive client exit. Webhooks invalidate precise resources and one keyed scheduler coalesces refresh across workflows. Without events, schedule one adaptive timer per resource class with jitter, backoff and terminal-state quiescence. Watches emit durable deltas for review decisions, check changes and readiness. CI log readers bind to run/job/attempt and stream bounded chunks from provider offsets where available. For snapshot/download providers use bounded snapshots with explicit reset/truncation markers and wait for a scheduler notification before refreshing. Redact and bound retained output. Rerun the selected job only when supported and preserve old attempt history.

Inline actions bind path, side, hunk position and reviewed head/base to native comment coordinates. Mark stale anchors on push and require deliberate re-anchoring for new comments. Reply/resolve by native thread IDs and reconcile server state. Store AI review guides as local versioned artifacts keyed by PR/head/base, with evidence paths and unresolved findings. Invalidate on commit change and gate any external publication. Guides cannot count as provider approval. [T3 PR toolkit](../../../t3code/apps/server/src/mcp/toolkits/pullRequests/tools.ts)

Merge readiness combines draft state, conflicts, current required checks, provider approval rules and dependencies. Bind the user/policy decision to target, expectedHeadSha, base, strategy and evidence revision. Refresh before execution and send the expected head as a server-enforced precondition when available. Disable managed merge if the adapter cannot enforce the head guard or if provider policy cannot be evaluated safely. Never fall back to override branch protections. Action Catalog and Autonomy Dial apply to push, merge, rerun, review publication, tracker mutation and document publishing across IPC, remote and automation. Per-action Always-Escalate rules remain in effect even when requested by a workflow. Record requested, confirmed, dispatched and terminal outcomes with correlation IDs.

## Full Linear Connector

| Dimension | T3 Code issue toolkit | TammaDesktop Linear |
|---|---|---|
| Workspace navigation | Issue list/read and thread issue links | Workspace/team directory, initiatives and projects, milestones and cycles |
| Work execution | Create issue, comment and set state | Typed issue fields, hierarchy, scheduling, directional relations, labels and workflow metadata |
| Documents and evidence | Issue-oriented tools | Project Document publishing/import proposals, issue specs, comments and attachment metadata |
| State delivery | Explicit issue operations in toolkit | Durable scoped graph cache, webhook invalidation and delta repair |

[T3 issue toolkit](../../../t3code/apps/server/src/mcp/toolkits/issues/tools.ts) · [Linear GraphQL API](https://linear.app/developers/graphql)

Linear workspace maps to Organization. Persist native UUIDs, ordered membership edges and timestamps separately from display keys. The graph below describes normalized relationships. Use pinned provider schema fixtures to validate concrete operation documents and negotiate permissions for each read/write.

| Nodes or fields | Edges and behavior |
|---|---|
| Workspace, Team, Member | Workspace contains teams, members and initiatives. Teams supply issue eligibility, state order, label scope and cycles |
| Initiative, Project, Project Milestone | Initiative joins projects. Projects join teams and own milestones and documents. An issue may target a milestone within its project |
| Cycle | Team-scoped current/upcoming/completed cycle with native dates and ordering. Preserve cross-team eligibility rules on reassignment |
| Issue | Team, project, optional milestone/cycle, assignee, workflow state and native priority. Preserve integer 0 none, 1 urgent, 2 high, 3 normal, 4 low |
| Parent and sub-issue | Epic is a Tamma role mapped to a native parent Issue. Keep parent ID and ordered children, with cycle prevention and remote validation |
| Workflow State | Team-owned state ID, name, category and order. Validate transitions against current team metadata |
| Label and Label Group | Team/workspace visibility, group/parent structure and issue membership. Preserve native IDs even for equal display names |
| Issue Relation | Store native relation ID and direction. Derive inverse blockedBy from blocks where applicable and preserve relatesTo and duplicate semantics |
| Comment and Attachment | Issue-scoped author/parent/timestamps and linked artifact metadata. Fetch bodies or files with bound authorization and size limits |
| Project Document | Project ID, document ID, title, body, author, version observation, links and archive status. Subscribe to document events and reconcile project content |

Hydrate topology and metadata before deep issue pages, then hydrate children and edges through bounded independent streams. Use webhook invalidation for supported resources and scoped repair for milestones, states and other uncovered metadata. Provide read/write round trips for native supported operations across the graph with explicit scope or permission errors. Preserve remote fields outside mutation intent.

## Bidirectional Publishing

The D4 registry governs all 17 types: Findings, AmbiguityAssessment, Clarification, Decomposition, Plan, Design, Review, TriageDecision, Diagnosis, TestSpec, AcceptanceCriteria, BacklogOrdering, SprintPlan, TestPlan, ThreatModel, UxSpec and Prose. Every type can publish an approved revision to a Linear Project Document through a deterministic Markdown renderer with document ID, type, schema version, revision hash and repo permalink. Publish story specs via bound issue links or an explicitly managed description section that preserves human-authored text. Keep private sections excluded according to project policy. Normalize rich-text/Markdown differences and present unsupported formatting as a visible preview loss. Keep structured fields and canonical source in the repository.

Persist publication mapping by project/account/document ID and target. Store last common canonical revision, rendered digest, observed remote version/body hash and operation ID. Before dispatch verify the accepted local revision and compare the current remote snapshot. Publish only against the expected observation, using provider CAS when available. Without CAS, fetch immediately before and after, reconcile webhook/observation evidence, and surface uncertainty for races. Default automated publication creates new mapped documents or updates only targets with an enforceable remote precondition. Expose explicit review for writes to providers without CAS and retain observed drafts for recovery.

Inbound edits become local proposals or retained remote drafts with actor and provenance. Parse supported sections into typed edits, validate via D4 and use a three-way diff against the last common revision when both sides changed. A user can accept through the local review and repository revision workflow, keep local and republish with a fresh decision, or retain a remote fork. Never silently overwrite accepted specs or recreate deleted documents. Mark tombstones and require explicit remap or restore. Ignore echoes based on operation correlation and matching digests. Where a remote editor makes atomic overwrite prevention unavailable, present that in preview and require explicit confirmation before an in-place replacement.

## GitHub Projects v2 and Jira

| Capability | Linear | GitHub | Jira |
|---|---|---|---|
| Scope and topology | Workspace, teams, initiatives, projects and milestones | Repository Issues/Sub-issues/Milestones plus org/user Projects v2 membership, draft items and item content union | Cloud/site, project, board, epic/parent/subtask and configured issue types |
| Scheduling and sizing | Cycles and native issue estimate | Iteration and number custom fields with discovered project IDs | Boards/Sprints and context-discovered story-point field |
| Workflow and metadata | Team workflow state and native priority | Issue lifecycle and independent project single-select status plus labels, types and assignees | Available transition IDs per issue with required fields, native priorities, labels and ADF |
| Relationships and evidence | Directional issue relations, comments, attachments, documents | Sub-issues, issue comments, native relationship capabilities and project fields | Typed issue links, comments, attachments and changelog |
| Delta strategy | Webhook plus graph repair | Repo/app events plus project item/field repair when uncovered | Jira events plus updated-time JQL and board/metadata repair |

GitHub project item ID and issue ID are separate. Preserve one issue across multiple projects, typed field values and option/iteration IDs. Distinguish unset from empty and keep unknown field values intact. Jira Cloud uses REST v3 and Agile endpoints. Discover parent behavior, transitions, story-point fields and issue-link directions per project context. Preserve ADF blocks through the renderer or native payload. Treat Data Center as a separate discovered adapter target. Neither connector maps provider-native state to Linear integer priorities. Preserve native IDs and report unsupported operations. [Jira Software Cloud API](https://developer.atlassian.com/cloud/jira/software/rest/intro/) · [Jira sprint API](https://developer.atlassian.com/cloud/jira/software/rest/api-group-sprint/)

## Reuse and Redesign

| Existing foundation | Desktop design |
|---|---|
| Tamma `IGitPlatform`, GitHub mappers, typed errors and rate limiter | Port behavior and fixtures into Rust Forge/Tracker adapters. Split remote provider operations from local system Git and persist principal-scoped budget state |
| Elsa Git mediation, repo authorizer and merge target action selector | Preserve capability, repo ownership and policy checks inside local daemon dispatch. Use OS user/IPC identity and explicit bindings |
| Elsa tracker hierarchy, iteration and board projection services | Reuse hierarchy, planning and projection concepts with typed provider edges and local SQLite. Add Linear GraphQL as a dedicated adapter |
| Elsa Jira API client, credential resolver and base URL guard | Port credential-independent request and host validation concepts. Resolve secrets from the OS vault with per-site scope |
| T3 worktree, PR and issue toolkits | Use worktree base/handoff semantics and durable PR associations as behavior references. Build native tracker graphs, connector capabilities and publication ownership in Desktop |

[Tamma platform contract](../../../Tamma/packages/platforms/src/types/git-platform.interface.ts) · [GitHub adapter](../../../Tamma/packages/platforms/src/github/github-platform.ts) · [Git mediation](../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/Git/GitMediationService.cs) · [Tracker hierarchy](../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/Tracker/TrackerHierarchyService.cs) · [Jira API client](../../../Tamma/apps/tamma-elsa/src/Tamma.Api/Services/Integrations/JiraApiClient.cs)
