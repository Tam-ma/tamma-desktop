# Engineer Flow Catalog — Product Specification

**Status:** Confirmed (Owner Lawh decisions recorded: 7 decided, 6 withdrawn — `project-manager` D-3 withdrawn with owner question *"i said the orch is PM right or not?"* to clarify before Wave 6; `status-answer` + right-pane Overview added)  
**Date:** 2026-12-17  
**Epic:** D15  
**Repos:** `Tam-ma/tamma-desktop` (Desktop), `Tam-ma/tamma` (`apps/tamma-elsa`, Brain/Elsa), `Tam-ma/tamma-brain` (Gateway & Lite packs)  
**Companion docs:** [Architecture](../architecture/FLOW-CATALOG.md) · [Epic D15 Plan](../stories/epic-D15/README.md) · [Full Mode Spec (PR #856)](https://github.com/Tam-ma/tamma-desktop/pull/856) · [Model Routing Spec (PR #855)](https://github.com/Tam-ma/tamma-desktop/pull/855)

---

## 1. Purpose and Owner Rules

This spec defines **120 engineering jobs** across 6 areas (including `status-answer` across Local · Lite · Full + SaaS), fixes broken role assignments starting with `triage` (Wave 0), and follows thirteen approved owner rules:

1. **Zero hardcoded flow logic in Desktop (Full mode).** Brain (Elsa) alone owns which flow runs, forks, triggers, steps, gates, retries, and verdicts. Desktop runs steps locally, enforces execution-safety limits, and reports facts only—never source code, file paths, or secrets ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)).
2. **Narration, Stop, Intervene, Insist-never-force, and Interruption follow-up on every tier.** The orchestrator narrates flow start and every step across Local, Lite, and Full. The user can stop or intervene at any time. Important steps explain the risk and may insist, but never force. Any stop, cancel, or skip is saved as an event and followed up later—never auto-resumed (even if a related escalation resolves).
3. **Orchestrator and Jev choose the FLOW, never the MODEL.** A complex task may get a deeper flow than a simple one, but every AI turn's model comes strictly from the running role's own Settings model order ([PR #855](https://github.com/Tam-ma/tamma-desktop/pull/855)). Jev `P3` model sizing (`hub/model_size.rs`) is removed unconditionally.
4. **15 canonical roles, no grouping.** Each role used by flows has its own model list in Settings: the 12 core roles plus **`dba`**, **`scrum_master`**, and **`support`** (decided in Lawh D-2, D-4, D-5). Architecture specialties (`solution`, `domain`, `network`, `cloud`, `enterprise`) remain **skills of `architect`** (decided in Lawh D-6). Security splits by job: **security design / threat-model design → `architect`**, **security review / audit → `pentester`**, **security fixes → `developer`**. Old code roles map cleanly for stored configs.
5. **Tiers nest in purpose and grow strictly in count (`Local < Lite < Full`), decided per flow by the owner.** Every Local job has a Lite counterpart and a Full counterpart doing the same job, where each higher tier adds steps, roles, and checks (IDs and steps may differ). Per Lawh `tier-split` (D-8), the **owner decides per flow**, with `17 < 40 < 120` as the initial baseline proposal (including `status-answer`).
6. **Roles follow dynamically from each tier's flows (exact match).** Per Lawh `tier-split` (D-8), each tier's Settings → Roles shows **exactly** the roles that tier's available flows run AI turns for (`SettingsRoles(T) == Union(ai_turn_roles(flows_in(T)))`) — never hardcoded fixed role counts.
7. **Wave 0 triage rule:**
   - **Local:** `triage` is run by **`orchestrator`** ("Local, triage should be to orch" — *"because its local, and there arn't many roles and the flow is simpler, and because even in full, when agent cant decide or agents panel cant decide it will come to orch to decide, so orch is like jarvis in the movie, its your assistant and stands in your place"*). Remove `"triager"`.
   - **Lite:** add `lite-triage` run by **`product_owner`** (plus `orchestrator` bookkeeping) as a subset of Full's triage.
   - **Full:** fix `desktop-triage` (`DesktopTriagePolicy.cs`) to follow SaaS `triage-item-cycle` (`TriageItemCycleWorkflow.cs` + `RolePhaseMap.cs`): `orchestrator` (mark/labels/unmark), `developer` (`triage-context-scan`), `product_owner` (ambiguity, AC, draft), 4-role specialist panel each on its own model list (`developer`, `tester`, `pentester`, `devops`), and **the 5-role triage team drafts and votes** on `split.decompose` (Lawh D-1 decided Option A: `developer` drafts 2–8 ordered children; `product_owner`, `tester`, `pentester`, `devops` review and vote on their own model lists, majority ≤2 rounds; `orchestrator` decides on tie or no agreement).
8. **Owner review gate in Lawh (Wave 7).** Every job is reviewed one at a time in Lawh with all its tier versions shown side by side alongside a real run for each version (*"part of reviewing flows and roles for all tiers, actions need to be considered for these flows and roles"*), and confirms its per-flow tier placement. **Each job counts as done once its own Lawh item is approved** (covering all its tier versions). All 120 approved is the Epic D15 exit condition. Do not hold implementation of earlier waves for Wave 7.
9. **Open choices go to Lawh as explained decisions.** Each states the problem, a concrete example, what each option does, and a recommended pick.
10. **Orchestrator role (owner rule, verbatim):** *"to understand the orch role, its to stand in for the user, so its not to do the agents work"*. The orchestrator stands in for the person, and the automation level decides when it escalates to the person (owner: *"orch is you, what decides to escalate is automation level"*).
11. **Concurrent orchestrator flows via sub-threads (owner rule, verbatim):** *"now one thing, the orch should be able to handle multiple flows at the same time, so each flow triggered by orch is a sub thread, now this is not for nested flows"*. Per Lawh `flow-cap` (D-9), there is **no hardcoded cap** (`MAX_LIVE_SIDE_QUESTS = 4` removed); concurrency is decided by **hardware capacity or user setting**.
12. **Live status answers (`status-answer`) & Orchestrator flow selection:** Any status-shaped question about the state of work (e.g., *"is X done?"*, *"what's waiting on me?"*, *"did we decide Y?"*, *"why did the run stop?"*) **must** route to `status-answer`—never a direct answer from memory or stale PR bodies. Live sources always win over docs/PR bodies, every claim is backed by a source read in that run (computed check), and the Desktop right pane surfaces that live truth by default in its **Overview** tab (`D15-26`).

13. **Shared local flows (owner rule).** Small, mostly mechanical flows that need little or no AI-role judgment and are needed identically on every tier are **shared local flows**. Each is defined once, as a declarative flow definition kept in the internal flows repository, never in this one (`<id>/<major.minor.patch>.json`: id, version, the engine it needs, triggers with their rules, and steps that each name one primitive action and its parameters), and the local engine runs it. The app ships no definition, not even as a fallback: the host provides them from a folder (`load_dir`, then `Workflows::set_shared_flows`), filled from the flows store; with no definition for a flow, a start answers `{"skipped": true, "reason": "flow_unavailable"}`, runs nothing and records nothing, and the person sees a plain line, never an error. Tests use made-up sample flows only. They behave the same on Local, Lite and Full: they are exempt from rule 5 (tiers grow) and rule 1 (Brain owns all flow logic in Full). On Lite and Full, Tamma AI and the Lite pack call a shared flow as one step by its id and read its facts back; they never re-implement it. They are not user-editable: they change only through the flows repository, and every event a step records carries the flow id and full version (`flowId`, `flowVersion`). **Versions (owner rule):** every definition is `id@major.minor.patch`: patch is a fix, minor a compatible addition, major a change to the contract (inputs, outputs, outcomes or step ids). Each version is its own file and is never changed once published; new runs use the highest version, and a run pins the version it started with (its input's `flow_version`). Each definition also names the engine it needs, `requires: {"engine": ">=N"}`, where N is the engine API version (`ENGINE_API_VERSION`, now 2), raised whenever the engine adds or changes an action, a node kind, an event shape or the schema; a definition that needs a newer engine is refused by name, before the rest of it is read. Each definition follows the format in `crates/tamma-workflows/flows/shared-flow.schema.json` and is checked when it loads (id, a strict `major.minor.patch` version, an engine requirement this engine meets, a trigger, known primitives, parameters each primitive takes); one that fails is off by itself, with its reason and a `SHARED_FLOW.DEFINITION.DISABLED` event (a start of it is refused with `WORKFLOW.SHARED_FLOW.DISABLED`), and the others still run. A shared flow starts only through `workflow.shared.run`, which checks the trigger against the flow's list and applies its rule; a plain `workflow.start` refuses it. A run already going is answered with its status, never skipped silently. Its answer gives the run's status, the deliverable step's output (scrubbed of anything secret-looking) and each step's counts (numbers, flags and short codes such as an outcome); the steps' own outputs stay in the run. Safety floors (caps, deadlines, path safety, repo locks, fail-closed checks) stay in the code actions the flows call; a flow can ask for less than a floor, never more. SaaS will reuse the same definitions as shared Elsa sub-workflows; the mapping from this format to Elsa waits for the SaaS port, so there is no second copy to drift. Calling a shared flow by id from Tamma AI and the Lite pack, and from chat (`chat-request`), is TAM-128. Shared local flows are listed in §1.1 and have no rows in the tier tables.

### 1.1 Shared Local Flows

| Flow id | Version | Engine | Steps (primitive action → matrix action) | Parameters (defaults in the definition) | Triggers | Callers | Status |
|---|---|---|---|---|---|---|---|
| `project.repos.discover` | 1.0.0 | `>=1` | `find` (`repos.find` → `project.repos.find`, 0) → `record` (`repos.record` → `project.repos.record`, 0: Tamma's own bookkeeping, never asks) → `report` (`repos.report` → `project.repos.find`, 0) | The definition in the flows repository sets every parameter: `find`'s `roots`, `max_depth`, `skip`, `skip_case`, `descend_into_repos`, `max_entries` and `deadline_ms` (code floors: depth 6, 50 000 entries, 10 s; no links followed; a `.git` folder never searched; never outside the project folder; one entry per repository, at its main checkout, or at a live checkout when the listed one is gone; the host's Git only), and `record`'s `on_gone`. `report` says why nothing was recorded (`no_folder`, `git_missing`, `git`, `io`, `refused`, `no_registry`) | `project-added`; `project-opened` (skipped within the definition's time of a completed run whose report outcome the trigger lists: the trigger's `outcomes` list, which a trigger gives exactly when it skips, each an outcome of the last step, so a failed or limited search never holds back the next open); `person-request` | Add project (daemon, after `project.add`); Desktop on project open and "Scan again"; Lite/Full and chat by id (TAM-128) | Steps and triggers implemented (#947); off in the app until #962's store reader provides the definition |
| `status.report` | 1.0.0 ([Tam-ma/flows](https://github.com/Tam-ma/flows)) | `>=2` | Five primitives, #894's status steps as they are, each → `fs.read`, 0: `status.classify`; `status.gather` after it; `status.reconcile` after a gather; `status.answer` after a gather and a reconcile; `status.fix_stale` after an answer, asking for each edit through that edit's own matrix action. The loader refuses a definition without that order. Steps find each other by what they do, not by step id | The definition in the flows repository sets every parameter, its deliverable, and whether it needs the project's folder; a step whose parameters do not parse fails. Code ceilings: rows read per source, newest first: 200 cards, 200 runs, 300 events, 50 thread notes, 100 linked issues, and at least 1 each; 2 loop-backs to gather; 12 claims a section (the rest are counted); 300 characters a claim (a source link is never cut to less). Code floors: sources are read-only, live sources win over docs and PR bodies, every claim is checked against a source read in this run, and status runs under any id are never a source. The built-in `status-answer` uses the ceilings. Events `STATUS.ANSWER.COMPLETED` and `STATUS.STALE.*` carry `flowId`, and `flowVersion` when the run pinned one | As the definition declares; a trigger with `each_start_runs` gives every start its own run and its own input | `workflow.shared.run` only. Status questions (Orchestrator chat, Overview) still run the built-in `status-answer` | Steps implemented (#957); the switch follows, and fires the triggers. The question length joins the definition as 1.1.0 with the switch; this engine refuses a definition that sets it |
| `run.worktrees.prepare` | — | — | Which repos the run needs, base and ref per repo, origin or local start, reuse or create, layout (`<repo_id>/<workflow>` single-repo, `runs/<workflow>/<name>/` multi-repo), setup, conflict policy, cleanup and retention; primitives `worktree.create`, `worktree.reuse`, `worktree.remove`, `worktree.status` | Planned | Run start, child threads | Every run | Planned |
| Per-repo delivery | — | — | Commit, push, PR, local merge, cross-link, per repo; done only when every touched repo is delivered | Planned | Run delivery | Every run | Planned |
| Without-Git copy and apply | — | — | Copy the folder, apply at dial 25/50, keep a backup (issue #942) | Planned | Run start in a folder without Git | Every run | Planned |
| `repo.clone` | — | — | Clone a repository into the project and record it in the project's list (issue #970) | — | — | Multi-repo worktrees (#954, #955) | Planned |

### Re-Verification Against Current `main` (2026-12-17)

Checked against `Tam-ma/tamma@18cae378`, `Tam-ma/tamma-desktop@f550a1df1`, and `Tam-ma/tamma-brain@e830e81`:

| Repo | Added since 13 Dec | Verified current gaps on `main` |
|---|---|---|
| `Tam-ma/tamma` (`18cae378`) | **11** SaaS workflows: `diff-review` (41-17A), `emergency-rollback` (41-31), `exploratory-charter` (41-14), `incident-diagnosis`, `incident-postmortem`, `incident-response-plan`, `incident-response` (41-22), `standup-synthesis` (41-7), `tech-debt-item-triage`, `tech-debt-triage` (41-11), `test-plan-authoring` (41-13). Also `adr-authoring` is already startable (`ModelStartableWorkflows.cs:35`, `TenantWorkflowStartEndpoints.cs:41`), SaaS triage is startable (`ModelStartableWorkflows.cs:30`, `TenantWorkflowStartEndpoints.cs:35-36`), and `docs-task` already supports `docType=runbook` (`DocsWork.cs:32-37`). | Desktop cell exposes only **7 roots**; none of the 11 new SaaS flows is reachable from Desktop. `WorkflowSeeder.cs:81-110,181-185` seeds only 4 shared + 2 Desktop-only code workflows (plus non-Desktop disk JSON); all other CLR workflows register read-only in `Program.cs:195-211`. `BrainRole` has only 6 roles. `DesktopTriagePolicy` runs `Planner` on 7 stages and `Reviewer` ×4 on the panel. |
| `Tam-ma/tamma-desktop` (`f550a1df1`) | `adl.spec` (PR #825); sandbox verify gate (TAM-110). | Local `adl.triage` runs 1 stage on `"triager"`. `brain_exec/triage.rs:524-527` rewrites Brain's `triage.split` locally, and `triage.rs:380-385` drops the local draft on *any* negative review vote (writing `tamma:error` even on a 3–1 majority approve). `brain_exec.rs:613` extracts review votes only for `Role::Reviewer`. `tamma-brain-client/src/triage.rs` hardcodes `security` and strips `executed_role`. `WORK_ROLES` groups 15 roles into 8 buckets. Jev `P3` (`hub/model_size.rs`) still picks models. |
| `Tam-ma/tamma-brain` (`e830e81`) | Gateway passes review issues, acceptance, capabilities; Lite repairs failed done checks. | `Role` enum has only 6 roles. Lite `pack-1.1.0.json` has only 2 playbooks (`issue-to-pr`, `bugfix-fast`), violating `Local < Lite < Full`. |

---

## 2. Roles × Tier, Role × Action Policy and Legacy Mapping

Settings shows **exactly** the roles used by AI turns in the active tier's flows—**no grouping**.

### 2.1 Roles × Tier (15 Canonical Roles; Per-Tier Membership Derived Dynamically from Available Flows)

| # | Settings name | Wire ID | Baseline Local | Baseline Lite | Baseline Full | What this role owns |
|---|---|---|:---:|:---:|:---:|---|
| 1 | Orchestrator | `orchestrator` | Yes | Yes | Yes | Stands in for the user, not doing the agents' work (chat, narration, flow choice, Local triage, `status-answer` classify/answer/fix-stale, gates, escalations, scheduling, and pure bookkeeping) |
| 2 | Product Owner | `product_owner` | Yes | Yes | Yes | Clarity checks, questions, requirements, AC, scope, Lite & Full triage draft, backlog |
| 3 | Developer | `developer` | Yes | Yes | Yes | Code changes, bug fixes, debugging, repairs, refactoring, triage context scan, application-side DB queries/migrations, **security fixes** |
| 4 | Tester | `tester` | Yes | Yes | Yes | Test plans, unit/UI/mobile/backend tests, reproduction, coverage, mutation testing, verification, triage tester seat |
| 5 | Architect | `architect` | Yes | Yes | Yes | Planning, system/solution/domain/network/cloud/enterprise design (via `architect` skills), design principles, **security & threat-model design**, ADRs |
| 6 | Reviewer | `reviewer` | Yes | Yes | Yes | Independent code, diff, design, and PR review |
| 7 | Researcher | `researcher` | Yes | Yes | Yes | Codebase & doc research, library health, history/PR lookup, `status-answer` live-source gather & reconcile, technical questions |
| 8 | UX Designer | `ux_designer` | Yes | Yes | Yes | User flows, UI specs grounded in design tokens, UI states, visual mockups, accessibility design |
| 9 | Tech Writer | `tech_writer` | — | Yes | Yes | User docs, API docs, READMEs, runbooks, release notes, PR descriptions, stakeholder prose |
| 10 | DevOps | `devops` | — | — | Yes | Builds, CI/CD pipelines, containers, artifacts, IaC, hosting, deployments, triage devops seat |
| 11 | SRE | `sre` | — | — | Yes | Running services, monitoring, alerts, SLOs, incidents, rollbacks, reliability, runbook execution |
| 12 | Pentester | `pentester` | — | — | Yes | **Security review & audits**, threat-model review, SAST/image/access reviews, secret leak verification, triage security seat |
| 13 | DBA | `dba` | — | Yes* | Yes | Schema design, safe DB operations, slow-query profiling, DB health, backup & restore drills (*follows `data-model-design` if placed in Lite) |
| 14 | Scrum Master | `scrum_master` | — | — | Yes | Sprint ceremonies, burndown/velocity tracking, backlog refinement facilitation, daily scrum, retrospective facilitation, sprint scope changes |
| 15 | Support | `support` | — | — | Yes | User bug/helpdesk intake, duplicate triage, severity/SLA routing, reporter acknowledgements, escalation hand-off |

### 2.2 Role × Action Policy (Who May Do What)

Owner rules (verbatim):
- *"part of reviewing flows and roles for all tiers, actions need to be considered for these flows and roles"*
- *"what i am saying, if a dev wants to debug he is allowed to read logs from qa env and maybe even prod if approved, but why would a PO do that?"*
- *"and these actions can map to  tools   when its an agent orch or others, and if the tool or tool category match the action or not"*

The orchestrator stands in for the person, and the automation level (`effective_level <= dial`) decides when an allowed action escalates to the person (owner: *"orch is you, what decides to escalate is automation level"*). A role's tools come from its allowed actions (§2.3). Every key and shipped level below is verbatim from [`crates/tamma-decide/src/matrix/action-matrix-v2.toml`](../../crates/tamma-decide/src/matrix/action-matrix-v2.toml).

> **Related legacy code (do not build on):** `ChainEntry.allow_roles` and `ChainEntry.deny_roles` already exist in `crates/tamma-providers/src/chains.rs:178-181,684-685` to filter model-chain entries by role, but no UI sets them and they govern provider selection rather than action permissions. Role-scoped action policy belongs in the action matrix / decision engine, not on provider chain entries.

**Marks:** `allowed` = role may run at the action's normal matrix level (escalates only when `effective_level > dial`) · `approval only` = role may run only with explicit approval regardless of dial · `not allowed` = blocked for this role (no flow needs it).

| Role | Action key (matrix v2 level) | Mark | Reason (tied to this role's flows) |
|---|---|---|---|
| `orchestrator` | `workflow.start` (25) | `allowed` | Starts and resumes flows on user's behalf (`work`, all root flows) |
| `orchestrator` | `workflow.cancel` (25) | `allowed` | Stops flows cleanly on user Stop or cancellation |
| `orchestrator` | `schedule.create` (40) | `allowed` | Wires schedules (`oncall-setup`, sweeps, handovers) |
| `orchestrator` | `tracker.issue.label` (55) | `allowed` | Bookkeeping labels (`triage`, `escalation`, `backlog-refinement`) |
| `orchestrator` | `tracker.issue.create` (65) | `allowed` | Creates agent-written issues (`split-work`, `meeting-actions`, audits) |
| `orchestrator` | `forge.pr.create` (65) | `allowed` | Opens PRs for agent-authored branches (`work`, `revert`, `backport`) |
| `orchestrator` | `orc.answer.preference` (70) | `allowed` | Decides between valid options or panel ties (`split-work`, **D-1**) |
| `orchestrator` | `orc.answer.scope` (90) | `approval only` | Changing agreed scope (`scope-change`) requires approval above dial |
| `orchestrator` | `forge.pr.merge.default` (95) | `allowed` | Merges PRs at normal level 95 (`work`, `release`, `revert`) |
| `orchestrator` | `git.release.publish` (90) | `approval only` | Publishing a release (`release(publish)`) after human gate |
| `orchestrator` | `fs.write` (25) | `not allowed` | Stands in for user; never edits code or docs (agent work) |
| `orchestrator` | `deploy.production` (101) | `not allowed` | Production deploys belong to `devops` (`deployment-pipeline`) |
| `product_owner` | `fs.read` (0) | `allowed` | Reads repo/spec files for `requirements`, `spec`, `triage` |
| `product_owner` | `tracker.read` (3) | `allowed` | Reads issues and backlogs (`triage`, `backlog-prioritization`, Scrum) |
| `product_owner` | `doc.accept.triage_decision` (40) | `allowed` | Drafts/accepts triage decisions (`triage`, `lite-triage`) |
| `product_owner` | `doc.accept.backlog_ordering` (45) | `allowed` | Ranks backlog (`backlog-prioritization`) |
| `product_owner` | `doc.accept.acceptance_criteria` (55) | `allowed` | Writes/accepts AC & specs (`requirements`, `spec`, `sprint-review`) |
| `product_owner` | `doc.accept.sprint_plan` (95) | `approval only` | Commits team sprint capacity (`sprint-planning`) |
| `product_owner` | `agent.ask.person` (101) | `approval only` | Asks clarifying questions to user (`requirements`, `triage`) |
| `product_owner` | `fs.write` (25) | `not allowed` | Never edits application source code (no PO flow writes code) |
| `product_owner` | `cloud.read.nonprod` (20) | `not allowed` | No PO flow reads QA/staging cloud logs or state |
| `product_owner` | `cloud.read.production` (60) | `not allowed` | No PO flow reads production cloud logs or state |
| `product_owner` | `env.observe.read` (70) | `not allowed` | No PO flow reads QA or production telemetry/logs |
| `product_owner` | `db.read.production` (90) | `not allowed` | No PO flow queries production databases |
| `product_owner` | `deploy.production` (101) | `not allowed` | No PO flow deploys environments |
| `developer` | `fs.read` (0) | `allowed` | Reads codebase (`coding`, `debug`, `refactor`, `triage` context) |
| `developer` | `fs.write` (25) | `allowed` | Writes code, bug fixes, security fixes (`coding`, `debug`, `refactor`) |
| `developer` | `git.commit` (30) | `allowed` | Commits work on run branch (`coding`, `debug`, `backport`) |
| `developer` | `repo.commit` (40) | `allowed` | Checked commit with secret scan (`git-commit-push`) |
| `developer` | `git.push` (60) | `allowed` | Pushes run branch (`branch-sync`, `work`) |
| `developer` | `deps.add` (55) | `allowed` | Patch/minor dependency bumps (`dependency-updates`) |
| `developer` | `deps.upgrade.major` (65) | `allowed` | Major version migrations (`api-migration`, `toolchain-upgrade`) |
| `developer` | `cloud.read.nonprod` (20) | `allowed` | Reads dev/QA/staging logs & state while debugging (`debug`) |
| `developer` | `db.read.local` (20) | `allowed` | Inspects local dev database (`coding`, `debug`, `db-profile`) |
| `developer` | `db.migrate.local` (50) | `allowed` | Runs local schema migrations (`coding`, `db`) |
| `developer` | `cloud.read.production` (60) | `approval only` | Reads redacted prod logs during `debug` only when approved |
| `developer` | `env.observe.read` (70) | `approval only` | Reads prod/unknown-env telemetry during `debug` only when approved |
| `developer` | `db.read.production` (90) | `approval only` | Reads prod DB (`db`, `db-profile`) only when approved |
| `developer` | `env.userdata.read` (90) | `approval only` | Break-glass counts-only query (`user-data-access`) only when approved |
| `developer` | `db.migrate.production` (101) | `approval only` | Prod schema migration (`db`) always requires approval |
| `developer` | `deploy.production` (101) | `not allowed` | Production deploys belong to `devops` (`deployment-pipeline`) |
| `developer` | `deploy.rollback.production` (101) | `not allowed` | Production rollbacks belong to `sre`/`devops` (`emergency-rollback`) |
| `developer` | `infra.destroy` (101) | `not allowed` | Destroying cloud infra belongs to `devops` (`decommission`) |
| `developer` | `access.change` (101) | `not allowed` | Changing IAM/repo access belongs to `devops`/`pentester` (`access-change`) |
| `tester` | `fs.read` (0) | `allowed` | Reads code and AC (`test-authoring`, `test-plan`, `coding` red) |
| `tester` | `fs.write` (25) | `allowed` | Writes test files only (`coding` red, `test-authoring`, `ui-test`, `backend-test`) |
| `tester` | `test.run` (30) | `allowed` | Runs unit/integration/smoke/mutation suites (`coding`, `flake-hunt`, `deployment-pipeline`) |
| `tester` | `browser.open.local` (30) | `allowed` | Headless browser screenshots & e2e (`ui-test`) |
| `tester` | `device.simulator.input` (45) | `allowed` | Drives iOS Simulator / Android Emulator (`mobile-test`) |
| `tester` | `db.migrate.local` (50) | `allowed` | Clean-DB up/down migration checks (`backend-test`) |
| `tester` | `cloud.read.nonprod` (20) | `allowed` | Reads QA/staging state during `load-test` and smoke verification |
| `tester` | `doc.accept.test_plan` (40) | `allowed` | Produces test plans & charters (`test-plan`) |
| `tester` | `checks.weaken` (95) | `approval only` | Quarantining flaky tests (`ci-health`) or pruning useless tests (`coverage-audit`) |
| `tester` | `verify.blocking.accept` (101) | `approval only` | Overriding a blocking visual/a11y finding (`ui-test`) |
| `tester` | `cloud.read.production` (60) | `not allowed` | No tester flow reads raw production logs (`sre`/`developer` handle prod debug) |
| `tester` | `deploy.production` (101) | `not allowed` | Tester verifies post-deploy smoke; never deploys production |
| `tester` | `db.write.production` (101) | `not allowed` | No tester flow mutates production databases |
| `architect` | `fs.read` (0) | `allowed` | Reads codebase & conventions (`plan`, `solution-design`, `design-principles`) |
| `architect` | `git.read` (0) | `allowed` | Reads repo churn & history (`tech-debt-triage`, `refactor`) |
| `architect` | `web.search` (15) | `allowed` | Evaluates architecture options (`tech-selection`, `cloud-architecture`) |
| `architect` | `doc.accept.plan` (45) | `allowed` | Produces implementation & refactor plans (`plan`, `refactor`) |
| `architect` | `doc.accept.design` (55) | `allowed` | Produces ADRs, solution/domain/network/cloud/TOGAF/schema designs (`adr`, `solution-design`, `data-model-design`) |
| `architect` | `doc.accept.threat_model` (60) | `allowed` | Drafts STRIDE threat-model design (`threat-model`, `solution-design`) |
| `architect` | `fs.write` (25) | `not allowed` | Designs and plans; `developer` writes production code |
| `architect` | `env.shell` (85) | `not allowed` | No architecture flow opens live server shells |
| `architect` | `infra.apply` (95) | `not allowed` | `devops` applies IaC (`hosting`, `deployment-pipeline`) |
| `architect` | `deploy.production` (101) | `not allowed` | No architecture flow deploys production |
| `reviewer` | `fs.read` (0) | `allowed` | Reads diffs, plans, specs, and docs (`pr-review`, `work`, `adr`) |
| `reviewer` | `forge.read` (3) | `allowed` | Reads PR diffs, threads, and CI status (`pr-review`, `pr-review-feedback`) |
| `reviewer` | `doc.accept.review` (45) | `allowed` | Issues code/design/plan review verdicts (`work`, `coding`, `debug`) |
| `reviewer` | `forge.pr.review.comment` (65) | `allowed` | Posts review comments (`pr-review`) |
| `reviewer` | `forge.pr.review.request_changes` (75) | `allowed` | Requests changes on external PRs (`pr-review`) |
| `reviewer` | `forge.pr.approve.others` (90) | `approval only` | Approving someone else's external PR (`pr-review`) |
| `reviewer` | `fs.write` (25) | `not allowed` | Independent reviewer never edits the code under review |
| `reviewer` | `forge.pr.merge.default` (95) | `not allowed` | Reviewer reviews; delivery/human gate merges |
| `reviewer` | `deploy.production` (101) | `not allowed` | No reviewer flow deploys environments |
| `researcher` | `fs.read` (0) | `allowed` | Scans codebase (`research`, `api-migration`, `secret-rotation` consumer search) |
| `researcher` | `git.read` (0) | `allowed` | Searches git history & merges (`research`, `docs-drift-scan`) |
| `researcher` | `forge.read` (3) | `allowed` | Reads related PRs/issues (`research`, `support-triage`) |
| `researcher` | `tracker.read` (3) | `allowed` | Reads backlog, burndown, velocity, metrics (`daily-scrum`, `status-report`, `risk-review`) |
| `researcher` | `web.search` (15) | `allowed` | Searches external docs & library health (`research`, `tech-selection`) |
| `researcher` | `web.fetch` (30) | `allowed` | Fetches lockfile-pinned documentation (`research`, `tech-selection`) |
| `researcher` | `doc.accept.findings` (35) | `allowed` | Produces cited research findings (`research`, `spike`) |
| `researcher` | `fs.write` (25) | `not allowed` | Read-only research role; never edits repository code |
| `researcher` | `git.commit` (30) | `not allowed` | Never commits code |
| `researcher` | `cloud.read.production` (60) | `not allowed` | No researcher flow reads production cloud logs |
| `researcher` | `deploy.production` (101) | `not allowed` | No researcher flow deploys environments |
| `ux_designer` | `fs.read` (0) | `allowed` | Reads design tokens, components, and UI code (`ux-design`, `ui-test`) |
| `ux_designer` | `design.read` (3) | `allowed` | Reads existing design generations (`ux-design`) |
| `ux_designer` | `doc.accept.ux_spec` (55) | `allowed` | Produces token-grounded UI specs & states (`ux-design`) |
| `ux_designer` | `design.generation.create` (101) | `approval only` | Generates visual mockups spending design credits (`ux-design`) |
| `ux_designer` | `design.generation.share` (95) | `approval only` | Publishes shareable mockup link (`ux-design`) |
| `ux_designer` | `git.push` (60) | `not allowed` | Produces specs/mockups; never pushes code branches |
| `ux_designer` | `cloud.read.nonprod` (20) | `not allowed` | No UX flow reads cloud logs |
| `ux_designer` | `db.read.shared` (60) | `not allowed` | No UX flow queries databases |
| `ux_designer` | `deploy.production` (101) | `not allowed` | No UX flow deploys environments |
| `tech_writer` | `fs.read` (0) | `allowed` | Reads code, ADRs, and docs (`docs-task`, `docs-drift-scan`, `release`) |
| `tech_writer` | `fs.write` (25) | `allowed` | Writes docs/README/runbook/changelog files (`docs-task`, `release`, `decommission`) |
| `tech_writer` | `fs.write.agent_instructions` (70) | `allowed` | Writes starter `AGENTS.md` (`new-project`) |
| `tech_writer` | `tracker.doc.publish` (65) | `allowed` | Publishes status reports, retro notes, compliance packs (`status-report`, `compliance-evidence`) |
| `tech_writer` | `message.send.team` (85) | `allowed` | Posts team status/release updates (`status-report`, `release`, `incident-response`) |
| `tech_writer` | `message.send.outside` (95) | `approval only` | External release announcements & customer support acks (`release`, `support-triage`, `incident-response`) |
| `tech_writer` | `cloud.read.production` (60) | `not allowed` | No tech-writer flow reads production cloud logs |
| `tech_writer` | `env.shell` (85) | `not allowed` | No tech-writer flow opens server shells |
| `tech_writer` | `db.read.production` (90) | `not allowed` | No tech-writer flow queries databases |
| `tech_writer` | `deploy.production` (101) | `not allowed` | No tech-writer flow deploys environments |
| `devops` | `fs.write.ci` (70) | `allowed` | Writes CI/CD pipelines & gates (`pipeline-setup`, `ci-maintenance`, `coverage-policy`, `perf-regression-gate`) |
| `devops` | `fs.write.infra` (40) | `allowed` | Writes Dockerfiles, k8s, Helm, Terraform (`hosting`, `container-image`) |
| `devops` | `deploy.dev` (70) | `allowed` | Deploys dev & PR previews (`deployment-pipeline`, `preview-env`) |
| `devops` | `deploy.qa` (75) | `allowed` | Deploys QA (`deployment-pipeline`) |
| `devops` | `deploy.uat` (80) | `allowed` | Deploys UAT (`deployment-pipeline`) |
| `devops` | `deploy.staging` (85) | `allowed` | Deploys staging (`deployment-pipeline`) |
| `devops` | `deploy.rollback.nonprod` (80) | `allowed` | Env-scoped revert on non-prod smoke failure (`deployment-pipeline`) |
| `devops` | `infra.apply` (95) | `allowed` | Applies non-prod IaC changes (`hosting`) |
| `devops` | `pkg.publish.private` (90) | `allowed` | Publishes signed artifacts to private registry (`artifact-publish`) |
| `devops` | `deploy.production` (101) | `approval only` | Production deploys (`deployment-pipeline`, `release`, `hotfix`) always require approval |
| `devops` | `infra.destroy` (101) | `approval only` | Teardown & decommission (`preview-env`, `decommission`) |
| `devops` | `pkg.publish.public` (101) | `approval only` | Publishing to public package registry (`artifact-publish`) |
| `devops` | `access.change` (101) | `approval only` | Applies IAM/access IaC only after owner approval (`access-change`) |
| `devops` | `env.userdata.read` (90) | `not allowed` | No DevOps flow reads real user data |
| `devops` | `forge.pr.approve.others` (90) | `not allowed` | External PR code approval belongs to `reviewer` |
| `sre` | `cloud.read.nonprod` (20) | `allowed` | Reads non-prod metrics/logs (`load-test`, `resilience-test`, `prod-logging-setup`) |
| `sre` | `cloud.read.production` (60) | `allowed` | Reads prod state/logs (`incident-response`, `reliability-review`, `capacity-review`, `debug`) |
| `sre` | `env.observe.read` (70) | `allowed` | Reads environment logs, metrics, traces (`incident-response`, `slo-setup`, `cert-watch`) |
| `sre` | `db.read.production` (90) | `allowed` | Reads prod slow-query/health/backup stats (`db-profile`, `db-health`) |
| `sre` | `cloud.resource.restart.nonprod` (80) | `allowed` | Restarts/scales non-prod services (`resilience-test`) |
| `sre` | `env.shell` (85) | `approval only` | Time-limited audited server shell (`server-access`) |
| `sre` | `cloud.resource.restart.production` (101) | `approval only` | Prod service restarts/drains (`incident-response`, `decommission`) |
| `sre` | `deploy.rollback.production` (101) | `approval only` | Production rollback (`emergency-rollback`, `incident-response`) |
| `sre` | `secret.rotate` (101) | `approval only` | Customer secret rotation & verification (`secret-rotation`) |
| `sre` | `forge.pr.approve.others` (90) | `not allowed` | External PR code approval belongs to `reviewer` |
| `sre` | `pkg.publish.public` (101) | `not allowed` | Package publishing belongs to `devops` (`artifact-publish`) |
| `pentester` | `fs.read` (0) | `allowed` | Reads code, dependencies, and IaC (`security-audit`, `security-scan`, `threat-model`) |
| `pentester` | `forge.read` (3) | `allowed` | Reads PRs, collaborators, deploy keys (`pr-review`, `access-review`) |
| `pentester` | `doc.accept.threat_model` (60) | `allowed` | Independent security review of threat models (`threat-model`) |
| `pentester` | `cloud.read.nonprod` (20) | `allowed` | Audits non-prod IAM, logs, and container images (`prod-logging-setup`, `security-scan`) |
| `pentester` | `db.read.shared` (60) | `allowed` | Audits DB roles & grants (`db-health`) |
| `pentester` | `cloud.read.production` (60) | `approval only` | Verifies revoked secrets / prod redaction (`secret-leak-response`, `prod-logging-setup`) |
| `pentester` | `fs.write` (25) | `not allowed` | Security review/audit only; `developer` writes security code fixes |
| `pentester` | `deploy.production` (101) | `not allowed` | Never deploys environments |
| `pentester` | `infra.destroy` (101) | `not allowed` | Never destroys cloud infrastructure |
| `pentester` | `access.change` (101) | `not allowed` | `access-review` files issues for humans; `pentester` never mutates permissions directly |
| `dba` | `db.read.local` (20) | `allowed` | Inspects local DB schemas & query plans (`data-model-design`, `db`, `db-profile`) |
| `dba` | `db.read.shared` (60) | `allowed` | Inspects staging/shared DB schemas, stats, & health (`db`, `db-health`, `db-profile`) |
| `dba` | `db.migrate.local` (50) | `allowed` | Tests local migrations & rollbacks (`data-model-design`, `db`) |
| `dba` | `db.read.production` (90) | `approval only` | Reads prod slow-query/health/backup stats (`db-profile`, `db-health`) when approved |
| `dba` | `db.migrate.shared` (95) | `approval only` | Applies shared/staging schema migrations (`db`) |
| `dba` | `db.write.shared` (95) | `approval only` | Runs gated data fixes/backfills on shared DB (`db`) |
| `dba` | `db.migrate.production` (101) | `approval only` | Prod schema migration (`db`) always requires approval |
| `dba` | `db.write.production` (101) | `approval only` | Prod data fix/backfill (`db`) always requires approval |
| `dba` | `db.drop.shared` (101) | `approval only` | Dropping shared DB objects always requires approval |
| `dba` | `deploy.production` (101) | `not allowed` | Production app deploys belong to `devops` (`deployment-pipeline`) |
| `scrum_master` | `tracker.read` (3) | `allowed` | Reads sprints, burndown, velocity, backlog, & blockers (`daily-scrum`, `sprint-planning`, `retrospective`, `sprint-close`) |
| `scrum_master` | `tracker.issue.comment` (65) | `allowed` | Posts standup/impediment updates (`daily-scrum`) |
| `scrum_master` | `tracker.issue.label` (55) | `allowed` | Labels ready/blocked/retro items (`backlog-refinement`, `retrospective`) |
| `scrum_master` | `fs.write` (25) | `not allowed` | Facilitates Scrum ceremonies; never edits application code |
| `scrum_master` | `deploy.production` (101) | `not allowed` | Never deploys environments |
| `support` | `tracker.read` (3) | `allowed` | Reads bug reports, duplicates, & SLA queues (`support-triage`) |
| `support` | `forge.read` (3) | `allowed` | Searches related issues/PRs for known fixes (`support-triage`) |
| `support` | `tracker.issue.create` (65) | `allowed` | Files triaged bug reports for engineering hand-off (`support-triage`) |
| `support` | `message.send.outside` (95) | `approval only` | External customer support acknowledgements (`support-triage`) |
| `support` | `fs.write` (25) | `not allowed` | Triages and routes support tickets; never edits source code |
| `support` | `db.read.production` (90) | `not allowed` | No support flow queries production databases |

### 2.3 Action → Actor, Real Tool / Category & Matrix Match

Every action key used in §2.2 and §5 (111 distinct existing keys in [`crates/tamma-decide/src/matrix/action-matrix-v2.toml`](../../crates/tamma-decide/src/matrix/action-matrix-v2.toml)) mapped to its actor (`agent`, `orchestrator`, or `others`: app / scripts / person), real tool or tool category from Desktop code (`orc.rs`, `tools.rs`) and matrix `match` / `command_map` + `app / verb / where`, and whether that tool actually maps to this action key in the matrix (**`matches`**, **`does not match`**, or **`no tool`**):

| Action key (level) | Actor | Real tool / category (`code` & matrix `app / verb / where`) | Matrix match |
|---|---|---|---|
| `fs.read` (0) | `agent` | `Read(**)`, `tool(file_read)`, `tool(search_code)`, `mcp(filesystem:read)` · `fs / read / in` | `matches` |
| `git.read` (0) | `agent`, `orchestrator` | `tool(git_operations.read)` · `git / read / in` | `matches` |
| `forge.read` (3) | `agent`, `orchestrator` | `rpc(forge.pr.read)`, `rpc(forge.ci.logs)`, `tool(git_read)`, `mcp(forge:read)` · `forge / read / remote` | `matches` |
| `tracker.read` (3) | `agent`, `orchestrator` | `issue.read` (`tool:issue.read`), `issue.find` (`tool:issue.find`), `rpc(tracker.*.list)`, `rpc(tracker.*.read)`, `mcp(tracker:read)` · `tracker / read / remote` | `matches` |
| `design.read` (3) | `agent` (`ux_designer`) | `mcp__tamma__tamma_juice_get_account`, `list_models`, `list_generations`, `get_generation`, `mcp(design:read)` · `design / read / remote` | `matches` |
| `web.search` (15) | `agent` | `WebSearch`, `mcp(search:query)` · `web / read / remote` | `matches` |
| `web.fetch` (30) | `agent` | `WebFetch(domain:*)`, `mcp(search:fetch)` · `web / read / remote` | `matches` |
| `cloud.read.nonprod` (20), `cloud.read.production` (60) | `agent` | `mcp(cloud:read)` (`list_*`, `get_*`, `describe_*`, `*_logs`) gated by `when: env` · `cloud / read / remote` | `matches` |
| `fs.write` (25) | `agent` | `Edit(**)`, `Edit(${run.scratch}/**)`, `tool(file_write)`, `mcp(filesystem:write)` · `fs / write / in` | `matches` |
| `fs.write.infra` (40), `fs.write.ci` (70), `fs.write.agent_instructions` (70) | `agent` | `Edit(**/*.tf)`, `Edit(k8s/**)`, `Edit(helm/**)`, `Edit(.github/workflows/**)`, `Edit(.gitlab-ci.yml)`, `Edit(**/AGENTS.md)`, `Edit(**/CLAUDE.md)` · `fs / write / in` | `matches` |
| `git.switch.ref` (20), `git.branch.delete.local` (35) | `agent`, `others` (scripts) | `Bash` git commands via `command_map = true` · `git / write,delete / in` | `matches` |
| `worktree.create` (20), `worktree.remove.clean` (35) | `orchestrator`, `others` (app) | `rpc(worktree.create)`, `rpc(worktree.remove)` · `git / write,delete / in` | `matches` |
| `git.commit` (30) | `agent`, `others` (app) | `tool(git_operations.write)`, `stage(commit)` · `git / write / in` | `matches` |
| `repo.commit` (40), `repo.push` (60), `repo.ignore.add` (80), `repo.untrack` (85), `secret.gitignore.add` (101) | `others` (app flow driver) | App-judged effects via aliases `effect:repo.commit`, `effect:repo.push`, `effect:repo.ignore.add`, `effect:repo.untrack`, `effect:secret.gitignore.add` · `git,fs / write / in,remote` | `matches` |
| `git.push` (60), `git.branch.create.remote` (60), `git.branch.delete.remote.own_merged` (70) | `agent`, `orchestrator`, `others` (app) | `rpc(git.push)`, `stage(push)`, `mcp(forge:push_files)`, `api(POST/DELETE /api/v1/git/*/branches)`, `mcp(forge:create_branch)` · `git / write,delete / remote` | `matches` |
| `git.tag.push` (85), `git.release.publish` (90), `git.push.force.shared` (101) | `orchestrator`, `others` (scripts/person) | `Bash(git push * --tags*)`, `Bash(gh release create:*)`, `api(POST /api/v1/git/*/releases)`, `mcp(forge:create_release)`, `Bash(git push * --force*)` · `git,forge / write,delete / remote` | `matches` |
| `forge.pr.create` (65), `forge.pr.comment` (65), `forge.pr.reviewers.request` (65), `forge.pr.merge.non_default` (80), `forge.pr.merge.default` (95) | `orchestrator`, `agent`, `others` (app) | `rpc(forge.pr.create)`, `rpc(forge.pr.respond)`, `rpc(forge.pr.merge)`, `rpc(stack.merge)`, `stage(open_pull_request)`, `stage(merge)`, `api(POST /api/v1/git/*/pull-requests*)`, `mcp(forge:*)`, `Bash(gh pr merge:*)` · `forge / write / remote` | `matches` |
| `forge.pr.review.comment` (65), `forge.pr.review.request_changes` (75), `forge.pr.approve.others` (90) | `agent` (`reviewer`), `orchestrator` | `rpc(forge.pr.review)`, `api(POST /api/v1/git/*/pull-requests/*/review-comments)`, `mcp(forge:review)`, `Bash(gh pr review * --approve*)` · `forge / write / remote` | `matches` |
| `tracker.issue.create` (65), `tracker.doc.publish` (65), `tracker.backlog.apply` (60), `tracker.issue.status` (60), `tracker.iteration.create` (65), `tracker.iteration.update` (60), `tracker.iteration.scope` (70), `tracker.iteration.apply_plan` (70), `tracker.project.create` (65), `tracker.item.archive` (75) | `orchestrator`, `agent` (`product_owner`/`scrum_master`/`support`), `others` (SaaS API) | `issue.create` (`tool:issue.create`), `rpc(connector.publish.apply)`, `mcp(tracker:create)`, `mcp(tracker:save_document)`, `mcp(tracker:archive)`, `api(POST/PATCH /api/tracker/*)` · `tracker / write / remote` | `matches` |
| `test.run` (30), `browser.open.local` (30), `device.simulator.input` (45), `xcode.build` (45), `verify.blocking.accept` (101) | `agent` (`tester`/`developer`) | `tool(run_tests)`, `rpc(test.run)`, `tool(browser.open)`, `mcp(browser:navigate)`, `rpc(device.session.*)`, `command_map` (`xcodebuild`/`simctl`), `agent(visual-verify-accept-blocking)` · `test,browser,device,xcode,tamma / read,write,execute / in,out,tamma` | `matches` |
| `deps.add` (55) | `agent` (`developer`/`devops`) | Package manager commands via `command_map = true` · `deps / read,write,execute / remote,in` | `matches` |
| `design.generation.create` (101), `design.generation.share` (95) | `agent` (`ux_designer`) | `mcp__tamma__tamma_juice_create_generation`, `share_generation`, `mcp(design:create)`, `mcp(design:share)` · `design / write / remote` | `matches` |
| `db.read.local` (20), `db.read.shared` (60), `db.read.production` (90), `db.migrate.local` (50), `db.migrate.shared` (95), `db.migrate.production` (101), `db.write.shared` (95), `db.write.production` (101), `db.drop.shared` (101) | `agent` (`dba`/`developer`/`sre`/`tester`/`pentester`) | `mcp(database:read)`, `mcp(database:schema)`, `mcp(database:write)`, `mcp(database:drop)` gated by `when: db.env` · `db / read,write,delete / out,remote` | `matches` |
| `deploy.dev` (70), `deploy.qa` (75), `deploy.uat` (80), `deploy.staging` (85), `deploy.production` (101), `deploy.rollback.nonprod` (80), `deploy.rollback.production` (101) | `agent` (`devops`/`sre`), `others` (flow stage) | `stage(deploy.*)`, `stage(rollback)`, `mcp(cloud:deploy)`, `mcp(cloud:rollback)`, `Bash(vercel --prod*)`, `Bash(fly deploy*)` · `deploy / write / remote` | `matches` |
| `cloud.resource.restart.nonprod` (80), `cloud.resource.restart.production` (101) | `agent` (`sre`) | `mcp(cloud:restart)`, `Bash(kubectl rollout restart:*)` · `cloud / execute / remote` | `matches` |
| `infra.apply` (95), `infra.destroy` (101) | `agent` (`devops`) | `Bash(terraform apply:*)`, `Bash(terraform destroy:*)`, `Bash(kubectl apply:*)`, `Bash(kubectl delete:*)`, `Bash(helm upgrade:*)`, `Bash(helm uninstall:*)` · `infra / write,delete / remote` | `matches` |
| `pkg.publish.private` (90), `pkg.publish.public` (101) | `agent` (`devops`), `others` (CI scripts) | `Bash(npm publish*)`, `Bash(cargo publish*)`, `Bash(dotnet nuget push*)`, `Bash(twine upload*)` · `pkg / write / remote` | `matches` |
| `secret.rotate` (101), `secret.write` (101), `access.change` (101) | `agent` (`sre`/`devops`), `others` (SaaS workflow/API) | `workflow(rotate-secret)`, `Bash(gh secret set:*)`, `Bash(vercel env add *)`, `mcp(cloud:set_env)`, `api(* /api/access/*)` · `account,forge / write / remote` | `matches` |
| `message.send.team` (85), `message.send.outside` (95) | `agent` (`tech_writer`/`support`), `orchestrator` | `api(POST /api/v1/notifications/slack)`, `api(POST /api/v1/notifications/email)`, `mcp(messaging:send)` · `message / write / remote` | `matches` |
| `workflow.start` (25), `schedule.create` (40) | `orchestrator`, `others` (app) | `workflow.start` (`platform-task:workflow.control`), `issue.work` (`tool:issue.work`), `wake.schedule` (`tool:wake.schedule`), `rpc(workflow.start)`, `rpc(schedule.create)` · `tamma / execute,write / tamma` | `matches` |
| `doc.accept.diagnosis` (35), `doc.accept.findings` (35), `doc.accept.prose` (35), `doc.accept.test_plan` (40), `doc.accept.test_spec` (40), `doc.accept.triage_decision` (40), `doc.accept.backlog_ordering` (45), `doc.accept.decomposition` (45), `doc.accept.plan` (45), `doc.accept.review` (45), `doc.accept.acceptance_criteria` (55), `doc.accept.design` (55), `doc.accept.ux_spec` (55), `doc.accept.threat_model` (60), `doc.accept.sprint_plan` (95) | `agent`, `orchestrator`, `others` (person) | `doc(diagnosis)`, `doc(findings)`, `doc(prose)`, `doc(test-plan)`, `doc(test-spec)`, `doc(triage-decision)`, `doc(backlog-ordering)`, `doc(decomposition)`, `doc(plan)`, `doc(review)`, `doc(acceptance-criteria)`, `doc(design)`, `doc(ux-spec)`, `doc(threat-model)`, `doc(sprint-plan)` · `tamma / write / tamma` | `matches` |
| `workflow.cancel` (25) | `orchestrator` | `orc.rs:905-908` `workflow.cancel` · `tamma / write / tamma` | `does not match` |
| `orc.answer.preference` (70) | `orchestrator` | `orc.rs:911-915` `workflow.answer` · `orc / write / tamma` | `does not match` |
| `orc.answer.scope` (90) | `orchestrator` | `orc.rs:911-915` `workflow.answer` · `orc / write / tamma` | `does not match` |
| `agent.ask.person` (101) | `agent`, `orchestrator` | `orc.rs:917-921` `workflow.ask_person` · `agent / read / in` | `does not match` |
| `tracker.issue.label` (55) | `orchestrator` | `tools.rs:108-113` / `orc.rs:983-987` `issue.update` (`labels_add`/`labels_remove`) · `tracker / write / remote` | `does not match` |
| `tracker.issue.comment` (65) | `orchestrator` | `tools.rs:108-113` / `orc.rs:983-987` `issue.update` (`comment`) · `tracker / write / remote` | `does not match` |
| `checks.weaken` (95) | `agent` (`tester`) | `Edit(**)`, `tool(file_write)` · `fs / write / in` | `does not match` |
| `deps.upgrade.major` (65) | `agent` (`developer`/`devops`) | `Bash` package manager / `Edit` lockfile · `deps / read,write,execute / remote,in` | `does not match` |
| `env.observe.read` (70) | `agent` (`sre`/`developer`) | *(no Desktop or agent tool wired; `match = []`, `judged = true`)* · `env / read / remote` | `no tool` |
| `env.shell` (85) | `agent` (`sre`) | *(no Desktop or agent tool wired; `match = []`, `judged = true`)* · `env / execute / remote` | `no tool` |
| `env.userdata.read` (90) | `agent` (`developer`) | *(no Desktop or agent tool wired; `match = []`, `judged = true`)* · `env / read / remote` | `no tool` |
| `env.config.change` (85) | `agent` (`devops`) | *(no Desktop or agent tool wired; `match = []`, `judged = true`)* · `env / write / remote` | `no tool` |

### 2.4 Tool-Action Mismatches & No-Tool Steps

Consolidated list of every **`does not match`** (8 action keys) and **`no tool`** (4 existing action keys + 21 flow steps marked `no action yet` in §5 = 25 no-tool items):

| # | Status | Action key or flow step | Actor & real tool (`code`) | Why it fails to match / has no tool |
|---|---|---|---|---|
| 1 | `does not match` | `workflow.cancel` (25) | `orchestrator` · `orc.rs:905-908` `workflow.cancel` | `orc.rs` routes it through `platform-task:workflow.control` → aliases to `workflow.start` (25), not `workflow.cancel` (25) |
| 2 | `does not match` | `orc.answer.preference` (70) | `orchestrator` · `orc.rs:911-915` `workflow.answer` | `orc.rs` routes it through `platform-task:workflow.control` (`workflow.start` (25)); matrix has `match = []` (`judged = true`) |
| 3 | `does not match` | `orc.answer.scope` (90) | `orchestrator` · `orc.rs:911-915` `workflow.answer` | `orc.rs` routes it through `platform-task:workflow.control` (`workflow.start` (25)); matrix has `match = []` (`judged = true`) |
| 4 | `does not match` | `agent.ask.person` (101) | `agent` / `orchestrator` · `orc.rs:917-921` `workflow.ask_person` | `orc.rs` routes it through `platform-task:workflow.control` (`workflow.start` (25)); matrix has `match = []` (`judged = true`) |
| 5 | `does not match` | `tracker.issue.label` (55) | `orchestrator` · `tools.rs:108-113` `issue.update` | Desktop `issue.update` always checks `tool:issue.update` (`tracker.issue.update` (60)), not `tracker.issue.label` (55) |
| 6 | `does not match` | `tracker.issue.comment` (65) | `orchestrator` · `tools.rs:108-113` `issue.update` | Desktop `issue.update` checks `tool:issue.update` (`tracker.issue.update` (60)), not `tracker.issue.comment` (65) |
| 7 | `does not match` | `checks.weaken` (95) | `agent` (`tester`) · `Edit` / `tool(file_write)` | Matrix has `match = []` (`judged = true`); raw `Edit` matches `fs.write` (25) instead of `checks.weaken` (95) |
| 8 | `does not match` | `deps.upgrade.major` (65) | `agent` (`developer`/`devops`) · `Bash` / `Edit` lockfile | Matrix has `match = []` (`judged = true`); `command_map` matches `deps.add` (55) or `fs.write.lockfile` (45), not `deps.upgrade.major` (65) |
| 9 | `no tool` | `env.observe.read` (70) | `agent` (`sre`/`developer`) | Matrix has `match = []` (`judged = true`); no Desktop/agent log-reader tool wired |
| 10 | `no tool` | `env.shell` (85) | `agent` (`sre`) | Matrix has `match = []` (`judged = true`); no Desktop/agent scoped server-shell tool wired |
| 11 | `no tool` | `env.userdata.read` (90) | `agent` (`developer`) | Matrix has `match = []` (`judged = true`); no Desktop/agent aggregate counts-only query tool wired |
| 12 | `no tool` | `env.config.change` (85) | `agent` (`devops`) | Matrix has `match = []` (`judged = true`); no Desktop/agent hosting-config tool wired |
| 13–33 | `no tool` | 21 flow steps marked `no action yet` in §5 (`design-principles` confirm, `golden-update` approve, `coverage-policy` threshold, `load-test` env-gate, `restore-drill` restore-scratch, `flag-rollout` ramp/gate, `runbook` follow gate, `shift-handover` ack, `artifact-publish` retention prune, `hosting` prod apply, `iac-state` locked-apply, `slo-setup` policy, `resilience-test` inject, `oncall-setup` rotation/paging, `host-maintenance` remote patch, `cert-watch` TLS renew, `dns-change` DNS apply, `change-freeze` open/close, `roadmap-planning` accept, `project-charter` accept, `release-train` go/no-go) | `agent` / `orchestrator` / `others` | Neither an action key in `action-matrix-v2.toml` nor a mapped Desktop/agent tool exists yet (detailed in **Action-Matrix Gaps** below) |

### Legacy Role Mapping (Backward Compatibility)

| Old code / stored role | Maps to | Notes |
|---|---|---|
| `implementer`, `debugger`, `repairer`, `coder` | `developer` | Stored chains merge into `developer` |
| `senior_developer` | `developer` (work) / `reviewer` (review) / team (Full `split.decompose`) | Stored chain migrates to `developer` |
| `planner` | `architect` | Planning and design |
| `analyst` | `product_owner` | Separate from `orchestrator` |
| `triager` | *(removed)* → stored order maps to `product_owner` | Triage is a **flow**, not a role |
| `security` | Design → `architect` · Review/audit/triage panel → `pentester` · Fixes → `developer` | Stored chain migrates to `pentester` |
| `lead` / `chat` / `writer` (old Settings groups) | `product_owner` + `researcher` / `orchestrator` / `tech_writer` | Ungrouped on upgrade |
| `scrum_master` (SaaS `AgentRole`) | `scrum_master` (own canonical role, decided D-2) | Dedicated model list for Scrum flows |
| `project_manager` (SaaS `AgentRole`) | Withdrawn in D-3 (owner note: *"i said the orch is PM right or not?"* — clarify with owner before Wave 6 `D15-24`) | Legacy SaaS prompts stay until Wave 6 clarification |

---

## 3. Wave 0: Triage Role Fix Across All Three Tiers

| Step | Logical owner | Local (`adl.triage`) | Lite (`lite-triage`) | Full (`desktop-triage` / `triage-item-cycle`) | Full action |
|---|---|---|---|---|---|
| **Mark issue** (`triage.mark`) | `orchestrator` (bookkeeping, no LLM) | `orchestrator` | `orchestrator` | `orchestrator` | Add `tamma:triaging` |
| **Gather context** (`triage.context`) | — | `orchestrator` (quick read) | `product_owner` (quick read) | **`developer`** (AI turn) | `triage-context-scan` |
| **Ambiguity score / ask / fold** | — | *(skipped)* | **`product_owner`** | **`product_owner`** | `score-ambiguity`, `clarify-requirements`, `incorporate-answers` |
| **Acceptance criteria** (`decision.ac`) | — | *(skipped)* | **`product_owner`** | **`product_owner`** | `define-acceptance-criteria` |
| **Draft decision** (`decision.draft`) | — | **`orchestrator`** | **`product_owner`** | **`product_owner`** | `triage-intake` |
| **Specialist review panel** (`decision.review.*`, majority) | — | *(none)* | *(none)* | **`developer`** (`triage-defect`), **`tester`** (`triage-defect`), **`pentester`** (`assess-vulnerability`), **`devops`** (`diagnose-incident`) — each uses its own model list | `RolePhaseMap.GetTriageActionForRole` |
| **Split decomposition** (`split.decompose`) | — | *(none)* | *(none)* | **Triage team drafts & votes** (D-1 decided: `developer` drafts; `product_owner`, `tester`, `pentester`, `devops` vote; `orchestrator` breaks ties) | `decompose-issue` + team vote |
| **Create children, write labels, unmark** | `orchestrator` (bookkeeping, no LLM) | `orchestrator` (labels/unmark) | `orchestrator` (labels/unmark) | `orchestrator` (create, labels, unmark) | Tracker writes |

> **Full-mode override bugs fixed in Wave 0 (`D15-2b`):** `brain_exec/triage.rs:524-527` currently rewrites `draft.split` locally via `triage_size_fork`, and `triage.rs:380-385` drops the local draft on *any* negative review vote (so Desktop can write `tamma:error` even when Brain accepted a 3–1 majority). Wave 0 removes both overrides: Brain supplies the final `tamma:` labels on `labels.write` and Desktop only writes them.

---

## 4. Tier Nesting & Expansion Map (Baseline: `Local 17 < Lite 40 < Full 120`; Owner Decides Per Flow)

### Catalog Rule

- **Flow (120 jobs below):** Multiple steps, a review, a human gate/wait, or its own computed proof.
- **Stage:** One checkable step inside a bigger flow (`clarifying-questions`, `ambiguity-scoring`, `demo-capture`, `final-acceptance`, `merge`).
- **Inside an agent's turn:** Small edits proved by existing checks (rename, extract, format fix, type fix, fixtures, mocks, docstrings).
- **Orchestrator tool:** Single read or safe single action with no review loop (§6). *(Exception: any status-shaped question routes to `status-answer`, never a direct answer.)*

### Table 4.1 · Local → Lite → Full Purpose Expansion (17 Baseline Local Jobs)

Counterparts match in **purpose**; IDs and steps may differ. Higher tiers add steps, roles, and checks. Per Lawh `tier-split` (D-8), the owner decides per flow, and each tier's Settings roles follow dynamically from its available flows.

| # | Job | Local | Lite counterpart — adds | Full counterpart — adds |
|---|---|---|---|---|
| 1 | `triage` | `adl.triage` (`orchestrator` quick classify + label) | `lite-triage` (`product_owner` ambiguity, questions, AC, draft) | `desktop-triage` (`developer` context, 4-role specialist panel, team split, dupe/stale/owner) |
| 2 | `requirements` | `adl.requirements` (`product_owner` assess → ask → write → approve) | `lite-requirements` (scope + NFR checklist, structured assumptions) | `desktop-requirements` (Brain waits, interruption follow-up, phase 1 of `desktop-work`) |
| 3 | `research` | `adl.research` (`researcher` code + local docs) | `lite-research` (git history, related PRs, pinned external docs, PO summary) | `research` (KB reuse, multi-role scan lenses, freshness gate) |
| 4 | `plan` | `adl.plan` (`researcher` → `product_owner` → `architect` plan) | `lite-plan` (design-principles check + `tester` test-spec binding) | `plan` (multi-role feasibility panel, task review, rollout/risk checks, Studio-editable) |
| 5 | `spec` | `adl.spec` (`researcher` → `product_owner` epic & stories → PR) | `lite-spec` (`tech_writer` polish pass + AC traceability check) | `spec` (Brain review panel, tracker sync, cross-repo lineage) |
| 6 | `ux-design` | `adl.ux-design` (`ux_designer` token-grounded UI spec + states) | `lite-ux-design` (user flow, budgeted mockup, a11y checklist, `reviewer`) | `ux-design` (multi-role panel incl. PO, Lawh approval, `UxSpec` lifecycle) |
| 7 | `work` | `adl.issue-to-pr` (research → plan → coding → diff review → PR) | `issue-to-pr` (clarify → plan → implement → verify → repair → review → deliver) | `desktop-work` (Brain single root: requirements → plan → coding/debug → `ui-test` → panel → acceptance → atomic delivery) |
| 8 | `coding` | `adl.coding` (`developer`/`tester` design → red → green → refactor → verify) | `lite-coding` (format/typecheck/targeted-first verify + diff coverage + principles self-review) | `desktop-coding` (Brain retries, debug handoff, multi-cycle TDD, coverage & mutation gates) |
| 9 | `test-authoring` | `adl.test-authoring` (`tester` characterization + unit tests + review) | `lite-test-authoring` (integration/property/snapshot modes + seeded-mutation proof + diff coverage) | `test-authoring` (Brain gap ranking, `coverage-audit` link, tracked trend) |
| 10 | `refactor` | `adl.refactor` (`architect` plan → `developer` refactor, tests locked → `reviewer`) | `lite-refactor` (SOLID/KISS/YAGNI/DRY & pattern modes + characterization tests) | `refactor` (Brain principle-sendback trigger, complexity metric proof) |
| 11 | `debug` | `adl.debug` (intake → gather/repro/hypothesize/fix/verify) | `bugfix-fast` / `lite-debug` (minimise-repro, env-diff, anti-masking, `bisect`/`flake-hunt`) | `desktop-debug` (`sre` redacted remote telemetry, `debug-without-data`, follow-ups to `db`/`add-logging`/`perf-investigation`) |
| 12 | `bisect` | `adl.bisect` (`tester` bounds → `developer` `git bisect run`) | `lite-bisect` (repro-script check + bisect log) | `bisect` (child of `debug`/`revert`/`hotfix` + tracker linking) |
| 13 | `flake-hunt` | `adl.flake-hunt` (`tester` N reruns → `developer` fix → 0/N) | `lite-flake-hunt` (varied order/seed/parallelism matrix + classification) | `flake-hunt` (CI quarantine/unquarantine via `regression-management`) |
| 14 | `git-commit-push` | `adl.git-commit-push` (stage/commit + secret guard → push) | `lite-git-commit-push` (model-written commit message + partial hunks) | `git-commit-push` (Brain approval policy, D14 secret-push receipt, audit trail) |
| 15 | `repo-hygiene` | `adl.repo-hygiene` (scan → fingerprinted propose → approve → apply) | `lite-repo-hygiene` (insist-never-force prompts on tracked secrets) | `repo-hygiene` (pull-triggered `repo_pulled` + handoff to `secret-leak-response`) |
| 16 | `new-project` | `adl.new-project` (git/instructions/test-cmd probe + local hygiene) | `lite-new-project` (`tech_writer` starter `AGENTS.md` + project-type branching) | `new-project` (Brain branching onboarding + `devops` fresh-clone dev-setup & CI check + pull hygiene) |
| 17 | `status-answer` | `adl.status-answer` (`orchestrator` classify/answer/fix-stale + `researcher` read-only live gather/reconcile over local events, runs, threads, PRs, tracker, approvals) | `lite-status-answer` (adds hosted Lawh/decision board when signed in + stale PR/doc flag) | `status-answer` (adds Brain cell instances/bookmarks/waits, cross-thread messages, SaaS WebSocket chat parity + right-pane Overview feed) |

### Tier Summary (Baseline Counts; Owner Decides Per Flow & Roles Follow Dynamically)

| Tier | Baseline jobs | Baseline additions | Settings roles (derived from tier's flows) | What this tier unlocks (authoritative list in §5) |
|---|---:|---:|---|---|
| **Local** | **17** | 17 base jobs | Derived from Local flows (baseline: `orchestrator`, `product_owner`, `developer`, `tester`, `architect`, `reviewer`, `researcher`, `ux_designer`) | Core offline coding, debugging, testing, research, live `status-answer`, planning, spec, UX, git, hygiene, onboarding (marked `Local · Lite · Full` in §5) |
| **Lite** | **40** | **+23 Lite-added** | Derived from Lite flows (baseline adds `tech_writer`, plus `dba` if `data-model-design` stays Lite) | Single-repo design (`split-work`, `adr`, `spike`, `tech-selection`, `design-principles`), advanced tests (`test-plan`, `golden-update`, `ui-test`, `backend-test`, `concurrency`, `coverage-audit`), perf/schema (`perf-investigation`, `data-model-design`), code/git (`api-migration`, `feature-flag`, `branch-sync`, `branch-cleanup`, `pr-review-feedback`, `revert`, `backport`), docs (`docs-task`, `diagram-update`, `meeting-actions`) (marked `Lite · Full` in §5) |
| **Full** | **120** | **+80 Full-only** | Derived from Full flows (all 15 canonical roles: adds `devops`, `sre`, `pentester`, `dba`, `scrum_master`, `support`) | Deep architecture, mobile, DB ops, load/CI perf, security/pentest, external PR panel, incidents, support/escalation, all DevOps/SRE/infra, Scrum & PM suites (marked `Full` in §5) |

---

## 5. Authoritative Engineering Job Catalog (120 Jobs)

**Reach codes (how a flow is reached):** `O` = orchestrator/chat (`ModelStartableWorkflows`) · `M` = tenant manual API/UI (`TenantStartableWorkflows`) · `S` = schedule/webhook/parent · `D` = Desktop/Local · `A` = admin-only Studio/proxy (not tenant-startable). Current reach on `main` is noted in **Today** where already wired.  
**Decision actions (matrix v2):** Every step that needs a decision (approve, accept, merge, push, deploy, publish, apply, delete, rollback, rotate, etc.) names its exact key and shipped level from [`crates/tamma-decide/src/matrix/action-matrix-v2.toml`](../../crates/tamma-decide/src/matrix/action-matrix-v2.toml). The orchestrator stands in for the person, and the automation level (`effective_level <= dial`) decides when it escalates to the person (*"orch is you, what decides to escalate is automation level"*). Steps with no matching key in `action-matrix-v2.toml` are marked **`no action yet`** and listed in the **Action-Matrix Gaps** table below.

### 5.1 Understand and Design (16 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `triage` | Dupe/stale check, context scan, clarity, AC, draft, specialist panel, team split, labels | Untriaged issue, user, schedule (`O/M/S/D`) | **Local:** `orchestrator`. **Lite:** `product_owner` subset (+`orchestrator` bookkeeping). **Full:** `mark` (`orchestrator`) → `context` (`developer`) → `score/ask/fold/ac/draft` (`product_owner`) → `panel` (`developer`, `tester`, `pentester`, `devops`) → `split` (5-role triage team drafts & votes; `orchestrator` breaks ties — D-1 decided) → `labels/unmark` (`orchestrator`). | `mark`/`labels`/`unmark`: `tracker.issue.label` (55); `draft`: `doc.accept.triage_decision` (40); `split`: `doc.accept.decomposition` (45); `create-children`: `tracker.issue.create` (65) | `Local · Lite · Full` | SaaS `issue-triage`/`triage-item-cycle` (`O/M/S`); Full Desktop cell (`D`, broken roles); Local (`D`, `"triager"`); Lite missing |
| `requirements` | Score clarity, ask ≤5 questions, fold answers, write requirements (AC, scope, NFRs), approve | Phase 1 of `work`, user (`O/M/D`) | `assess` → `ask` → `wait` (`orchestrator`) → `incorporate` → `write` (`product_owner`, scope+NFRs) → `approve` (human) | `ask`: `agent.ask.person` (101); `approve`: `doc.accept.acceptance_criteria` (55) | `Local · Lite · Full` | Full/Local (`O/D`); add scope/NFRs & Lite |
| `research` | Cited codebase, KB, git history, related PRs/issues, owners, pinned-version external docs | Question, pre-work, `triage` (`O/M/S/D`) | `kb-search` (Full) → `code-scan` → `history-prs-owners` → `external-docs` (`researcher`, pinned) → `freshness` (`researcher`) → `summarize` (`product_owner`) | `summarize`: `doc.accept.findings` (35) | `Local · Lite · Full` | SaaS `research` (`O/M/S`); Local stage only |
| `plan` | Ordered testable tasks, design-principles check, feasibility review, test-spec binding | User, phase of `work` (`O/M/S/D`) | `write-plan` → `principles-check` (`architect`) → `feasibility` (`developer`, `reviewer`, `tester`) → `tasks` (`developer`) → `test-spec` (`tester`) | `tasks`: `doc.accept.plan` (45); `test-spec`: `doc.accept.test_spec` (40) | `Local · Lite · Full` | Local `adl.plan` (`O/D`); SaaS `plan-generation` (`O/M/S`) |
| `spec` | Research feature, write reviewed epic + ordered stories with AC as repo files, open PR | User asks for spec/epic (`O/M/D`) | `research` (`researcher`) → `epic` & `stories` (`product_owner` + `reviewer`; Lite/Full adds `tech_writer` polish) → `deliver` (`orchestrator` bookkeeping) | `epic`/`stories`: `doc.accept.acceptance_criteria` (55); `deliver`: `git.push` (60), `forge.pr.create` (65) | `Local · Lite · Full` | Local `adl.spec` (`O/D`, PR #825); add Lite & Full |
| `ux-design` | User flow, token-grounded UI spec, all UI states, budgeted mockup, a11y audit, review | UI work or user (`O/M/S/D`) | `user-flow` → `ui-spec-tokens-states` → `mockup` → `a11y-audit` (`ux_designer`) → `review` (`reviewer`, `product_owner`) | `mockup`: `design.generation.create` (101); `review`: `doc.accept.ux_spec` (55) | `Local · Lite · Full` | Local stage (`ux_design.rs`); promote to root |
| `split-work` | Break oversized issue into 2–8 ordered child issues with parent & blocked-by links | `triage` split or user (`O/M/S/D`) | **Lite:** Lite team (`developer` drafts; `product_owner` & `tester` vote; `orchestrator` decides on tie or no agreement). **Full:** 5-role triage team (`developer` drafts; `product_owner`, `tester`, `pentester`, `devops` vote; `orchestrator` breaks ties — D-1 decided). Then `create-children` (`orchestrator`). | `split`: `doc.accept.decomposition` (45); `create-children`: `tracker.issue.create` (65) | `Lite · Full` | SaaS `issue-decomposition` (`O/M/S`) + `triage-split` |
| `adr` | Record architecture decision (context, options, trade-offs, choice) and review | End of design flows, user (`O/M/S/D`) | `draft-adr` (`architect`) → `review` (`reviewer`, `architect`) → `accept` (human) → `store` (`orchestrator`) | `accept`: `doc.accept.design` (55); `store`: `tracker.doc.publish` (65) | `Lite · Full` | SaaS `adr-authoring` already startable (`O/M`); add Lite & Desktop cell |
| `spike` | Throwaway prototype in scratch worktree answering one yes/no question; never merges | Feasibility unknown, user (`O/M/D`) | `question` (`architect`) → `scratch-worktree` (`orchestrator`) → `prototype-run` (`developer`) → `record-proof` (`researcher`) → `delete-worktree` (`orchestrator`) | `scratch-worktree`: `worktree.create` (20); `delete-worktree`: `worktree.remove.clean` (35) | `Lite · Full` | Missing |
| `tech-selection` | Compare libraries/tools (pinned docs, changelogs, health/license, build vs. buy) → ADR | New dependency/tool choice (`O/M/D`) | `candidates` & `docs-health-license` (`researcher`; Full adds `pentester` review) → `build-vs-buy` & `compare` (`architect`) → `review` (`reviewer`) → `adr` | `adr`: `doc.accept.design` (55) | `Lite · Full` | Missing |
| `design-principles` | `record` principles; `check` design/diff (SOLID/KISS/YAGNI/DRY/patterns/layering/domain); `audit` drift (Full) | Setup, review gate, schedule (`O/M/S/D`) | `record`: `infer` (`architect`) → human confirm. `check`: verdict table (`architect`/`reviewer`). `audit` (Full): `drift-scan` (`architect`) → issues. | `record` confirm: **no action yet**; `audit` issues: `tracker.issue.create` (65) | `Lite · Full` | Conventions storage only; no SOLID/KISS/YAGNI check |
| `solution-design` | NFRs, components, integrations, API contract & compat, data, topology, cost, failure modes, threat model, ADR | Multi-component/API design (`O/M/S/D`) | `nfrs` (`product_owner`, `architect`) → `components-apis-compat-data` (`architect`, skill `solution-architecture`) → `topology-cost` (`architect`, `devops`, `sre`) → `failures-threat-design` (`architect`) → `review-panel` (`reviewer`, `pentester`, `devops`, `sre`) → `adr` | `adr`: `doc.accept.design` (55) | `Full` | SaaS `design-proposal` (`O/M/S`); many prompts unused |
| `domain-model` | Glossary, bounded contexts, aggregates, domain events, context map, service boundaries | New domain or service split (`O/M/D`) | `glossary` (`product_owner`, `architect`) → `contexts-aggregates-events-map` (`architect`, skill `domain-architecture`) → `review` (`reviewer`, `product_owner`) → `adr` | `adr`: `doc.accept.design` (55) | `Full` | Missing |
| `network-design` | Topology, VPC/subnets, firewalls, LB, service connectivity, zero-trust, DNS, TLS, latency | New service network (`O/M/D`) | `topology-subnets-lb-zero-trust` (`architect` skill `network-architecture`, `devops`) → `dns-tls-latency` (`devops`, `sre`) → `diagram` (`architect`) → `security-review` (`pentester`) → `adr` → `hosting` | `adr`: `doc.accept.design` (55) | `Full` | Missing (only DNS/TLS verify in `hosting`) |
| `cloud-architecture` | Cloud services, managed vs. self-hosted, compute, multi-region, IAM design, landing zone, DR (RPO/RTO), cost, well-architected review | Cloud setup/migration (`O/M/D`) | `services-compute-region-iam` (`architect` skill `cloud-architecture`, `devops`) → `dr-cost` (`sre`, `devops`) → `well-architected-review` (`reviewer`, `sre`, `pentester`) → `adr` → `hosting` | `adr`: `doc.accept.design` (55) | `Full` | Missing (only host pick in `hosting`) |
| `enterprise-architecture` | TOGAF ADM: principles, vision, stakeholder map, baseline/target (B/D/A/T), gap analysis, migration roadmap, compliance | Org architecture cycle (`O/M/D`) | `principles-vision` (`architect` skill `enterprise-architecture`, `product_owner`) → `baseline-target` (`architect`, `devops`) → `gaps-roadmap` (`architect`, `product_owner`) → `compliance-review` (`architect`, `reviewer`) | `compliance-review`: `doc.accept.design` (55) | `Full` | Missing |

### 5.2 Code and Test (14 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `work` | End-to-end delivery from request or issue to merged PR (D14 `desktop-work`) | Build/fix request, issue (`O/M/S/D`) | `requirements` (`product_owner`) → `plan` (`architect`) → `coding`/`debug` → `ui-test` → `review` (`reviewer`) → `accept` (`product_owner`) → `deliver` (`orchestrator`) | `accept`: `doc.accept.review` (45); `deliver`: `git.push` (60), `forge.pr.create` (65), `forge.pr.merge.default` (95) | `Local · Lite · Full` | Local `adl.issue-to-pr` (`O/D`); Lite `issue-to-pr`; SaaS `single-issue-cycle` (`O/M/S`) |
| `coding` | TDD loop: design, red (multi-cycle option), green, red-review, refactor, verify (format/typecheck/targeted/full/coverage), self-review | Child of `work`, code task (`O/M/S/D`) | `design` (`developer`) → `red` (`tester`) → `green` (`developer`) → `red_review` (`reviewer`) → `refactor` (`developer`) → `verify` (`tester`, coverage) → `self_review` (`developer`, concurrency/async/i18n/a11y/flags/principles) | `red_review`: `doc.accept.review` (45); `commit`: `git.commit` (30) | `Local · Lite · Full` | Full/Local (`S/D`); align stages, add Lite, coverage & principles |
| `test-authoring` | Add tests to existing code, prove breaks caught via seeded mutations, measure coverage | Kind `test`, `coverage-audit`, user (`O/M/S/D`) | `pick-targets` → `characterization` → `write-tests` → `mutation-proof` (Lite/Full) → `coverage` (`tester`) → `review` (`reviewer`) | `review`: `doc.accept.review` (45) | `Local · Lite · Full` | Missing (Local drops `test`; SaaS writes doc only) |
| `refactor` | Behaviour-preserving refactor with tests frozen & green; modes for SOLID/KISS/YAGNI/DRY & patterns | Principle finding, debt, user (`O/M/S/D`) | `plan-refactor` (`architect`) → `characterization` (`tester`) → `apply-steps` (`developer`) → `prove-tests-unchanged` (`tester`) → `review` (`reviewer`) | `plan-refactor`: `doc.accept.plan` (45); `review`: `doc.accept.review` (45) | `Local · Lite · Full` | Missing (only cleanup step in `coding`) |
| `test-plan` | Risk-based test strategy traced to AC, or exploratory charter (`mode: exploratory`) | Pre-test complex feature, user (`O/M/S/D`) | `read-ac-risks` → `draft-plan-or-charter` (`tester`) → `trace-check` (`orchestrator`, 100% AC mapped) → `review` (`reviewer`, `developer`) → `accept` (human) | `accept`: `doc.accept.test_plan` (40) | `Lite · Full` | SaaS `test-plan-authoring` (41-13) + `exploratory-charter` (41-14) (`A` admin Studio/proxy only; no caller or schedule) |
| `golden-update` | Re-record snapshots for intended output change; reviewer approves each changed file | Intended output change (`O/M/D`) | `run-updater` (`tester`) → `diff-snapshots` (`orchestrator`) → `approve-each-file` (`reviewer`, human) → `verify` (`tester`) | `approve-each-file`: **no action yet** | `Lite · Full` | Missing (blocked by `tests_kept`) |
| `api-migration` | Move all callers from old API/major version to new in tested batches + optional shim | `tamma:deps-major`, user (`O/M/S/D`) | `inventory` (`researcher`) → `codemod-plan` (`developer`) → `batch-apply-test` (`developer`, `tester`) → `zero-old-refs` (`tester`) → `shim` (`developer`) → `review` (`reviewer`) | `codemod-plan`: `deps.upgrade.major` (65); `review`: `doc.accept.review` (45) | `Lite · Full` | Missing |
| `feature-flag` | Add flag (default off, both paths tested) or remove rolled-out flag + dead branch | User, end of `flag-rollout` (`O/M/S/D`) | `add`: wire default-off (`developer`) → test both paths (`tester`) → `review`. `remove`: delete flag/dead branch (`developer`) → zero refs (`tester`) → `review`. | `review`: `doc.accept.review` (45) | `Lite · Full` | Missing |
| `ui-test` | Before/after screenshots, pixel baseline, responsive viewports, full a11y scan + fix loop, browser e2e, optional demo capture | UI change in `work`, user (`O/M/S/D`) | `shots-baseline-responsive` (`tester`) → `a11y-scan` (`tester`/`ux_designer`) → `a11y-fix` (`developer`) → `browser-e2e` & `demo-capture` (`tester`) | blocking finding: `verify.blocking.accept` (101) | `Lite · Full` | Local `visual_verify` only (after-shots + contrast) |
| `backend-test` | OpenAPI/Pact contract tests, clean-DB integration (incl. up/down migration), queue/worker retry & idempotency tests | Backend/API/worker change (`O/M/S/D`) | `contract-tests` → `db-integration` → `queue-worker-tests` → `report` (`tester`) | `db-integration`: `db.migrate.local` (50) | `Lite · Full` | Missing |
| `concurrency` | Shared-state audit, sync primitive choice, race/deadlock fix, stress/race-detector proof; `async` mode proves cancel/timeout/backpressure | Race/deadlock/async issue (`O/M/D`) | `audit-primitive` (`architect`) → `fix-harden` (`developer`) → `stress-race-async-proof` (`tester`, TSan/`-race`/bounded memory) → `review` (`reviewer`) | `review`: `doc.accept.review` (45) | `Lite · Full` | Missing |
| `coverage-audit` | Measure line/branch coverage, rank critical gaps, write tests, mutation-kill survivors, prune useless tests (per-test approval) | Monthly schedule (Full), user (`O/M/S/D`) | `measure` (`tester`) → `rank-gaps` (`tester`, `developer`) → `test-authoring` → `mutation-kill` (`tester`) → `prune-useless` (`tester` + `reviewer` per test) | `prune-useless`: `checks.weaken` (95) | `Lite · Full` | Missing |
| `mobile-test` | iOS simulator / Android emulator build, launch & shot, UI suite, device matrix, gestures & offline/background | Mobile change, user (`O/M/D`) | `sim-build` (`developer`) → `launch-shot` → `ui-suite` → `device-matrix` → `gestures-offline` (`tester`) | `sim-build`: `xcode.build` (45); `gestures-offline`: `device.simulator.input` (45) | `Full` | Tools exist (`xcode.*`, `device.session.*`); no flow |
| `coverage-policy` | Measure baseline, human approves threshold, PR adds CI coverage enforcement job | Setup, user (`O/M/D`) | `baseline` (`tester`) → `approve-threshold` (human) → `configure-ci-job` (`devops`) → `verify-ci` (`tester`) | `approve-threshold`: **no action yet**; `configure-ci-job`: `fs.write.ci` (70) | `Full` | Missing |

### 5.3 Debug, Performance and Databases (14 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `debug` | Root-cause debug across local, runtime, staging, and prod (redacted/no-user-data on Full) + follow-ups | Unknown-cause bug, 3 green fails (`O/M/S/D`) | `intake` (`product_owner`) → `access` (`orchestrator`) → `gather` (`developer`; Full adds `sre`) → `instrument` (`developer`) → `reproduce-minimise` (`tester`, `bisect`/`flake-hunt`) → `hypothesize` → `experiment` → `rca` (`developer`) → `rca-review` (`reviewer`) → `fix` (`developer`) → `verify` (`tester`, anti-masking) → `review` → Full follow-ups (`db`/`add-logging`/`perf-investigation`) | `rca-review`: `doc.accept.diagnosis` (35); `review`: `doc.accept.review` (45) | `Local · Lite · Full` | Full/Local (`S/D`); Lite `bugfix-fast`; SaaS has fake blame/snippets |
| `bisect` | Verify good/bad SHAs with repro script, run `git bisect run`, return exact culprit SHA | Child of `debug`/`revert`/`hotfix`, user (`O/M/S/D`) | `verify-bounds` (`tester`) → `git-bisect-run` (`developer`) → `record-culprit` (`orchestrator`) | `git-bisect-run`: `git.switch.ref` (20) | `Local · Lite · Full` | Missing |
| `flake-hunt` | Rerun N times (varied order/seed/parallelism), classify root cause, fix, prove 0/N failures | Child of `debug`/`regression-management`, user (`O/M/S/D`) | `rerun-baseline` → `classify` (`tester`) → `fix` (`developer`) → `rerun-proof` (`tester`, 0/N) → `review` (`reviewer`) | `review`: `doc.accept.review` (45) | `Local · Lite · Full` | Missing (`ci-health` only quarantines) |
| `perf-investigation` | One flow (`kind`: `cpu`, `memory`, `startup`, `bundle`, `web-vitals`, or `db`): budget, N-run baseline, profile, optimize, prove gain beyond noise | Perf issue, `debug` follow-up (`O/M/S/D`) | `budget` (`architect`; Full adds `sre`) → `baseline` → `profile` (Full `db` calls `db-profile`) → `analyse` → `optimise` (`developer`) → `prove-delta` (`tester`, > noise) → `review` (`reviewer`) | `review`: `doc.accept.review` (45) | `Lite · Full` | Missing everywhere |
| `data-model-design` | Design schema entities, keys, constraints, expand/contract migration strategy, schema review; feeds `db` | Schema change, user (`O/M/D`) | `design-schema` & `migration-strategy` (`dba`, `architect`) → `schema-review` (`reviewer`, `developer`) → `accept` (human) → `db` | `accept`: `doc.accept.design` (55) | `Lite · Full` | Prompts only |
| `load-test` | Ramped traffic at non-prod env, p50/p95/p99, error %, RPS, saturation point, optional soak | Pre-launch, capacity, user (`O/M/D`) | `scenario` (`tester`, `sre`) → `env-gate` (human if prod-like) → `ramp-run` (`tester`) → `soak` & `report` (`sre`) | `env-gate`: **no action yet** | `Full` | Missing |
| `perf-regression-gate` | Add CI benchmark gate with thresholds (`setup`); scheduled verify it still runs (`check`) | End of `perf-investigation`, schedule (`O/M/S`) | `setup`: `add-bench-job` (`devops`) → `verify` (`tester`) → PR. `check`: verify active (`devops`). | `add-bench-job`: `fs.write.ci` (70); `PR`: `forge.pr.create` (65) | `Full` | Missing |
| `db` | Safe DB ops (`read`, `data-fix`, `migration`, `rollback`, `backfill`, `seed`) with env gate, backup check, dry-run count match | User, `debug`, `data-model-design`, `db-profile` (`O/M/S/D`) | `access-gate` (human on staging/prod) → `backup-check` (`dba`, `sre`) → execute (`dba`) → `review` (`reviewer`) → `verify-counts` (`orchestrator`) | `access-gate`/`execute`: `db.read.shared` (60), `db.read.production` (90), `db.write.shared` (95), `db.migrate.shared` (95), `db.write.production` (101), `db.migrate.production` (101), `db.drop.shared` (101) | `Full` | SaaS (`A` admin Studio/proxy only); add `rollback`/`backfill`/`seed` & Desktop cell |
| `db-profile` | Slow-query log, `EXPLAIN` (ANALYZE off-prod), N+1 detection, index/rewrite via `db`, prove cost & ms drop | Slow DB alert, `perf-investigation` (`O/M/S`) | `slow-log` (`dba`, `sre`) → `explain-n-plus-one` (`dba`, `developer`) → `propose-index` (`dba`, `architect`) → `db(migration)` → `prove-delta` (`tester`) | `slow-log`: `db.read.production` (90) | `Full` | Missing |
| `db-health` | Scheduled checks: pool waits, locks/deadlocks, bloat/vacuum, replication lag, integrity, DB grants, backups | Schedule, user (`O/M/S`) | `pool-locks-bloat-repl-backups` (`dba`, `sre`) → `integrity` (`dba`) → `grant-audit` (`pentester`, `dba`) → `file-issues` (`orchestrator`) | `file-issues`: `tracker.issue.create` (65) | `Full` | Missing |
| `restore-drill` | Restore latest backup (DB or data store) to scratch env, verify integrity & row counts, measure RTO | Quarterly schedule, user (`O/M/S`) | `pick-backup` & `restore-scratch` (`dba`, `sre`) → `verify-counts` (`tester`) → `measure-rto` (`orchestrator`) → `teardown` & `report` (`dba`, `sre`) | `restore-scratch`: **no action yet** | `Full` | Missing (merges `backup-restore-drill`) |
| `add-logging` | Add permanent log/trace/metric at blind spot, audit no secrets/PII, prove emitted-line test | `debug` follow-up, user (`O/M/S/D`) | `write-logging` (`developer`) → `secret-pii-audit` (`pentester`) → `emit-test` (`tester`) → `review` (`reviewer`) → PR | `PR`: `forge.pr.create` (65) | `Full` | SaaS (`A` admin Studio/proxy only); add starters & Desktop cell |
| `server-access` | Short, gated, time-limited, audited shell session on a server for one stated purpose | `debug`, incident, user (`O/M/S`) | `validate` (`orchestrator`) → `approval-gate` (human) → `scoped-session` (`sre`) → `close-audit` (`orchestrator`) | `approval-gate`/`scoped-session`: `env.shell` (85) | `Full` | SaaS (`A` admin Studio/proxy only); add starters |
| `user-data-access` | Break-glass approved query returning aggregate counts only, never raw PII | `debug`, user (`O/M/S`) | `scope-reason` (`developer`) → `approval-gate` (human) → `counts-only` (`developer`) → `redaction-audit` (`orchestrator`) | `approval-gate`/`counts-only`: `env.userdata.read` (90) | `Full` | SaaS (`A` admin Studio/proxy only); add starters |

### 5.4 Review, Ship, Ops, Security and Support (27 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `git-commit-push` | Stage (incl. partial hunks), pre-commit secret check, model-written message, approve, commit, push | User, delivery (`O/M/D`) | `stage` (`developer`) → `secret-check` (`orchestrator`) → `write-message` (`developer`) → `approve` (gate) → `commit-push` (`orchestrator`) | `commit-push`: `repo.commit` (40), `repo.push` (60) | `Local · Lite · Full` | Full/Local (`O/D`); add message, partial hunks & Lite |
| `repo-hygiene` | Scan secrets, generated files, missing `.gitignore`; fingerprinted propose → approve → apply | `new-project`, `repo_pulled`, user (`O/M/S/D`) | `scan` (deterministic) → `propose` (`developer`) → `approve` (human, insist on secrets) → `apply` (`orchestrator` bookkeeping) → Full hands tracked secret to `secret-leak-response` | `apply`: `repo.ignore.add` (80), `repo.untrack` (85), `secret.gitignore.add` (101) | `Local · Lite · Full` | Full/Local (`O/S/D`); add Lite |
| `branch-sync` | Merge/rebase base into branch, resolve conflicts (escalating migrations/CI to human), re-test | Base push, PR conflict, user (`O/M/S/D`) | `sync-base` (`orchestrator`) → `resolve-conflicts` (`developer`, human for migrations/CI) → `verify` (`tester`) → `push` (`orchestrator`) | `push`: `git.push` (60) | `Lite · Full` | SaaS (`S`); Local aborts on conflict |
| `branch-cleanup` | Delete merged/stale Tamma branches and prune finished local worktrees safely | Schedule (Full), user (`O/M/S/D`) | `list-candidates` → `policy-filter` → `delete-prune` (`orchestrator`) | `delete-prune`: `git.branch.delete.local` (35), `worktree.remove.clean` (35), `git.branch.delete.remote.own_merged` (70) | `Lite · Full` | SaaS (`S`) + Local worktree prune |
| `pr-review-feedback` | Classify review threads, fix code, pass gates, reply & resolve, re-request review | PR review webhook, user (`O/M/S/D`) | `collect` (`orchestrator`) → `classify` (`reviewer`) → `fix` (`developer`) → `verify-panel` (`tester`, `reviewer`; Full adds `pentester`) → `reply-rerequest` (`developer`, `orchestrator`) | `reply-rerequest`: `forge.pr.comment` (65), `forge.pr.reviewers.request` (65) | `Lite · Full` | SaaS (`S`) |
| `revert` | Find culprit (given SHA or `bisect`), revert commit, resolve conflicts, PR, CI, merge gate | `ci-health`, incident, user (`O/M/S/D`) | `culprit` (`developer`/`bisect`) → `revert-commit` (`developer`) → `open-pr` (`orchestrator`) → `verify` (`tester`) → `merge-gate` (human) | `open-pr`: `forge.pr.create` (65); `merge-gate`: `forge.pr.merge.default` (95) | `Lite · Full` | Inline in SaaS `ci-health` only |
| `backport` | Cherry-pick merged fix to release/target branch, resolve conflicts, PR, CI, merge gate | `backport:<branch>`, `hotfix`, user (`O/M/S/D`) | `cherry-pick` & `resolve` (`developer`) → `verify` (`tester`) → `open-pr` (`orchestrator`) → `merge-gate` (human) | `open-pr`: `forge.pr.create` (65); `merge-gate`: `forge.pr.merge.non_default` (80), `forge.pr.merge.default` (95) | `Lite · Full` | Missing |
| `pr-review` | External PR review: panel (correctness, principles, perf, tests, security) + scan → submit review on forge | Review requested, `pr-triage-sweep`, user (`O/M/S/D`) | `fetch` (`orchestrator`) → `panel` (`reviewer`, `architect`, `tester`, `pentester`) → `security-scan` (`pentester`) → `compose` (`reviewer`) → `submit-on-forge` (`orchestrator`) | `submit-on-forge`: `forge.pr.review.comment` (65), `forge.pr.review.request_changes` (75), `forge.pr.approve.others` (90) | `Full` | SaaS `code-review-panel` + `diff-review` (41-17A) internal only |
| `hotfix` | Branch from prod tag, fix, fast review, patch `release` (`prepare` → human gate → `publish`, which deploys once), `backport` to main | Sev1/2 incident, user (`O/M/S`) | `branch-tag` (`orchestrator`) → `fix` (`developer`, `tester`) → `fast-review` (`reviewer`, `pentester`) → `release(prepare)` → human gate → `release(publish)` (single deploy) → `backport` | `branch-tag`: `git.branch.create.remote` (60); `publish` gate: `git.release.publish` (90), `deploy.production` (101) | `Full` | Missing |
| `release` | Two phases: `prepare` (blockers → semver → plan → notes/changelog → release PR merged; **zero auto-deploy, tags, or releases**) and `publish` (gate → tag/release → `artifact-publish` → single `deployment-pipeline` → announce) | Schedule, `release-train`, user (`O/M/S`) | `prepare`: `blockers` (`orchestrator`) → `plan` (`product_owner`) → `notes-changelog` (`tech_writer`) → `release-pr` (human merge; auto-deploy suppressed). `publish`: `gate` (human) → `tag-release` (`orchestrator`) → `artifact-publish` (`devops`) → `deployment-pipeline` → `announce` (`tech_writer`). | `release-pr` merge: `forge.pr.merge.default` (95); `tag-release`: `git.tag.push` (85), `git.release.publish` (90); `announce`: `message.send.team` (85), `message.send.outside` (95) | `Full` | SaaS (`M/S`); split prepare/publish, suppress prepare auto-deploy, add artifacts & announce |
| `flag-rollout` | Ramp flag 1% → 10% → 50% → 100% with health checks & gates per step → `feature-flag(remove)` | Flagged feature, user (`O/M/S`) | Per step: `ramp` (`devops`) → `health` (`sre`) → `gate` (human/dial) → at 100%: `feature-flag(remove)` | `ramp`/`gate`: **no action yet** | `Full` | Missing |
| `dependency-updates` | Audit deps (incl. base & CI images), group patches/minors, test, PR; route breaking majors to `api-migration` | Weekly schedule, CVE, user (`O/M/S`) | `audit` (`pentester`) → `bump` (`developer`, `devops`) → `verify` (`tester`) → `pr-gate` (`orchestrator`) → majors → `api-migration` | `bump`: `deps.add` (55); `pr-gate`: `forge.pr.create` (65) | `Full` | SaaS (`S`); add images & `api-migration` |
| `security-scan` | Secret, dependency, SAST, and container-image scans; block on high/critical | PR gate, `pr-review`, `container-image`, user (`O/M/S/D`) | `run-scanners` (`pentester`) → `evaluate-gate` & `post-findings` (`orchestrator`) | `post-findings`: `forge.pr.comment` (65) | `Full` | SaaS (`S`); add image-scan mode |
| `incident-response` | Triage alert, collect redacted telemetry, gated mitigations (rollback/flag-off/revert/hotfix/runbook), status cadence, RCA, postmortem, runbook | Alert, health fail, sev1/2 support, user (`O/M/S`) | `triage-roles` & `telemetry` (`sre`) → `mitigate` (`sre`, gated) → `status` (`tech_writer`) → `rca` (`sre`, `developer`) → `postmortem` → `runbook(write)` | `mitigate`: `cloud.resource.restart.production` (101), `deploy.rollback.production` (101); `status`: `message.send.team` (85), `message.send.outside` (95) | `Full` | SaaS 41-22 (`M`); add alert/mitigations/runbook/Desktop bridge |
| `emergency-rollback` | Roll production back to last known-good release from deploy history with mandatory human approval | Prod `incident-response`, prod smoke fail, user (`O/M/S`) | `resolve-last-good` (`orchestrator`) → `approval-gate` (mandatory human) → `recheck-not-superseded` (`orchestrator`) → `rollback` (`sre`/`devops`) → `smoke` (`tester`) | `approval-gate`/`rollback`: `deploy.rollback.production` (101) | `Full` | SaaS 41-31 (`M/S`); add smoke & bridge |
| `postmortem` | Timeline from DCB events, blameless postmortem, panel review, tracked follow-up issues | End of `incident-response`, user (`O/M/S`) | `timeline` (`orchestrator`) → `draft` (`sre`) → `review` (`reviewer`, `developer`, `product_owner`) → `file-actions` (`orchestrator`) | `review`: `doc.accept.prose` (35); `file-actions`: `tracker.issue.create` (65) | `Full` | SaaS `incident-postmortem` sub-flow (41-22); promote |
| `regression-management` | Sweep quarantined tests, `flake-hunt` each, re-enable PR after N green runs | Schedule (`regression-management`), user (`O/M/S`) | `list-quarantined` (`orchestrator`) → `flake-hunt` (`tester`, `developer`) → `re-enable-pr` (`orchestrator`) → `prove-n-green` (`tester`) | `re-enable-pr`: `forge.pr.create` (65) | `Full` | Allowlisted schedule ID only; no flow |
| `security-audit` | Whole-repo SAST, dependency advisories, licenses, secret history, threat gaps → severity issues | Schedule (`security-audit`), user (`O/M/S`) | `sast-deps-licenses-history` (`pentester`) → `threat-gaps` (`pentester`, `architect`) → `file-issues` (`orchestrator`) | `file-issues`: `tracker.issue.create` (65) | `Full` | Allowlisted schedule ID only; no flow |
| `threat-model` | STRIDE threat-model **design** for auth/data/external inputs, followed by independent security **review** | `solution-design`, auth/data plan, user (`O/M/S/D`) | `draft-threat-model` (`architect`, skill `security-design`) → `security-review` (`pentester`) → `accept` (human) → `link-to-plan` (`orchestrator`) | `accept`: `doc.accept.threat_model` (60) | `Full` | Prompt & `ThreatModel` type only |
| `access-review` | Quarterly inventory of collaborators, deploy keys, tokens, CI secret names, server accounts → stale-grant issues | Quarterly schedule, user (`O/M/S`) | `inventory` (`orchestrator`) → `least-privilege-review` (`pentester`) → `file-stale-issues` (`orchestrator`, human removes) | `file-stale-issues`: `tracker.issue.create` (65) | `Full` | Missing |
| `secret-leak-response` | Private issue, rotate via `secret-rotation`, human decides git history rewrite, verify old secret dead | `repo-hygiene` tracked secret, scan, user (`O/M/S`) | `private-issue` (`orchestrator`) → `secret-rotation` (`devops`/`sre`) → `history-decision` (human) → `verify-revoked` (`pentester`) | `private-issue`: `tracker.issue.create` (65); `history-decision` rewrite: `git.push.force.shared` (101) | `Full` | Missing (`repo-hygiene` stops at `secret-tracked-rotate`) |
| `secret-rotation` | Zero-downtime rotation of customer secret (by name): find consumers, rotate, verify, retire old | `secret-leak-response`, schedule, user (`O/M/S`) | `find-consumers` (`researcher`) → `rotate` (human/provider) → `verify-consumers` & `retire-old` (`sre`) | `rotate`: `secret.rotate` (101), `secret.write` (101) | `Full` | Missing (`rotate-secret` is platform-only) |
| `tech-debt-triage` | Scan repo (complexity, TODOs, churn, deprecations) or fetch filed `tech-debt` issues, rank, triage, label | Schedule (`tech-debt-triage`), user (`O/M/S`) | `fetch` (`orchestrator` bookkeeping) / `scan` (`architect`) → `rank-triage` (`architect`, `product_owner`) → `label-file` (`orchestrator` bookkeeping) | `label-file`: `tracker.issue.label` (55), `tracker.issue.create` (65) | `Full` | SaaS 41-11 (`M/S`) triages filed issues; add repo scan + bridge |
| `support-triage` | Intake user report, ask missing repro, search duplicates, impact severity + SLA + area + owner, ack, hand off | User bug report, helpdesk (`O/M/S`) | `intake-ask` (`support`) → `dupe-search` (`support`, `researcher`) → `severity-area-owner` (`support`) → `ack` (`support`) → `hand-off` (`orchestrator` starts `triage`/`incident-response`) | `ack`: `message.send.outside` (95) | `Full` | Missing |
| `escalation` | Shared escalation lifecycle (replaces 13 one-way events): open, hand-off, remind & bump tier, resolve & clear `needs-human` (never auto-resumes Stopped runs) | Any escalation, `needs-human`, `tamma-error` (`O/M/S/D`) | `open` → `handoff` → `remind-bump-tier` → `resolve-clear-label` (`orchestrator`, human; respects Stop interruption guard) | `resolve-clear-label`: `tracker.issue.label` (55) | `Full` | Fragmented across 13 one-way `*.ESCALATED` events |
| `runbook` | `write` (via `docs-task`), `follow` (one gated step at a time, logged, escalate on fail), `review` (vs. live), `rehearse` (safe env) | New service, incident, schedule, PR (`O/M/S`) | `write`: `docs-task(runbook)` (`tech_writer`, `sre`). `follow`: per-step `gate` → `run` (`sre`) → `log` (`orchestrator`). `review`/`rehearse`: `sre` → PR. | `follow` per-step `gate`: **no action yet**; `review`/`rehearse` PR: `forge.pr.create` (65) | `Full` | `docs-task` `docType=runbook` already exists (`DocsWork.cs:32-37`); add `follow`/`review`/`rehearse` |
| `shift-handover` | Gather shift log, open incidents & escalations → handover note → next on-call acknowledges | Shift-end schedule, user (`O/M/S`) | `gather-log` & `draft-handover` (`sre`) → `acknowledge` (human) | `acknowledge`: **no action yet** | `Full` | Missing |

### 5.5 DevOps, SRE and Infrastructure (26 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `new-project` | Branching onboarding (merges D14 `new-project` + SaaS `project-setup`): git/remote, `AGENTS.md`, test/lint discovery, `repo-hygiene`; Full adds dev-setup & CI check; zero cron | `project_added`, user (`O/M/S/D`) | `probe` (deterministic) → `git-instructions` (`developer`; Lite/Full `tech_writer`) → `check-discovery` (`developer`) → `repo-hygiene` → Full `dev-setup-verify` (`devops`) → `relay` (`orchestrator`) | `git-instructions`: `fs.write.agent_instructions` (70) | `Local · Lite · Full` | D14 designs `new-project`; SaaS `project-setup` (`M`, `Tamma.Api/Program.cs:4012-4015`) |
| `pipeline-setup` | Design & PR CI/CD pipeline (build, test, scan, package, deploy per env), verify on test commit | `new-project`/`hosting` gap, user (`O/M/S`) | `inspect-design` (`devops`) → `open-pr` (`orchestrator`) → `verify-test-commit` (`tester`) → `merge-gate` (human) | `open-pr`: `fs.write.ci` (70), `forge.pr.create` (65); `merge-gate`: `forge.pr.merge.default` (95) | `Full` | Prompt only (`configure-cicd`) |
| `ci-health` | Broken-main diagnosis (calls `revert`), flaky quarantine, `ci-only-debug` (CI vs. local diff), main coverage trend | Red main, flake detector, user (`O/M/S`) | `broken`: `diagnose` (`devops`) → `ci-only-debug` (`devops`, `developer`) → `revert`/issue. `quarantine`: PR (`tester`). `trend`: coverage (`tester`). | `quarantine` PR: `checks.weaken` (95), `forge.pr.create` (65) | `Full` | SaaS (`S`); add `ci-only-debug`, `revert` call, coverage trend |
| `ci-maintenance` | Measure CI timings & cache hits, optimize/add jobs (incl. format check), prove median drop | Slow CI, user (`O/M/S`) | `measure` → `edit-ci` (`devops`) → PR → `compare-timings` (`tester`) → `merge-gate` (human) | `edit-ci`: `fs.write.ci` (70); `merge-gate`: `forge.pr.merge.default` (95) | `Full` | Missing |
| `toolchain-upgrade` | Upgrade runtime, compiler, SDK, or CI images, fix breakage, verify CI green | EOL schedule, user (`O/M/S`) | `detect` (`devops`) → `bump-fix` (`devops`, `developer`) → `verify` (`tester`) → PR | `bump-fix`: `deps.upgrade.major` (65); `PR`: `forge.pr.create` (65) | `Full` | Missing |
| `artifact-publish` | Reproducible build, scan, sign & provenance, push to registry, record digest; `retention` prunes old undeployed | Release tag (`release`), schedule (`O/M/S`) | `build` (`devops`) → `scan` (`pentester`) → `sign-push-record` (`devops`, `orchestrator`) | `sign-push-record`: `pkg.publish.private` (90), `pkg.publish.public` (101); `retention` prune: **no action yet** | `Full` | Missing |
| `container-image` | `write` / `slim` / `base-update`: non-root multi-stage Dockerfile, build, scan CVEs, prove size & CVE delta | New service, CVE, schedule, user (`O/M/S`) | `baseline` → `edit-dockerfile` → `build` (`devops`) → `scan` (`pentester`) → `prove-delta` (`tester`) → PR | `PR`: `forge.pr.create` (65) | `Full` | Missing |
| `preview-env` | Deploy PR head to isolated env, post URL, smoke check; tear down on PR close/merge | PR webhooks (`S`) | `deploy-preview` (`devops`) → `smoke` (`tester`) → `post-url` (`orchestrator`) → close: `teardown` (`devops`) | `deploy-preview`: `deploy.dev` (70); `post-url`: `forge.pr.comment` (65); `teardown`: `infra.destroy` (101) | `Full` | Missing |
| `hosting` | Hosting & IaC (Dockerfiles/k8s/Helm/Terraform), real tool plan in PR, post-apply empty plan, QA/UAT/staging/prod readiness | New app, infra request, design flows (`O/M/S`) | `gate` → `write-iac-plan-pr` (`devops`) → `secrets-check` → `apply-empty-plan` (`devops`) → `readiness` (`sre`, `tester`) | `write-iac-plan-pr`: `forge.pr.create` (65); `apply-empty-plan`: `infra.apply` (95) (non-prod), prod apply: **no action yet** | `Full` | SaaS (`A`); add real plan, empty-plan check, QA/UAT, readiness |
| `deployment-pipeline` | Chart/compose-aware deploy across dev/QA/UAT/staging/prod with freeze check, change record, smoke per env, optional canary; env-scoped rollback | Release publish, merged main, user (`O/M/S`) | `freeze-change-record` (`orchestrator`) → per env: `gate` (human on prod) → `deploy` (`devops`) → `canary` (`sre`, opt) → `smoke` (`tester`) → fail: **non-prod** runs env-scoped revert (`devops`); **prod** opens `emergency-rollback` (mandatory human approval) | `deploy`: `deploy.dev` (70), `deploy.qa` (75), `deploy.uat` (80), `deploy.staging` (85), `deploy.production` (101); non-prod revert: `deploy.rollback.nonprod` (80) | `Full` | SaaS (`S`); add smoke, canary, freeze, env-scoped recovery |
| `iac-drift` | Scheduled read-only IaC plan + env parity & GitOps sync check; classify & file issue or reconcile PR | Schedule, user (`O/M/S`) | `plan-parity` → `classify` (`devops`) → `issue-or-reconcile-pr` (`orchestrator`) | `issue-or-reconcile-pr`: `tracker.issue.create` (65), `forge.pr.create` (65) | `Full` | Missing |
| `iac-state` | Plan state import/move/backend migrate → mandatory human approval → locked run → empty plan | User (`O/M`) | `plan` (`devops`) → `approve` (human) → `locked-apply` → `empty-plan` (`devops`) | `approve`/`locked-apply`: **no action yet** | `Full` | Missing |
| `decommission` | Inventory infra/DNS/secrets/data/dashboards/alerts → drain & archive → human approval → IaC destroy → cleanup → docs | User (`O/M`) | `inventory` (`sre`, `devops`) → `drain-archive` (`sre`) → `approve` (human) → `destroy-clean` (`devops`) → `docs` (`tech_writer`) | `drain-archive`: `cloud.resource.restart.production` (101); `approve`/`destroy-clean`: `infra.destroy` (101) | `Full` | Missing |
| `prod-logging-setup` | `setup`: redacted prod logging, retention, checked dashboards & SLO alerts; `check`: daily verify | Readiness, daily schedule (`O/M/S`) | `setup`: `plan` (`sre`) → `implement` (`devops`) → `redaction-audit` (`pentester`) → `verify` (`sre`). `check`: `monitor-health` (`sre`). | `implement`: `env.config.change` (85) | `Full` | SaaS (`S`); make alerts/dashboards checked outputs |
| `slo-setup` | Define SLIs from telemetry, agree SLOs with PO, burn-rate alerts, golden-signal dashboard, error-budget policy | Readiness, user (`O/M`) | `slis` (`sre`) → `agree-slos` (`sre`, `product_owner`) → `alerts-dashboard` (`sre`, `devops`) → `policy` (human approve) | `policy` approve: **no action yet** | `Full` | Missing |
| `reliability-review` | Monthly per service: SLO/budget, incidents & overdue postmortem actions, alert noise, toil, capacity → ranked issues | Monthly schedule, user (`O/M/S`) | `collect-analyse` (`sre`) → `file-issues` (`orchestrator`) | `file-issues`: `tracker.issue.create` (65) | `Full` | Missing |
| `capacity-review` | Metrics, storage growth, autoscale fit, cloud spend vs. budget → shortfall & rightsizing issues | Schedule (`capacity-review`), user (`O/M/S`) | `read-metrics-bills` & `forecast-rightsize` (`sre`, `devops`) → `file-issues` (`orchestrator`) | `file-issues`: `tracker.issue.create` (65) | `Full` | Allowlisted schedule ID + prompt only |
| `resilience-test` | `chaos` / `game-day` in non-prod: inject fault/scenario, compare recovery with SLOs, debrief, issues | Pre-launch, schedule, user (`O/M/S`) | `scenario` (`sre`) → `env-gate` (human) → `inject-compare` (`sre`) → `debrief-issues` (`sre`, `orchestrator`) | `env-gate`/`inject-compare`: **no action yet**; `debrief-issues`: `tracker.issue.create` (65) | `Full` | Missing |
| `toil-automation` | Automate top toil item from `reliability-review` and prove drop in toil hours | `reliability-review`, user (`O/M/S`) | `pick` (`sre`) → `design-implement-test` (`devops`/`developer`, `tester`) → `measure-drop` (`sre`) | `design-implement-test`: `forge.pr.create` (65) | `Full` | Missing |
| `oncall-setup` | Team/hours, rotation & overrides, paging wiring, handover schedule feeding `shift-handover` | New service/team, user (`O/M`) | `rotation` (`sre`, human) → `paging` (`sre`) → `schedule-handover` (`orchestrator`) → `test-page` (`sre`) | `schedule-handover`: `schedule.create` (40); `rotation`/`paging`: **no action yet** | `Full` | Missing |
| `host-maintenance` | `patch` / `os-upgrade` in waves (non-prod first), approval per env, apply, health & smoke | Monthly schedule, CVE, user (`O/M/S`) | `waves` (`devops`) → per env: `approve` (human on prod) → `apply` (`devops`) → `health-smoke` (`sre`) | `approve`/`apply` (remote host): **no action yet** | `Full` | Missing |
| `cert-watch` | Daily TLS expiry check per domain; auto-renew where supported else file issue; verify served | Daily schedule, user (`O/M/S`) | `check-expiry` (`sre`) → `renew-or-file` (`devops`/`orchestrator`) → `verify-served` (`sre`) | `renew-or-file` issue: `tracker.issue.create` (65); TLS renew: **no action yet** | `Full` | Missing |
| `dns-change` | Lower TTL, apply record (prod mandatory human gate), verify externally, restore TTL | `hosting`, user (`O/M/S`) | `lower-ttl` (`devops`) → `approve` (prod human) → `apply` (`devops`) → `verify-external` (`sre`) → `restore-ttl` (`devops`) | `approve`/`apply` DNS: **no action yet** | `Full` | Missing |
| `access-change` | Permanent IAM/repo/cloud access: least-privilege check, owner approval, apply via IaC, expiry reminder | Access request (`O/M`) | `least-privilege` (`pentester`) → `owner-approve` (human) → `apply-iac` (`devops`) → `record-remind` (`orchestrator`) | `owner-approve`/`apply-iac`: `access.change` (101) | `Full` | Missing (Desktop gate only) |
| `compliance-evidence` | Query DCB events per control (approvals, scans, gates, access reviews, restore drills) → evidence pack + gaps | Audit schedule, user (`O/M/S`) | `map-controls` (`pentester`) → `query-dcb` (`orchestrator`) → `compile-pack` (`tech_writer`) → `file-gaps` (`orchestrator`) | `file-gaps`: `tracker.issue.create` (65) | `Full` | Missing |
| `change-freeze` | Open calendar freeze (gates return "hold" for non-urgent changes), route exceptions via `escalation`, close | Freeze calendar, user (`O/M/S`) | `open-freeze` → `hold-and-exceptions` (`escalation`) → `close-freeze` (`orchestrator`) | `open-freeze`/`close-freeze`: **no action yet** | `Full` | Missing |

### 5.6 Docs, Team, Project Management, Scrum and Status (23 jobs)

| ID | What it does | Triggers & Reach | Steps & role per step | Decision actions (matrix v2) | Tiers | Today (verified on `main`) |
|---|---|---|---|---|---|---|
| `docs-task` | Write/update docs (`user` [proposed alias `user-guide`], `api`, `readme`, `contributing`, `migration-guide`, `architecture`, `code-comments`, `runbook`) or PR `impact` | PR impact, `docs-drift-scan`, user (`O/M/S/D`) | `write-or-impact` (`tech_writer`; `architect` for `architecture`; `developer` for `code-comments`) → `review` (`reviewer`, `tech_writer`) → `revise` (≤1) → `commit-or-issue` | `commit-or-issue`: `git.commit` (30), `tracker.issue.create` (65) | `Lite · Full` | SaaS (`S`; modes `task`/`impact` [`DocsWork.cs:18-22`], `docType`s `user`/`api`/`runbook` exist); add new types & Lite |
| `diagram-update` | Draft Mermaid diagram, verify render exits 0, review, commit | Design change, user (`O/M/D`) | `draft` (`architect`) → `render-check` (`orchestrator`) → `review` (`reviewer`) → `commit` (`orchestrator`) | `commit`: `git.commit` (30) | `Lite · Full` | Missing |
| `meeting-actions` | Extract action items from meeting notes, human confirms, create linked issues with owners | User pastes notes (`O/M/D`) | `extract` (`product_owner`, `tech_writer`) → `confirm` (human) → `create-issues` (`orchestrator`) | `confirm`/`create-issues`: `tracker.issue.create` (65) | `Lite · Full` | Missing |
| `docs-drift-scan` | Scheduled scan of merges since last run to find stale docs → file issues or start `docs-task` | Schedule, user (`O/M/S`) | `collect-merges` (`researcher`) → `review-drift` (`tech_writer`, `researcher`) → `file-or-update` (`orchestrator` bookkeeping / `docs-task`) | `file-or-update`: `tracker.issue.create` (65) | `Full` | Missing |
| `onboarding` | Verify setup, refresh `CONTRIBUTING` (`docs-task`), pick starter issues, start `mentorship` | New developer, user (`O/M`) | `scan-setup` (`developer`) → `docs-task(contributing)` (`tech_writer`) → `pick-issues` (`product_owner`) → `mentorship` | `pick-issues`: `tracker.issue.label` (55) | `Full` | Missing |
| `mentorship` | Coach developer through story with assessment and teaching reviews (real gates, no fake fallback) | `onboarding`, user (`O/M/S`) | `assess` (`product_owner`) → `guide-review` (`developer`, `reviewer`) → `real-gates` (`tester`) → `complete` | `complete`: `doc.accept.review` (45) | `Full` | SaaS (`M`); remove simulated coverage fallback |
| `backlog-prioritization` | Rank backlog by value/risk/dependencies, accept, apply order to tracker | Pre-planning, `sprint-review`, user (`O/M/S`) | `gather` (`researcher`) → `rank` (`product_owner`) → `review` (`reviewer`, `architect`) → `accept` (human) → `apply` (`orchestrator` bookkeeping) | `accept`: `doc.accept.backlog_ordering` (45); `apply`: `tracker.backlog.apply` (60) | `Full` | SaaS (`O/M`); wire triggers & bridge |
| `backlog-refinement` | Story repair, AC if missing, split if big, multi-role estimate, DoR check, dupe/stale cleanup, mark ready | Pre-sprint schedule, user (`O/M/S`) | `select` (`scrum_master`, `product_owner`) → `story-ac` (`product_owner`) → `split-work` → `estimate` (`developer`, `tester`, `architect`) → `dor` (`scrum_master`, `product_owner`) → `mark-ready` (`orchestrator` bookkeeping) | `mark-ready`: `tracker.issue.label` (55), `tracker.issue.status` (60) | `Full` | Missing (merges `backlog-grooming`) |
| `sprint-planning` | Velocity from closed iterations, open iteration, sprint goal, plan within capacity, team review, PO accept, commit | Sprint start, user (`O/M/S`) | `velocity` (`scrum_master`, `researcher`) → `open-iteration` (`orchestrator` bookkeeping) → `goal-plan` (`product_owner`, `scrum_master`) → `team-review` (`developer`, `tester`, `architect`) → `po-accept` (human) → `commit` (`orchestrator` bookkeeping) | `open-iteration`: `tracker.iteration.create` (65); `po-accept`: `doc.accept.sprint_plan` (95); `commit`: `tracker.iteration.apply_plan` (70) | `Full` | Prompts + apply endpoint only; add `goal` |
| `daily-scrum` | Snapshot burndown, flag stale/blocked, anchored standup digest, track impediments, start blocker diagnosis | Daily schedule, user (`O/M/S`) | `snapshot-stale` (`scrum_master`, `researcher`) → `digest` (`scrum_master`, `tech_writer`) → `impediments-blockers` (`scrum_master`, `developer`) → `relay` (`orchestrator`) | `impediments-blockers`: `tracker.issue.comment` (65) | `Full` | SaaS `standup-synthesis` (41-7) only |
| `sprint-review` | Completed items, final acceptance, demo capture, review notes, feedback → backlog | End of sprint (`sprint-close`), user (`O/M/S`) | `list-done` (`scrum_master`, `researcher`) → `accept-demos` (`product_owner`, `tester`) → `notes` (`tech_writer`) → `feedback-to-backlog` (`product_owner`) | `accept-demos`: `doc.accept.acceptance_criteria` (55); `feedback-to-backlog`: `tracker.issue.create` (65) | `Full` | Missing |
| `retrospective` | Load prior `retro-action` status, facilitate retro, write narrative, create new `retro-action` issues | End of sprint (`sprint-close`), user (`O/M/S`) | `load-prior` (`scrum_master`, `researcher`) → `facilitate` (`scrum_master`) → `narrative` (`tech_writer`) → `create-actions` (`orchestrator` bookkeeping) | `create-actions`: `tracker.issue.create` (65) | `Full` | Prompts only |
| `sprint-close` | DoD check across committed items, close iteration with carry-over, record velocity, trigger review & retro | Sprint end, user (`O/M/S`) | `dod-check` (`tester`, `product_owner`) → `velocity-carryover` (`scrum_master`, `researcher`) → `close-trigger` (`orchestrator` bookkeeping; starts `sprint-review` & `retrospective`) | `close-trigger`: `tracker.iteration.update` (60) | `Full` | Tracker API only |
| `sprint-change` | Mid-sprint scope change or cancel: impact on goal, PO decision, move items or close iteration | Mid-sprint request (`O/M`) | `goal-impact` (`scrum_master`, `product_owner`, `developer`) → `po-decision` (human) → `apply-or-cancel` (`orchestrator` bookkeeping) | `apply-or-cancel`: `tracker.iteration.scope` (70), `tracker.iteration.update` (60) | `Full` | Missing |
| `status-answer` | Live-source status answers ("is X done?", "what's waiting on me?", "did we decide Y?", "why did the run stop?"): read live sources, reconcile against stale docs/PRs, reply with cited links, fix/flag stale docs. Never asks the person; computed check ensures every state claim is backed by a source read in this run. Also feeds the Desktop right-pane Overview (`D15-26`) and runs over SaaS WebSocket chat. | Any status-shaped user question (mandatory flow-selection rule; `O/M/D` + SaaS WS chat) | `classify` (`orchestrator`) → `gather` (`researcher`, read-only level 0: DCB event store, Lawh/Tamma decision board + decider comments, workflow/run status & Brain cell waits, thread/sub-thread & cross-thread messages, PRs/reviews/CI, tracker issues, approvals) → `reconcile` (`researcher`: live wins over docs/PRs, newest event wins, list stale docs) → `answer` (`orchestrator`: done/waiting/next with full source links; unknown = "not found in X, Y") → `fix-stale` (`orchestrator` bookkeeping: update/flag stale PR bodies/labels or open follow-up). Computed done check loops unsourced claims back to `gather`. | Reads only (`fs.read` (0), `git.read` (0), `forge.read` (3), `tracker.read` (3)), main-chat reply (orchestrator chat response, not a remote `message.send.*` action), and `fix-stale` edits at normal matrix levels; `agent.ask.person` forbidden | `Local · Lite · Full` | New (`D15-26`); build alongside `D15-1`/`D15-2` + SaaS WS chat + Right-pane Overview |
| `roadmap-planning` | Combine goals, backlog, and capacity into milestone roadmap; panel review & human accept *(PM role pending D-3 withdrawn clarification before Wave 6)* | Quarterly, user (`O/M`) | `draft` (`product_owner`, `architect`, skill `project-management`) → `panel` (`reviewer`, `devops`, `developer`) → `accept` (human) | `accept`: **no action yet** | `Full` | Prompt & prose kind only |
| `status-report` | Weekly report (`team` or `stakeholder`): progress, variance, risks, spend, RAG status → review → publish | Weekly schedule, user (`O/M/S`) | `gather-metrics` (`researcher`, skill `project-management`) → `draft-rag` (`tech_writer`, `product_owner`, skill `project-management`) → `review` (`product_owner`) → `publish` (`orchestrator` bookkeeping) | `publish`: `tracker.doc.publish` (65), `message.send.team` (85), `message.send.outside` (95) | `Full` | Prompt & prose kind only |
| `project-charter` | Scope, goals, non-goals, success measures, stakeholder map → review → human accept | Kickoff, user (`O/M`) | `draft` (`product_owner`, skill `project-management`) → `review` (`architect`, `reviewer`) → `accept` (human) | `accept`: **no action yet** | `Full` | Prompt `plan-scope` only |
| `project-plan` | Break accepted charter into epics, milestones with target dates, dependency check, apply to tracker | Accepted charter, user (`O/M/S`) | `epics-milestones` (`architect`, `product_owner`, skill `project-management`) → `dep-check` (`architect`) → `apply-tracker` (`orchestrator` bookkeeping) | `apply-tracker`: `tracker.project.create` (65), `tracker.issue.create` (65) | `Full` | Missing |
| `risk-review` | Refresh risk register (likelihood, impact, owner, mitigation) from plans, incidents, threat models | Schedule, major plan, user (`O/M/S`) | `gather` (`researcher`) → `assess` (`architect`, `sre`, `pentester`) → `register` (`product_owner`) → `review` (`reviewer`) | `register`: `tracker.doc.publish` (65) | `Full` | Prompt `assess-technical-risk` only |
| `scope-change` | Evaluate scope-change request: technical & schedule impact, PO decision, re-plan or reject | Active project change (`O/M`) | `impact` (`architect`, `developer`) → `po-decision` (human) → `replan-or-reject` (`orchestrator` bookkeeping / `plan`) | `po-decision`: `orc.answer.scope` (90) | `Full` | Missing |
| `release-train` | Run `release(prepare)` per repo in dependency order (zero auto-deploy) → **joint human go/no-go gate** → only if approved, run `release(publish)` in order (1 deploy/repo) → announce | Multi-repo release window, user (`O/M`) | `order-repos` (`architect`, `devops`) → `prepare-all` (`release(prepare)` per repo; auto-deploy suppressed) → **`go-no-go-gate` (human)** → approved: `publish-all` (`release(publish)` in order, 1 deploy/repo) → `announce` (`tech_writer`) | `go-no-go-gate`: **no action yet**; `announce`: `message.send.team` (85), `message.send.outside` (95) | `Full` | Missing (`release` is single-repo only) |
| `project-close` | Verify every item closed/moved, final retrospective, lessons-learned doc, archive | Project end, user (`O/M`) | `verify-closed` (`product_owner`) → `retrospective` → `lessons-learned` (`tech_writer`) → `archive` (`orchestrator` bookkeeping) | `archive`: `tracker.item.archive` (75) | `Full` | Missing |

### Flow Counts by Area (Initial Baseline; Owner Decides Per Flow)

| Area | Local | Lite (incl. Local) | Full (incl. Lite) |
|---|---:|---:|---:|
| 5.1 Understand and design | 6 | 11 | **16** |
| 5.2 Code and test | 4 | 12 | **14** |
| 5.3 Debug, performance and databases | 3 | 5 | **14** |
| 5.4 Review, ship, ops, security and support | 2 | 7 | **27** |
| 5.5 DevOps, SRE and infrastructure | 1 | 1 | **26** |
| 5.6 Docs, team, project management, Scrum and status | 1 | 4 | **23** |
| **Total** | **17** | **40** | **120** |

### Action-Matrix Gaps (`no action yet` in `action-matrix-v2.toml`)

These **24** gaps (4 per-environment / role-scoping splits + 20 flow-specific decision steps) have no matching key in [`crates/tamma-decide/src/matrix/action-matrix-v2.toml`](../../crates/tamma-decide/src/matrix/action-matrix-v2.toml) yet (no new keys or levels invented here; add and level during matrix review):

| # | Scope / Area | Job or Domain | Step / Gap | Decision needed |
|---|---|---|---|---|
| 1 | Role/env split | Logs & telemetry (`env.observe.read` (70)) | QA / staging vs. prod logs | Separate keys for reading dev/QA/staging logs vs. production logs (`env.observe.read` has `scope = "unknown"`; `cloud.read.nonprod`/`production` covers cloud MCP only) |
| 2 | Role/env split | Server shell (`env.shell` (85)) | Non-prod vs. prod shell | Separate keys for non-prod vs. production server shell (`env.shell` has `scope = "unknown"`) |
| 3 | Role/env split | Environment config (`env.config.change` (85)) | Non-prod vs. prod config | Separate keys for non-prod vs. production hosting/config changes (`env.config.change` has `scope = "unknown"`) |
| 4 | Role/env split | `hosting` (5.5) | `apply-empty-plan` (prod) | Creating or changing **production** cloud infrastructure (`infra.apply` (95) covers non-production only) |
| 5 | 5.1 | `design-principles` | `record` confirm | Confirming inferred repo design principles into storage |
| 6 | 5.2 | `golden-update` | `approve-each-file` | Per-file approval of re-recorded golden/snapshot diffs |
| 7 | 5.2 | `coverage-policy` | `approve-threshold` | Approving a project's CI coverage threshold policy |
| 8 | 5.3 | `load-test` | `env-gate` | Running ramped load/soak traffic against a non-prod or prod-like environment |
| 9 | 5.3 | `restore-drill` | `restore-scratch` | Restoring a production backup snapshot into a scratch environment |
| 10 | 5.4 | `flag-rollout` | `ramp` / `gate` | Ramping a production feature-flag rollout percentage |
| 11 | 5.4 | `runbook` | `follow` per-step `gate` | Executing a gated operational runbook step against a live service |
| 12 | 5.4 | `shift-handover` | `acknowledge` | Acknowledging an on-call shift handover |
| 13 | 5.5 | `artifact-publish` | `retention` prune | Deleting old undeployed artifacts/images from a package or container registry |
| 14 | 5.5 | `iac-state` | `approve` / `locked-apply` | Running locked IaC state surgery (import, move, or backend migration) |
| 15 | 5.5 | `slo-setup` | `policy` approve | Approving an SLO and error-budget policy |
| 16 | 5.5 | `resilience-test` | `env-gate` / `inject-compare` | Injecting chaos faults or running a game-day scenario in non-prod |
| 17 | 5.5 | `oncall-setup` | `rotation` / `paging` | Editing on-call rotation and paging escalation policies |
| 18 | 5.5 | `host-maintenance` | `approve` / `apply` | Patching or upgrading OS packages/kernels in waves on remote hosts |
| 19 | 5.5 | `cert-watch` | `renew-or-file` (TLS renew) | Renewing and deploying a live TLS certificate |
| 20 | 5.5 | `dns-change` | `approve` / `apply` DNS | Modifying DNS records and TTLs |
| 21 | 5.5 | `change-freeze` | `open-freeze` / `close-freeze` | Opening/closing a deployment change freeze or granting an exception |
| 22 | 5.6 | `roadmap-planning` | `accept` | Accepting a product/quarterly milestone roadmap |
| 23 | 5.6 | `project-charter` | `accept` | Accepting a project charter (scope, non-goals, success measures) |
| 24 | 5.6 | `release-train` | `go-no-go-gate` | Joint multi-repo release-train go/no-go approval before any child publishes |

---

## 6. Dropped / Merged Items and Orchestrator Tools

### Merged Duplicates & Kept as Stages

`design-proposal` → `solution-design` · `clarifying-questions`/`ambiguity-scoring` → stages of `requirements`/`triage` · `context-gathering` → `research` · `triage-split`/`issue-decomposition`/`create-issues` → `split-work` · `exploratory-charter` (41-14) → `test-plan(exploratory)` · `flaky-test` → `flake-hunt` · `perf-optimise` → `perf-investigation` · `demo-capture` → stage of `ui-test`/`sprint-review` · `debug-by-environment`/`debug-without-data` → sub-paths of `debug` · `backup-restore-drill` → `restore-drill` · `branch-creation`/`pull-request`/`code-review-panel`/`diff-review` (41-17A)/`final-acceptance`/`merge-approval`/`merge`/`testing-pipeline`/`ci-with-debug-retry` → stages/sub-flows of `work`/`pr-review`/`pr-review-feedback` · `project-setup` → `new-project` · `standup-digest`/`standup-synthesis` (41-7) → `daily-scrum` · `backlog-grooming` → `backlog-refinement` · `update-issue-status`/`blocker-diagnosis`/`code-review`/`assessment` → internal sub-flows · `rotate-secret` → platform internal.

### Orchestrator Tools to Add (Single Reads / Safe Single Actions)

| Group | Tools |
|---|---|
| **Git & worktrees** | `git.status`, `git.diff`, `git.log`/`git.history`, `git.stash`, `worktree.list`, `worktree.remove`, `checkpoint.restore`, `stack.restack` |
| **Forge & CI** | `pr.read`, `pr.label`, `pr.comment`, `ci.status`, `ci.logs`, `ci.rerun` |
| **Search & docs** | `issue.search`/`issue.find_duplicates`, `code.owners`, `docs.fetch` (lockfile-pinned version), `diagram.render` |
| **Support & ops** | `alert.ack`, `log.append`, `log.search`, `escalation.raise`, `escalation.resolve` |
| **Cloud & infra** | `cloud.read`, `cloud.restart`, `cloud.scale`, `secret.request`, `cert.status`, `dns.lookup` |
| **One-shot text** | `summarize-thread`, `explain-technical`, `review-prose`, `record-decision` |
| **SaaS parity** | Add comment, ask, hand-off, schedule, git-history, search, and escalation tools to SaaS orchestrator |

---

## 7. Resolved & Withdrawn Decisions Log (Lawh `tamma/flow-catalog`)

| ID | Key | Status | Decision / Resolution |
|---|---|---|---|
| **D-1** | `split-team` | **Decided** | **Option A — Triage team drafts and votes.** `developer` drafts 2–8 ordered children; `product_owner`, `tester`, `pentester`, `devops` review & vote on their own model lists (majority ≤2 rounds); `orchestrator` decides on tie or no agreement. |
| **D-2** | `scrum-master` | **Decided** | **Option B — Own role and model list (`scrum_master`).** Removed `scrum` skill; Scrum flows use canonical `scrum_master`. |
| **D-3** | `project-manager` | **Withdrawn** | Withdrawn with owner note: *"i said the orch is PM right or not?"* Reconcile PM flow ownership vs. Rule 10 directly with the owner before Wave 6 (`D15-24`). |
| **D-4** | `dba` | **Decided** | **Option B — Own role and model list (`dba`).** Removed `database` skill; DB flows use canonical `dba`. |
| **D-5** | `support` | **Decided** | **Option B — Own role and model list (`support`).** Removed `support` skill; support triage uses canonical `support`. |
| **D-6** | `arch-specialties` | **Decided** | **Option A — Skills of `architect`.** `solution-architecture`, `domain-architecture`, `network-architecture`, `cloud-architecture`, `enterprise-architecture`, `design-principles`, `security-design` attach to `architect`. |
| **D-7** | `end-states` | **Withdrawn** | Kept as an internal architecture invariant (one terminal event per `(run_id, generation)`, explicit `RUN.REOPENED` on reopen). |
| **D-8** | `tier-split` | **Decided** | **Owner decides per flow, and roles follow from the flows each tier has.** `17 < 40 < 120` (with `status-answer`) is the initial baseline; `SettingsRoles(T) == Union(ai_turn_roles(flows_in(T)))` is computed dynamically. |
| **D-9** | `flow-cap` | **Decided** | **Hardware decides how many flows run at once (or user setting).** Remove hardcoded `MAX_LIVE_SIDE_QUESTS = 4`. |
| — | `approval-only`, `escalation`, `no-model-checks`, `text-tools` | **Withdrawn** | Already folded into the spec baseline. |

---

## 8. Owner Review Gate (Wave 7)

1. **One review item per job (all tier versions together):** Multi-tier jobs present Local, Lite, and Full **side by side in one Lawh section**—showing steps, role per step, triggers, gates, **action keys & levels** (*"part of reviewing flows and roles for all tiers, actions need to be considered for these flows and roles"*), per-flow tier placement confirmation (`tier-split`), ending outcomes, what each higher tier adds, and **a real run trace as evidence for every tier version**—with **Approve** / **Request changes** controls. Wave 7 runs once each job has real run evidence; do not hold implementation of earlier waves for it.
2. **Per-job Definition of Done:** A job counts as **done** the moment its own Lawh review item is approved (covering all of its tier versions).
3. **Epic exit condition:** Epic D15 closes once all 120 jobs are approved in Lawh.
