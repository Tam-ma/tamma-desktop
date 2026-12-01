# One Tamma orchestrator per project

**Status:** Approved design
**Date:** 2026-11-30
**Baseline:** `1014973`
**Audience:** Tamma daemon, provider, Desktop, CLI, Saqr, and Tamma Brain implementers

## 1. Decision

Each project gets one durable Tamma orchestrator. It has its own identity, mailbox, model choice, autonomy dial, decisions, triggers, and completion state.

The user sees the name **Tamma**. Internal code and this document may use `orc` and `orchestrator`. New user-facing text must not use `orc`, `orc_`, or `orchestrator`.

An idle orchestrator costs nothing. There is no resident model loop and no model call at daemon boot. A trigger creates work. A workflow builds a prompt. Only then does the project's chosen model run.

The main changes are:

1. Replace the singleton with one orchestrator per project.
2. Let Tamma talk with the user and the project's sub-agents through five channels: `chat`, `agent`, `steer`, `trigger`, and `peer`.
3. Use one decision module for local workflows, Tamma Brain workflows, provider approvals, peer requests, and completion.
4. Replace policy overrides with one product-owned action-level matrix and one project dial from 0 to 100.
5. Show **Needs you** only in project scope. The project list shows each project's open count.
6. Add a closed built-in MCP toolkit. Every tool maps to exactly one matrix `action_id`.
7. Let project orchestrators communicate locally and over Saqr desktop-to-desktop pairing. The receiving project remains in control.

## 2. What changes from today's code

The current implementation is a useful base, but its scope is different:

- `orc_state` enforces `id = 1`. `ensure_orc` reads and writes that row, and chat counters update it globally (`crates/tamma-workflows/src/db.rs:203-212`, `crates/tamma-workflows/src/orc.rs:74-107`, `crates/tamma-workflows/src/orc.rs:1040-1045`).
- `orc_messages` already has `project_id`, which makes a lossless mailbox split possible. Its index is also project-scoped (`crates/tamma-workflows/src/db.rs:213-226`).
- The three current channels are `chat`, `acceptance`, and `steer` (`crates/tamma-workflows/src/orc.rs:3-16`). Acceptance opens a durable bookmark and is routed immediately by fresh policy (`crates/tamma-workflows/src/lifecycle.rs:1050-1118`, `crates/tamma-workflows/src/lifecycle.rs:1121-1191`).
- The model has a closed JSON-line tool gateway. It is not yet the built-in MCP toolkit in this design (`crates/tamma-workflows/src/orc.rs:110-173`, `crates/tamma-workflows/src/orc.rs:411-431`, `crates/tamma-workflows/src/orc.rs:998-1034`).
- `ChatModel` is one port in the shared `Ports` struct. `HubChat` supplies the project ID and the `orchestrator` role, but not a per-project model object (`crates/tamma-workflows/src/service.rs:57-69`, `crates/tamma-workflows/src/ports.rs:899-1002`).
- Provider chains already support project-and-role scope. The most specific chain wins. The Roles UI maps chat to the `orchestrator` role (`crates/tamma-providers/src/chains.rs:1-7`, `crates/tamma-providers/src/chains.rs:130-160`, `crates/tamma-providers/src/chains.rs:327-338`, `apps/desktop/src/lib/config/settings-routing.ts:6-16`). Reuse this store. Do not add another account or model setting.
- Governance is global. It allows a dial from 70 to 100, per-document overrides, group overrides, action overrides, and extra floors (`crates/tamma-workflows/src/governance.rs:15-24`, `crates/tamma-workflows/src/governance.rs:525-618`). The single stored policy row mirrors that scope (`crates/tamma-workflows/src/policy.rs:24-56`).
- Unknown actions are currently denied. They must instead escalate (`crates/tamma-workflows/src/governance.rs:761-813`).
- Provider approval scope checks already reject unsafe paths, unsupported commands, sandbox escapes, and ambiguous shell syntax. Jev can promote a local allow to ask, but cannot promote ask to run (`crates/tamma-providers/src/approvals.rs:19-185`, `crates/tamma-providers/src/approvals.rs:462-558`). Keep that scope guard and the tightening rule.
- The current generic Jev state can contain request text, plan summaries, tool arguments, and review comments. The new orchestrator reasoner must not reuse that input shape (`crates/tamma-decide/src/lib.rs:114-147`).
- The scheduler already deduplicates occurrences and supports cron, file, Git, and webhook triggers (`crates/tamma-workflows/src/schedule.rs:1-13`, `crates/tamma-workflows/src/schedule.rs:181-199`, `crates/tamma-workflows/src/db.rs:228-257`). Extend it instead of building a second scheduler.
- Tamma already has a stdio MCP server with bounded schemas, tool profiles, redaction, and per-session config files (`crates/tamma-mcp/src/lib.rs:1-16`, `crates/tamma-mcp/src/lib.rs:249-335`, `crates/tamma-providers/src/mcp_config.rs:1-7`, `crates/tamma-providers/src/mcp_config.rs:96-160`).
- Desktop consent already verifies a per-start attestation and the kernel-reported Desktop executable. Ordinary local peers are treated as agents (`apps/desktop/src-tauri/src/native_consent.rs:1-15`, `crates/tammad/src/ipc/native.rs:30-49`, `crates/tammad/src/ipc/native.rs:161-175`). In contrast, `governance.dial.set` currently accepts any principal passed by IPC (`crates/tammad/src/ipc/workflows.rs:51-90`, `crates/tamma-workflows/src/policy.rs:151-224`). Step 1 closes that gap.
- Brain already returns compiled step directives and typed pauses. It does not own local execution (`crates/tamma-brain-client/src/protocol.rs:1-10`, `crates/tamma-brain-client/src/protocol.rs:187-230`, `crates/tamma-brain-client/src/protocol.rs:404-485`). Its current `/v1/orc/decide` response selects a provider and model. The new Elsa contract must leave the project's model choice local (`crates/tamma-brain-client/src/protocol.rs:566-602`).
- Saqr already supplies SAS, device keys, Noise IK, route fencing, sealed offline envelopes, receipts, and revocation. Its current roles and envelope purposes are phone-to-host and host-to-phone (`crates/tamma-saqr/src/lib.rs:1-19`, `crates/tamma-saqr/src/noise.rs:1-18`, `crates/tamma-saqr/src/sealed.rs:1-21`, `crates/tamma-saqr/src/sealed.rs:42-75`). Desktop-to-desktop roles and a peer method family are new work, not existing behavior.

## 3. System shape

```mermaid
flowchart LR
    U[User] --> C[chat channel]
    A[Project sub-agents] --> G[agent channel]
    S[Direct steering] --> M[steer channel]
    W[Watchers and wake-ups] --> T[trigger channel]
    P[Other project orchestrators] --> R[peer channel]

    C --> O[This project's Tamma orchestrator]
    G --> O
    M --> O
    T --> O
    R --> O

    O --> F[Local or Elsa prompt workflow]
    F --> L[Project Chat model]
    L --> D[Shared decision module]
    D --> X[Closed tools and workflow commands]
    D --> N[Needs you in this project]
```

There is one logical orchestrator per project, not one provider process per project. Durable state lives in SQLite. A per-project FIFO worker starts only when work exists. Separate projects may run concurrently within daemon-wide provider and resource limits. No idle worker holds a model session open.

A model response is never authoritative state. A committed workflow result, decision receipt, or tool receipt is authoritative.

## 4. Channels and triggers

### 4.1 Channels

| Channel | Carries | Does not carry |
| --- | --- | --- |
| `chat` | User messages, Tamma replies, and user-originated work requests | Sub-agent approvals or peer messages |
| `agent` | Tool approvals, help requests, failures, and plan/review/merge decisions | Direct user chat |
| `steer` | Ordered mirrors of direct sub-thread steering | A model turn by itself |
| `trigger` | User, agent, watcher, cron, and one-off wake-up inputs | Arbitrary execution outside a prompt workflow |
| `peer` | Requests and replies from another project's orchestrator | Dial changes, policy writes, or human attestations |

Acceptance is no longer a separate channel. A plan acceptance becomes an `agent` plan decision. A document or code review acceptance becomes an `agent` review decision, with its original `documentType` retained. A merge gate becomes an `agent` merge decision.

A steer mirror remains silent. It becomes visible to the next relevant prompt. It does not wake the model merely because a mirror was recorded.

### 4.2 Trigger flow

Every trigger follows the same path:

1. Ingress authenticates the source and assigns a stable dedupe key.
2. The daemon appends a `trigger` message and, where applicable, an occurrence in one workflow-database transaction.
3. The trigger selects a registered prompt workflow.
4. The workflow builds a `PromptDirective`.
5. The orchestrator executes the prompt with the project's Chat model.
6. Proposed actions enter the shared decision module.
7. The daemon commits the reply, decision, effect request, and outbox events as applicable.

The supported ingress kinds are:

- user requests;
- sub-agent requests;
- GitHub issue and alert watchers;
- file watchers;
- cron schedules; and
- one-off wake-ups.

Existing Git and generic webhook schedules remain supported through the same occurrence ledger. A watcher query contains no credential. Connector authentication stays in the connector's existing store.

## 5. One engine contract, two workflow sources

The engine is workflows plus an LLM. The workflow chooses and shapes the task. The LLM reasons and replies. The decision module governs actions.

Both workflow sources produce the same internal `PromptDirective`:

```text
PromptDirective {
  directive_id,
  workflow_id,
  workflow_version,
  project_id,
  work_id,
  prompt_text,
  allowed_action_ids[],
  response_schema,
  expires_at,
  idempotency_key
}
```

The daemon validates the directive before use. Unknown fields, unknown actions, an expired directive, a project mismatch, or a `governance.*.set` action rejects the directive. Brain output receives the same validation as local template output.

### Tamma AI off

- Built-in local workflows use versioned prompt templates.
- Prompt assembly and tool execution stay on this computer.
- No Brain call is required.

### Tamma AI on

- Elsa orchestrator workflows in Tamma Brain produce the same `PromptDirective`.
- Agent workflows can emit an orchestrator trigger request. That request enters the local `agent` or `trigger` channel and starts a new prompt workflow. It cannot directly execute a local effect.
- The local project chain still selects the account and model. Elsa does not select a different orchestrator account or model.
- A Brain pause becomes an `ai_pause` decision. The shared module may automatically choose `respond` when that action is within the dial. Otherwise it opens **Needs you**.
- Brain unavailability opens a retry decision. It must not silently switch engines or execute an unreviewed cached directive.

The Roles page labels the row **Chat (Tamma)**. Saving it writes a provider chain scoped to `{project, role: "orchestrator"}`. The first entry is the user's preferred account and model. Existing routing policy controls any fallback. Every model turn records the requested chain and the actual selected account and model.

## 6. The shared decision module

Place the policy-free decision types and matrix in `tamma-decide`, because both `tamma-workflows` and `tamma-providers` already depend on that crate. Keep SQLite and provider I/O outside the pure classifier.

The daemon-facing service has four logical stages:

```text
full local request
  -> classify actions and check scope
  -> deterministic matrix route
  -> fixed-choice reasoning, only when automated
  -> local response writer and durable receipt
```

### 6.1 Deterministic escalate-or-not

Each matched matrix rule supplies:

```text
rule_id, action_id, specifier_pattern, level, choice_set, matrix_version
```

`level` is an integer from 0 to 100. The internal value 101 means **always human**. It is not a valid dial value.

The route is **Needs you** when any of these is true:

- the highest required level exceeds the project dial;
- any action is always human;
- an action or matching rule is unknown;
- a compound command cannot be parsed completely;
- the independent path, workspace, sandbox, or session scope guard fails; or
- the request has no legal automated choice.

Otherwise the route is **automated**.

For multiple actions, evaluate all of them and use the highest level. One always-human action makes the whole request human. A compound shell command is split into every simple command, pipeline stage, substitution, redirection, and conditional branch that can affect behavior. The riskiest part counts. An incomplete parse is unknown and escalates. A safe-looking prefix never hides a risky suffix.

Model and Jev judgement may only tighten this result:

- automated may become **Needs you**;
- an allowed choice may become a more restrictive allowed choice;
- **Needs you** may never become automated;
- a filtered option may never be restored; and
- always-human never changes.

### 6.2 Matrix matching

The application ships one versioned matrix. Users do not edit it. Repository files, documents, Brain responses, agents, and peers cannot supply rules.

Matching follows Claude-Code-style tool and specifier patterns:

1. Normalize the action and its daemon-derived specifier.
2. Select exact `action_id` rules with an exact specifier.
3. Otherwise select the most specific matching specifier pattern for that `action_id`.
4. Otherwise use the `action_id` rule without a specifier.
5. Otherwise use the namespace fallback, if the product matrix defines one.
6. Otherwise treat the action as unknown and escalate.

Specificity is deterministic: more literal specifier characters win, then fewer wildcards, then the longer pattern. The matrix validator rejects two different rules that tie for the same input. File order does not decide the result.

Examples of specifiers are a normalized subcommand, a provider-independent tool operation, or a workflow control operation. Raw commands and paths are not matrix rule input after classification. This keeps Jev input abstract.

The matrix is an authorization layer, not a sandbox. Existing canonical-path, symlink, worktree, environment, and approval-context checks remain mandatory (`crates/tamma-providers/src/approvals.rs:24-86`, `crates/tamma-providers/src/approvals.rs:285-404`).

### 6.3 Fixed local choices

An automated decision returns one option from a closed local set. The daemon validates the option ID and its action levels before executing it.

| Decision kind | Fixed choices |
| --- | --- |
| Tool approval | `allow_once`, `allow_for_session`, `deny` |
| Plan | `accept`, `request_revision` |
| Review | `accept`, `request_revision`, `reject` |
| Failure | `retry`, `debug`, `switch_agent`, `stop_and_escalate` |
| Help request | `option_1` through `option_n`, after filtering |
| Tamma AI pause | `respond`, or **Needs you** |
| Completion | `done`, `not_done`, or **Needs you** |

Each option declares its own follow-up `action_id` values. Options above the dial or marked always-human are removed before model reasoning. If no options remain, the request escalates. A human resolving **Needs you** may choose any product-legal option, including one that required a human.

For a help request, the reasoner sees option numbers, abstract labels, action types, levels, and counts or categories. It does not see the real answer text. An option number maps to a local option ID in the audit record. The model cannot invent option `n + 1`.

`allow_for_session` applies only to the requesting sub-agent session and the exact matched matrix rule. It never becomes a project-wide or cross-session grant.

After a valid choice, a local response writer produces the real answer, revision notes, help text, or user-facing explanation. It uses the full local context and the chosen structured option. This writer may use a deterministic template or the project's model through the local provider boundary. Brain and Jev never receive hidden raw context for this step. Free text can never change the chosen option or add an action.

### 6.4 Abstract reasoning and Jev

The reasoner input is a typed `AbstractDecisionState`, not the current string-map `DecisionState`. It contains only:

- known action types and levels;
- the project dial and matrix version;
- decision kind and fixed option numbers;
- abstract option labels;
- counts and categories of evidence, failures, checks, and prior decisions; and
- terminal workflow states and structured revision numbers.

It must not contain code, command lines, arguments, paths, issue text, message text, plan prose, review prose, credentials, or free-form strings copied from those sources.

When Jev is disabled, the project's chosen model can perform the reasoner step through the same typed contract. When Jev is enabled, Jev replaces only this reasoning step. It does not replace prompt workflows, scope checks, matrix routing, response writing, execution, or audit. Invalid, missing, offline, or ambiguous Jev output falls back to the deterministic baseline and tightens only.

### 6.5 Completion and the Tam-stamp

Completion is a decision, not a prose claim by an agent.

A work item stores the user's initial ask and links every relevant workflow, agent run, trigger, message, and decision. The completion evidence bundle contains:

- the user's initial ask;
- mid-task user messages and steering;
- all prior decision choices and revision notes;
- every required member's final workflow state;
- required checks and their outcomes; and
- any open decisions or unfinished members.

The local completion workflow converts that evidence into structured requirement and check results. The decision module then chooses `done`, `not_done`, or **Needs you**. Jev may concur only when the abstract evidence is complete. It cannot infer semantic completion from text it never receives. Missing, failed, or ambiguous evidence cannot be stamped.

`done` writes a durable Tam-stamp event. The Tam-stamp is a product completion marker, not a cryptographic proof of correctness. A new requirement, late nonterminal member, failed required check, or reopened decision reopens the work item and removes the current stamp from projection. History remains append-only.

### 6.6 Audit

Every evaluated or resolved decision records at least:

```text
decision_id, project_id, action_id values, matched rule IDs,
required level, dial, matrix version, choice, reason,
reasoner, request digest, and timestamp
```

A compound request retains every action in `orc_decision_actions`, not only the winning action. Automated, human, fallback, denied, stale, and escalated outcomes all receive receipts. Full local content stays in local tables. Peer and Jev payloads use the abstract projection.

Decision state, its mailbox messages, and its outbox events commit together in the workflow database. Provider callbacks and remote sends happen after that commit with stable idempotency keys. There is no distributed transaction across the workflow, thread, provider, Saqr, and Brain boundaries.

## 7. Security and human authority

### 7.1 Typed callers, not principal strings

Replace authorization based on a caller-supplied principal string with a daemon-resolved call context:

- `Agent` for local agents, workflows, MCP calls, and ordinary local IPC;
- `Peer` for an authenticated remote project identity;
- `DesktopHuman` for the verified Desktop consent session; and
- `CliHuman` for a completed interactive CLI challenge.

Internal system effects use a separate daemon-only context. A string such as `orc:...`, `local:test`, or `device:...` is an audit label, never proof of authority.

Only `DesktopHuman` and `CliHuman` can obtain a `GovernanceWrite` capability. The capability is single-use, short-lived, bound to the project and exact request digest, and checked again by the workflow service. Agent, Peer, Brain, and internal model contexts cannot request or forge one.

### 7.2 Desktop and CLI writes

Desktop adds governance writes to the typed native-consent operations. The Rust host attaches the attestation only after the user confirms. The daemon verifies the attestation, the Desktop executable, the project, and the expected policy generation before calling the service (`apps/desktop/src-tauri/src/daemon_ops.rs:819-857`, `apps/desktop/src-tauri/src/daemon_ops.rs:2533-2551`, `crates/tammad/src/ipc/router.rs:295-301`).

CLI uses a two-call challenge:

1. `governance.dial.prepare` returns the project, old value, requested value, generation, and a short-lived challenge ID.
2. The CLI requires an interactive terminal, displays the change, and reads confirmation from the terminal device.
3. `governance.dial.confirm` consumes the challenge and performs the write.

Noninteractive stdin, JSON-only invocation, a missing terminal, a timeout, or a reused challenge fails. There is no `--yes` bypass for governance. Scripted clients may read policy but may not change it.

All write paths enforce the same rule. This includes JSON-RPC, typed Desktop operations, CLI config commands, repository config, MCP, Brain directives, Saqr methods, and internal tool calls. The dial is not ordinary layered repository configuration.

Human responses to **Needs you** use the same human-capability mechanism. An agent must not approve its own escalation. Automated responses come only from the committed decision module.

## 8. Data model

All workflow-database changes use ordered, transactional migrations. `db.rs` must stop unconditionally running the base schema and setting the latest version (`crates/tamma-workflows/src/db.rs:260-277`).

### 8.1 Per-project state and policy

Replace `orc_state` with:

```text
orc_state
  project_id TEXT PRIMARY KEY
  orc_id TEXT NOT NULL UNIQUE
  created_at TEXT NOT NULL
  boots INTEGER NOT NULL DEFAULT 0
  turns INTEGER NOT NULL DEFAULT 0
  tokens INTEGER NOT NULL DEFAULT 0
  last_provider TEXT
  last_model TEXT
  updated_at TEXT NOT NULL
```

Replace `policy` with:

```text
policy
  project_id TEXT PRIMARY KEY
  dial INTEGER NOT NULL CHECK (dial BETWEEN 0 AND 100)
  generation INTEGER NOT NULL
  updated_by TEXT NOT NULL
  updated_at TEXT NOT NULL
```

There is no JSON policy body and no override column. The matrix version is application data, not user policy. New projects start at the existing product default of 75 unless a separate product decision changes it.

Do not copy provider accounts or models into `orc_state`. Resolve the project-and-role provider chain at each turn and audit the selected route.

### 8.2 Mailbox

Keep the existing message IDs and global sequence, but use this shape:

```text
orc_messages
  seq INTEGER PRIMARY KEY AUTOINCREMENT
  message_id TEXT NOT NULL UNIQUE
  project_id TEXT NOT NULL
  channel TEXT NOT NULL
  direction TEXT NOT NULL
  kind TEXT NOT NULL
  body TEXT NOT NULL
  principal TEXT
  work_id TEXT
  dedupe_key TEXT
  correlation_id TEXT
  causation_id TEXT
  state TEXT NOT NULL
  created_at TEXT NOT NULL
  UNIQUE (project_id, channel, dedupe_key)
```

`dedupe_key` is nullable so existing chat rows remain valid. The allowed new channels are `chat`, `agent`, `steer`, `trigger`, and `peer`. Add indexes on `(project_id, channel, seq)`, `(project_id, work_id, seq)`, and `(project_id, state, created_at)`.

The global sequence preserves commit order. Per-project sequence gaps are expected and harmless.

### 8.3 Decisions and session grants

Add:

```text
orc_decisions
  decision_id TEXT PRIMARY KEY
  project_id TEXT NOT NULL
  kind TEXT NOT NULL
  subject_kind TEXT NOT NULL
  subject_id TEXT NOT NULL
  subject_revision TEXT
  session_id TEXT
  work_id TEXT
  state TEXT NOT NULL
  route TEXT NOT NULL
  required_level INTEGER NOT NULL
  dial INTEGER NOT NULL
  matrix_version INTEGER NOT NULL
  choice TEXT
  reason TEXT NOT NULL
  reasoner TEXT NOT NULL
  request_body TEXT NOT NULL
  abstract_body TEXT NOT NULL
  choice_options TEXT NOT NULL
  request_digest TEXT NOT NULL
  request_message_id TEXT
  response_message_id TEXT
  created_at TEXT NOT NULL
  decided_at TEXT
  updated_at TEXT NOT NULL

orc_decision_actions
  decision_id TEXT NOT NULL REFERENCES orc_decisions(decision_id)
  ordinal INTEGER NOT NULL
  action_id TEXT NOT NULL
  specifier TEXT
  matched_rule_id TEXT
  level INTEGER NOT NULL
  PRIMARY KEY (decision_id, ordinal)

orc_session_grants
  grant_id TEXT PRIMARY KEY
  project_id TEXT NOT NULL
  session_id TEXT NOT NULL
  subject_id TEXT NOT NULL
  matched_rule_id TEXT NOT NULL
  decision_id TEXT NOT NULL REFERENCES orc_decisions(decision_id)
  created_at TEXT NOT NULL
  expires_at TEXT NOT NULL
  revoked_at TEXT
  UNIQUE (session_id, matched_rule_id)
```

`request_body` is local-only. `abstract_body` is the only body eligible for Jev or default peer transport. `choice_options` preserves the exact legal set and number mapping used for that decision.

Existing bookmarks remain the workflow wait mechanism. A decision references the bookmark as its subject. Existing tasks remain the human projection. Add `decision_id TEXT` to `tasks` and a unique index on it. Add `decision_id TEXT` to `thread_approvals` for sub-agent help requests.

### 8.4 Work items and completion

Add in step 8:

```text
orc_work_items
  work_id TEXT PRIMARY KEY
  project_id TEXT NOT NULL
  origin_message_id TEXT NOT NULL
  initial_ask TEXT NOT NULL
  state TEXT NOT NULL
  completion_decision_id TEXT
  stamp_id TEXT
  stamped_at TEXT
  created_at TEXT NOT NULL
  updated_at TEXT NOT NULL

orc_work_members
  work_id TEXT NOT NULL REFERENCES orc_work_items(work_id)
  member_kind TEXT NOT NULL
  member_id TEXT NOT NULL
  required INTEGER NOT NULL
  terminal_state TEXT
  updated_at TEXT NOT NULL
  PRIMARY KEY (work_id, member_kind, member_id)
```

Member kinds cover workflows, agent runs, and required trigger-produced follow-ups. Mailbox and decision rows use `work_id` to include messages and decisions without duplicating their text.

### 8.5 Triggers

Reuse `schedules` and `occurrences`.

Extend the trigger JSON with `one_off`, `github_issue`, and `github_alert`. Keep `cron`, `file`, `git`, and `webhook`. `definition_id` identifies a registered prompt workflow. `input` holds its validated template inputs.

Add to `occurrences`:

```text
orc_message_id TEXT
prompt_directive_id TEXT
last_decision_id TEXT
```

The existing unique `(schedule_id, kind, source_key)` constraint remains the dedupe boundary. Existing occurrence IDs and source keys do not change during migration.

### 8.6 Peer links and Saqr

Add to the workflow database:

```text
orc_peer_links
  link_id TEXT PRIMARY KEY
  local_project_id TEXT NOT NULL
  remote_host_id TEXT NOT NULL
  remote_device_id TEXT NOT NULL
  remote_project_id TEXT NOT NULL
  remote_orc_id TEXT NOT NULL
  detail_level TEXT NOT NULL DEFAULT 'abstract'
  state TEXT NOT NULL
  created_at TEXT NOT NULL
  updated_at TEXT NOT NULL
  UNIQUE (local_project_id, remote_host_id, remote_device_id, remote_project_id)
```

A project link requires local human approval after device pairing. A paired computer does not automatically gain access to every project.

Extend Saqr additively:

```text
devices
  device_kind TEXT NOT NULL DEFAULT 'phone'
  remote_host_id TEXT
  account_subject TEXT

pairing_requests
  device_kind TEXT NOT NULL DEFAULT 'phone'
  account_subject TEXT
  local_confirmed_at INTEGER
  remote_confirmed_at INTEGER
```

`account_subject` is a stable, non-secret account identifier or keyed hash, never a seat token. Existing phone rows retain their defaults. Desktop rows require `remote_host_id`.

Add a versioned `peer` Saqr method family and a new desktop-to-desktop envelope purpose. Do not reuse the phone-only purpose byte. Bind the peer method, source and destination host IDs, device IDs, project IDs, command ID, generation, and expiry into the encrypted payload and authenticated routing data.

## 9. IPC and events

### 9.1 IPC changes

`project_id` becomes required for orchestrator and governance methods. There is no implicit global policy.

Existing methods change as follows:

- `orc.status`, `orc.tools`, and `orc.chat` require `project_id`.
- `orc.steer_mirror` retains its project binding and records `work_id` when known.
- `governance.dial.get` and `governance.policy.check` require `project_id`.
- `governance.dial.set` is replaced by the prepare/confirm human flow.
- `task.inbox` accepts a required project scope for project views. Its `pending_count` is that project's count.
- `task.respond` resolves through the shared decision service and checks the task's project and human capability.
- `orc.approve_start` becomes a decision response rather than a second approval implementation.

New service entry points are:

- `orc.agent.request` for authenticated internal sub-agent adapters;
- `orc.trigger.ingest` for watcher and scheduler adapters;
- `orc.peer.send` and `orc.peer.ingest` for the peer service;
- `orc.decision.get` and `orc.decision.respond`;
- `orc.work.get` for completion state; and
- `governance.dial.prepare` and `governance.dial.confirm`.

Internal request methods are not general local-IPC write capabilities. MCP and peer callers reach only their closed service adapters.

### 9.2 Events

New and updated events include:

- `ORC.PROJECT.RESTORED` with `projectId` and `orcId`;
- `ORC.MESSAGE.SUBMITTED` and `ORC.MESSAGE.APPENDED`, now with `channel`, `workId` when known, and project tags;
- `ORC.DECISION.EVALUATED` with the action list, required level, dial, route, matrix version, and reason;
- `ORC.DECISION.RESOLVED` with choice, reasoner, response digest, and resolution state;
- `ORC.TRIGGER.RECEIVED` and `ORC.TRIGGER.DISPATCHED`;
- `ORC.PEER.SENT`, `ORC.PEER.RECEIVED`, and `ORC.PEER.REJECTED`;
- `ORC.COMPLETION.STAMPED` and `ORC.COMPLETION.REOPENED`;
- `PROJECT.ATTENTION.CHANGED` with `projectId` and `pendingCount`; and
- `POLICY.AUTONOMY.CHANGED` with `projectId`, old and new dial, generation, and human surface.

Events use `projectId` in both payload and tags. Decision events use `decisionId` in tags. Existing `TASK.GATE.*` events remain useful for the human projection, but they no longer define routing.

Legacy `acceptance` mailbox rows and `ORC.ACCEPTANCE.ROUTED` events remain readable. Old DCB events are never rewritten. New projections understand legacy and new event versions.

### 9.3 Needs you projection

The pending count derives from unresolved decision-backed tasks in one `project_id`. This includes tool approvals, help, acceptance, Tamma AI pauses, peer requests, and completion escalations.

The project list reads a projected count, not one inbox request per project. Opening **Needs you** shows only the selected project's items. There is no flattened global **Needs you** queue or global attention total. Snoozing, pinning, or archiving a row does not change the count.

## 10. Built-in MCP toolkit

Extend `tamma-mcp`; do not add a generic `mcp.invoke` backdoor. The server name remains `tamma`. The orchestrator profile has a fixed closed toolkit that an environment variable cannot broaden.

Each tool definition contains its name, closed input schema, output schema, annotations, and exactly one matrix `action_id`. A call resolves a per-session capability, checks project scope, evaluates the matrix, and then calls the same application service used by IPC.

| Tool | Matrix `action_id` | Purpose |
| --- | --- | --- |
| `providers_list` | `platform-task:provider.catalog.read` | Redacted accounts, models, and limits |
| `agents_start` | `agent-action:subagent.start` | Start a sub-agent or thread under the current project |
| `agents_list` | `agent-action:subagent.list` | List visible sub-agents and threads |
| `agents_message` | `agent-action:subagent.message` | Send or steer a sub-agent |
| `agents_stop` | `agent-action:subagent.stop` | Stop a sub-agent or thread |
| `context_project_switch` | `platform-task:context.project.switch` | Switch only this session's project context |
| `context_worktree_switch` | `platform-task:context.worktree.switch` | Select an allowed existing worktree |
| `context_read` | `platform-task:context.read` | Read project and workflow state |
| `watch_file` | `automation:watch.file` | Watch a file or path |
| `watch_github` | `automation:watch.github` | Watch an issue or alert query |
| `wake_up` | `automation:wake.schedule` | Schedule cron or one-off wake-ups |
| `triggers_list` | `automation:trigger.list` | List watchers and wake-ups |
| `triggers_cancel` | `automation:trigger.cancel` | Cancel a watcher or wake-up |
| `peer_send` | `agent-action:thread.agent_message.cross_project` | Send an abstract peer request |
| `peers_list` | `agent-action:peer.list` | List approved project links and availability |
| `escalate` | `platform-task:escalate` | Open **Needs you** without executing the subject action |

The catalog adds these action IDs and their product levels. Read-only is an MCP annotation, not proof of safety. The matrix and service checks remain authoritative.

A project switch does not broaden the caller's runtime or interaction mode, move session grants, or select a remote project. After a switch, the destination project's dial governs each new action.

The per-session credential is bound to project, provider attempt, allowed toolkit, mode ceiling, and expiry. Only its hash is persisted. It expires with the attempt and cannot be reused by another project or sub-agent. The existing private config mechanism carries the credential without exposing it to the WebView (`crates/tamma-providers/src/mcp_config.rs:79-115`, `crates/tamma-threads/src/db.rs:327-332`).

A call that needs a human returns a typed `needs_you` result and `decisionId`. It does not execute and then report success. A human resolution may wake the waiting workflow. MCP contains no `governance.dial.set`, generic shell, arbitrary external MCP invocation, pairing approval, account credential write, or policy write tool.

### Reference shape from T3 Code

T3 Code exposes orchestration through typed MCP tools, shared schemas, and a thin service adapter. Its tool definitions show direct schema and annotation wiring (`T3 Code: apps/server/src/mcp/toolkits/orchestrator/tools.ts:75-129`). Its delegation input is bounded and carries an idempotency key (`T3 Code: packages/contracts/src/orchestratorMcp.ts:48-58`, `T3 Code: packages/contracts/src/orchestratorMcp.ts:171-203`). Provider credentials are session-scoped, and handlers call shared application services rather than provider adapters (`T3 Code: docs/orchestration-v2/orchestrator-mcp-server.md:23-28`, `T3 Code: docs/orchestration-v2/orchestrator-mcp-server.md:41-56`, `T3 Code: docs/orchestration-v2/orchestrator-mcp-server.md:479-499`).

Copy that separation. Do not copy T3 Code's broad environment-wide thread access, blocking wait model, or privilege model. Tamma's toolkit is project-scoped and matrix-governed.

## 11. Peer channel

### 11.1 Identity and pairing

Same-computer peers communicate in-daemon. They use the same envelope and authorization code as remote peers, but no network transport.

Different computers use Saqr desktop-to-desktop pairing:

1. Both Desktop sessions show the same SAS and require local human confirmation.
2. Device signing and Noise keys are bound to the pairing transcript.
3. Live sessions use `Noise_IK_25519_ChaChaPoly_SHA256` with desktop endpoint roles and a new versioned prologue.
4. Route selection uses LAN, Tailscale, Cloudflare Tunnel, then relay, with generation fencing (`crates/tamma-saqr/src/routes.rs:1-10`, `crates/tamma-saqr/src/routes.rs:175-212`).
5. Offline delivery uses sealed envelopes, expiry, dedupe, and authenticated receipts.
6. Revocation removes live sessions and makes held ciphertext undecryptable, as with phone devices.

If both ends are signed in, their Tamma account subject must match. A mismatch is a hard refusal. Account proof never replaces SAS confirmation. If either end is signed out, both local SAS confirmations are mandatory and the link is labeled as lacking account verification. Relay discovery, a route hint, or an account token alone can never add a device. There is no method for pairing or messaging other people's devices without their local pairing approval.

### 11.2 Peer requests

The default peer payload is abstract. It contains action types, levels, counts, categories, decision IDs, and terminal states. It does not contain code, commands, paths, issue text, or message text.

A local human may approve a wider detail level for a specific project link or a specific request. That grant is itself audited. An agent or peer cannot create it.

The source project's matrix governs the outbound `peer_send`. The receiving project's decision module and current dial govern every requested action. The receiving side re-evaluates held requests when they arrive, not when they were sent. A peer can never change either project's dial, matrix, policy, model chain, human capability, or session grants.

Only the closed `peer.*` method family is available. A peer request cannot call generic `task.respond`, `workflow.start`, `governance.*`, or arbitrary MCP methods. The receiver converts a valid request into a local decision and executes only the resulting local choice.

Only idempotent peer requests and replies are holdable offline. Pairing, revocation, project-link changes, detail grants, and governance writes are always local and live. Expired or stale-generation input fails closed.

## 12. Migration plan

### 12.1 Preflight and backup

1. Stop workflow, thread, and Saqr writers through the daemon's normal quiesce path.
2. Use SQLite's backup API for `workflows.sqlite`, `threads.sqlite`, and `saqr.sqlite`. Do not copy live WAL files by hand.
3. Run integrity checks on the backups and perform a restore drill in a temporary state root.
4. Record source schema versions, row counts, and the application version in the migration receipt.
5. Run migrations before accepting new mutations. Read-only status reports `migrating` or `recovering`.

A failed migration rolls back its transaction and leaves the original database active. Rollback after a successful migration means stopping the daemon and restoring the backup. An older binary must not open the migrated file.

### 12.2 Singleton to per-project

Use expand, backfill, verify, and contract steps in one daemon release:

1. Create the new per-project state and policy tables.
2. Enumerate project IDs from thread projects, workflows, tasks, schedules, and `orc_messages`. Include the explicit `default` project only if it already exists.
3. Create one new orchestrator ID per project. Do not reuse the singleton ID for every row.
4. Preserve every mailbox message ID, sequence, body, correlation, and timestamp.
5. Rewrite mailbox `acceptance` rows to `agent` decision rows. Plan documents become plan decisions. Merge subjects become merge decisions. Other accepted documents become review decisions with `documentType` preserved.
6. Backfill per-project state and policy, verify counts and uniqueness, then swap the canonical table names.
7. Update all writers before reopening IPC. Missing `project_id` on a mutation is an upgrade error, not a guess.

The old singleton's aggregate turns and tokens cannot be attributed honestly. Write its ID and totals into `ORC.MIGRATION.COMPLETED`. Start per-project counters at zero. Do not show the global total as though it belonged to every project.

### 12.3 Policy migration without widening authority

Read the old global dial and all overrides. Compute the highest migrated dial, capped by the old global dial, at which the new shipped matrix automates no action that the old effective policy did not automate.

For every action that was human or disabled under old policy, cap the migrated dial below that action's new shipped threshold. An old always-human or disabled action therefore cannot become automated because an override was removed. Always-human entries in the new matrix remain human at every dial. If the constraints conflict, choose the lower dial. The lowest result is 0.

This rule may reduce automation. It never increases it. Record removed overrides, the computed cap, and the resulting dial in the migration event. Surface a migration notice in each affected project. Do not preserve overrides in a hidden compatibility layer.

The old 70–100 values already fit the new 0–100 range. New projects use 75 by default. Remove document override arguments, group assignments, action assignments, extra floors, and policy-body writes from IPC, TypeScript contracts, CLI, and Roles/Studio settings. Unknown old fields are rejected, not silently ignored.

### 12.4 Later additive migrations

- Step 3 adds decision and grant tables and backfills open bookmarks and pending provider approvals without deciding them.
- Step 4 links existing tasks and thread approvals to decision IDs. Open acceptance gates keep their original bookmark IDs and wait state.
- Step 5 adds Saqr desktop fields and peer links without changing phone pairing rows.
- Step 7 adds occurrence links while preserving schedule IDs, occurrence IDs, and source keys. Existing in-flight workflows finish. New occurrences use prompt workflows.
- Step 8 creates work items for open user requests and links their existing workflows and decisions. Do not infer Tam-stamps for historical completed work.

Every migration tests row counts, foreign keys, uniqueness, restart during each phase, and restoration of the pre-migration backup.

## 13. Delivery order and test strategy

Each step is independently shippable behind its own contract version. A later step must not weaken an earlier security gate.

### Step 1 — Security fix

**Change**

- Add typed caller contexts and single-use `GovernanceWrite` capabilities.
- Require Desktop attestation or interactive CLI confirmation for every dial and policy write.
- Close config, MCP, Brain, Saqr, and internal-principal bypasses.
- Keep the current global schema for this focused patch.

**Tests**

- Unit tests prove Agent, Peer, Brain, and spoofed principal strings cannot write.
- Desktop host tests prove unconfirmed operations never read or attach the attestation.
- Daemon tests prove a valid attestation still fails for the wrong executable, project, digest, or generation.
- CLI tests prove piped input, `--json`, timeout, and replay cannot write.
- An end-to-end test confirms the Desktop and interactive CLI can still change the dial.

### Step 2 — Per-project data model and migration

**Change**

- Migrate state, mailbox, and policy to project scope.
- Add the 0–100 dial and project-scoped provider-chain selection.
- Require `project_id` in IPC and project events.
- Rename the Roles row to **Chat (Tamma)** and show per-project attention counts.

**Tests**

- Golden fixtures migrate a singleton with several projects, acceptance rows, and no messages.
- Property tests prove migrated automation is a subset of old effective automation for every catalog action and dial boundary.
- Restart tests exercise every migration phase and backup restoration.
- Integration tests prove two projects have different IDs, dials, model chains, messages, and counts, with no cross-project reads or writes.
- An idle-boot test proves no provider turn or token use occurs.

### Step 3 — Shared decision module

**Change**

- Add the product matrix, pattern classifier, compound-command analysis, fixed choices, abstract input, and decision audit.
- Route existing acceptance and provider approvals through it.
- Remove override resolution and the old unknown-action denial behavior.
- Keep path and sandbox scope guards independent.

**Tests**

- Table tests cover every matrix rule, exact and wildcard specificity, ties, unknown actions, and levels 0, 100, and 101.
- Parser adversarial tests cover quoting, substitutions, pipelines, redirection, conditional branches, malformed syntax, and riskiest-part selection.
- Property tests prove model output can only tighten and can never restore a filtered option.
- Choice-set tests cover every fixed option and local response writing.
- Crash tests prove a committed choice is replayed, not reevaluated into a different choice.

### Step 4 — Agent channel

**Change**

- Fold acceptance into plan/review/merge agent decisions.
- Route sub-agent tool approvals, help requests, failures, and Tamma-independent thread requests through the same module.
- Add session-scoped allow grants and revision-aware human responses.
- Replace `route_acceptance`'s direct self-accept path with the shared service while preserving bookmark waits (`crates/tamma-workflows/src/lifecycle.rs:1124-1191`).

**Tests**

- Contract tests cover each provider approval shape and each help-request shape.
- Tests prove allow-for-session cannot cross a sub-agent, attempt, project, rule, or expired session.
- Plan, review, and merge tests cover automated choice and **Needs you**, including revision notes written after the choice.
- Failure tests cover retry, debug, agent switch, and stop-and-escalate.
- Race tests cover human response versus provider timeout, stale generation, duplicate callback, and daemon restart.

### Step 5 — Peer channel

**Change**

- Add in-daemon peer routing and Saqr desktop pairing, project links, peer methods, and sealed peer envelopes.
- Enforce receiving-project decisions and abstract-by-default payloads.

**Tests**

- Reuse Noise and sealed-envelope interoperability vectors and add desktop role vectors.
- Pairing tests cover SAS mismatch, wrong account, signed-out confirmation, replay, revocation, and remote approval refusal.
- Transport tests cover route switches, duplicate delivery, expiry, stale generations, and offline receipt ordering.
- Authorization tests prove the receiving dial governs and no peer can write policy or widen detail.
- Secret-canary tests prove default peer payloads and relay logs contain no code, commands, paths, issue text, or messages.

### Step 6 — Built-in MCP toolset

**Change**

- Add the fixed orchestrator profile to `tamma-mcp` and its per-attempt project credentials.
- Map every tool to one matrix action and the shared application service.
- Replace orchestrator JSON-line tool emulation with native MCP injection where the provider supports it. Unsupported providers receive no emulated bypass.

**Tests**

- Real `initialize`, `tools/list`, and `tools/call` tests verify the exact closed schemas and annotations.
- A catalog test proves every listed tool has one valid matrix action and no governance-write tool exists.
- Credential tests prove wrong project, attempt, toolkit, mode, expiry, and token replay fail.
- Integration tests exercise provider injection, decision escalation, human resolution, and idempotent retry.
- Cross-project and prompt-injection tests prove tool output cannot grant new authority.

### Step 7 — Trigger framework

**Change**

- Route all watcher and schedule occurrences through prompt workflows and the `trigger` channel.
- Add GitHub issue/alert and one-off triggers.
- Migrate existing schedules without changing their dedupe identities.

**Tests**

- Occurrence tests cover dedupe, misfire, overlap, one-off expiry, and crash after claim but before dispatch.
- Watcher fixtures cover GitHub issue and alert changes, file changes, cron, and one-off wake-ups.
- Tests prove one occurrence produces one prompt directive and no duplicate model turn after restart.
- An end-to-end test starts from a file change and finishes with a governed reply or **Needs you**.
- A no-trigger soak test proves no model calls occur while idle.

### Step 8 — Completion check

**Change**

- Add work items, member links, evidence bundles, completion decisions, and Tam-stamp projection.
- Include the initial ask, mid-task messages, decisions, revisions, and final states.

**Tests**

- Fixtures cover done, not done, failed checks, open decisions, late steering, revised asks, and reopened work.
- Tests prove no stamp exists with unfinished required members or ambiguous evidence.
- Restart and duplicate-event tests prove one stable completion decision and no duplicate stamp effect.
- UI tests show the stamp only after the committed event and remove it on reopen.
- Jev-disabled and Jev-enabled runs produce the same or a more conservative result from equivalent evidence.

### Step 9 — Tamma AI Elsa contract

**Change**

- Add versioned Elsa orchestrator start, next-step, trigger, pause, and response DTOs that produce `PromptDirective`.
- Keep provider and model selection local.
- Route Brain pauses and agent-workflow trigger requests through the shared module.

**Tests**

- Schema tests reject unknown actions, unknown fields, project mismatch, expired directives, and governance writes.
- Contract tests run local and Elsa directives through the same decision fixtures.
- Brain tests cover pause response within and above the dial, agent-trigger fan-in, replay, and restart.
- Privacy tests prove no repository files, provider credentials, device keys, or hidden peer detail cross the Brain boundary.
- Outage tests prove no silent local-engine fallback and no execution of stale cached directives.

### Step 10 — Jev reasoning replacement

**Change**

- Implement Jev behind the typed abstract reasoner contract.
- Keep prompt workflows, local response writing, matrix routing, and execution unchanged.
- Reject every raw-text field at serialization and transport boundaries.

**Tests**

- Serialized-request canaries prove code, commands, paths, issue text, messages, and revision prose never reach Jev.
- Option tests prove above-dial options are absent and returned option numbers map to the original local choices.
- Fault tests cover offline, malformed, ambiguous, oversized, and prompt-injected responses.
- Differential tests prove Jev can only match or tighten the project-model and deterministic baselines.
- Audit tests record reasoner, fallback, input digest, and final choice without raw sensitive input.

## 14. Main risks and controls

**Migration widens authority.**
Control: compute a no-more-permissive dial, reject old override fields, and run exhaustive migration properties.

**A caller forges human authority.**
Control: daemon-resolved caller types, kernel-verified Desktop consent, interactive CLI challenges, and service-side single-use capabilities. Principal strings are audit data only.

**Compound-command parsing misses a risky action.**
Control: product-owned grammar, complete-parse requirement, riskiest-part selection, and unknown escalation. The existing independent scope guard remains.

**One project reads or acts in another.**
Control: required project IDs, project-scoped credentials and queries, destination-dial evaluation, and cross-project integration tests.

**A remote peer becomes a general control plane.**
Control: SAS and device keys, explicit project links, a closed peer method family, abstract payloads, receiving-side decisions, and no peer governance methods.

**A model response executes stale or duplicate work.**
Control: durable decisions, expected revisions and generations, stable idempotency keys, post-commit effects, and crash-race tests.

**Local and Elsa engines drift.**
Control: one validated `PromptDirective`, one decision module, shared contract fixtures, and no Brain-selected orchestrator model.

**Jev receives sensitive context.**
Control: a separate typed abstract state with no raw-text fields, serializer canaries, and transport-boundary tests.

**A completion stamp becomes a false guarantee.**
Control: evidence-based decisions, required terminal members, durable events, and reopen on late changes. Product copy does not call it a proof.

**Cross-database effects look atomic when they are not.**
Control: commit decision state first, use stable receipts for later effects, and reconcile uncertain outcomes rather than choosing again.

## 15. Release gate

The design is complete only when this scenario passes with Tamma AI both off and on:

1. Two projects have different Chat models and dials.
2. A user starts work in project A. A sub-agent requests a tool approval and a plan decision.
3. A file watcher and a GitHub issue watcher trigger separate prompts without duplicates.
4. Project B sends an abstract peer request to project A. Project A's dial governs it.
5. Project A resolves a failure and completes the initial ask after a mid-task steering message.
6. Project B remains unaffected, including its messages, model choice, dial, session grants, and **Needs you** count.
7. Restarting the daemon loses no decision or occurrence and starts no idle model turn.
8. No agent, peer, Brain directive, or noninteractive CLI call can change either project's policy.

Run the focused suites for each changed package, then the repository checks that cover the final contracts:

```text
cargo test -p tamma-decide
cargo test -p tamma-workflows
cargo test -p tamma-providers
cargo test -p tamma-mcp
cargo test -p tamma-saqr
cargo test -p tammad
pnpm --filter @tamma/document-contracts test
pnpm --filter @tamma/document-contracts schemas:check
pnpm --filter @tamma/desktop test
pnpm --filter @tamma/desktop typecheck
```

## 16. References

- Current singleton and mailbox: `crates/tamma-workflows/src/orc.rs`, `crates/tamma-workflows/src/db.rs`.
- Acceptance and decision waits: `crates/tamma-workflows/src/lifecycle.rs`, `crates/tamma-workflows/src/tasks.rs`.
- Current governance and provider approval guards: `crates/tamma-workflows/src/governance.rs`, `crates/tamma-workflows/src/policy.rs`, `crates/tamma-providers/src/approvals.rs`.
- Project model routing: `crates/tamma-providers/src/chains.rs`, `apps/desktop/src/lib/config/settings-routing.ts`.
- Existing MCP and private session configuration: `crates/tamma-mcp/src/lib.rs`, `crates/tamma-providers/src/mcp_config.rs`.
- Saqr transport: `crates/tamma-saqr`, `docs/architecture/MOBILE-REMOTE-AND-E2EE-RELAY.md`, `docs/spec/MOBILE-TRANSPORT.md`.
- Brain protocol: `crates/tamma-brain-client/src/protocol.rs`.
- T3 Code repository: `docs/orchestration-v2/orchestrator-mcp-server.md`, `apps/server/src/mcp/toolkits/orchestrator/tools.ts`, `apps/server/src/mcp/OrchestratorMcpService.ts`, `packages/contracts/src/orchestratorMcp.ts`.
