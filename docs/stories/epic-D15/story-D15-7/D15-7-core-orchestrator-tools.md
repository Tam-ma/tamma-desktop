# Story D15-7: Core Orchestrator Tools Parity (Git, PR, CI, Search, Logbook, Cloud)

**Wave:** 1 (Shared Base) · **Priority:** P1 · **Repos:** `tamma`, `tamma-desktop`

## User Story

As a **user talking to the orchestrator on Desktop or SaaS**,  
I want single-read and safe single-action tools for git, PRs, CI, duplicate search, code owners, pinned docs, diagrams, logbooks, escalations, and cloud checks,  
So that quick lookups run in one tool call instead of spinning up a full workflow.

## Scope

- **`Tam-ma/tamma-desktop` (`crates/tamma-workflows/src/tools.rs`, `orc.rs`, `tammad`):**
  - Unify tool descriptions from one handler schema (`COMPLETENESS.md` B1–B10: single naming convention, `cursor`/`limit`/`next_cursor` paging, project scoping, fixed refusal `code` list, remove dead `mcp.invoke`).
  - Expose existing RPCs & add missing orchestrator tools:
    - Git/worktree: `git.status`, `git.diff`, `git.log`/`git.history`, `git.stash`, `worktree.list`, `worktree.remove`, `checkpoint.restore`, `stack.restack`
    - Forge/CI: `pr.read`, `pr.label`, `pr.comment`, `ci.status`, `ci.logs`, `ci.rerun`
    - Search/docs: `issue.search`/`issue.find_duplicates`, `code.owners`, `docs.fetch` (lockfile-pinned version), `diagram.render`
    - Support/ops: `alert.ack`, `log.append`, `log.search`, `escalation.raise`, `escalation.resolve`
    - Cloud/infra (action-level gated): `cloud.read`, `cloud.restart`, `cloud.scale`, `secret.request`, `cert.status`, `dns.lookup`
    - One-shot text: `summarize-thread`, `explain-technical`, `review-prose`, `record-decision`
- **`Tam-ma/tamma` (`Tamma.Api/Services/Orchestrator/Tools/`):**
  - Add comment, ask, hand-off, schedule, git history, search, and escalation tools to the SaaS orchestrator for parity with Desktop.

## Acceptance Criteria

1. Every tool has one schema source, project-scoped reads, uniform cursor paging, and a closed refusal `code` on non-completed results.
2. Prod-mutating tools (`cloud.restart`, `cloud.scale`, `secret.request`) go through Action Catalog / Brain ask-or-run gates.
3. On-call logbook (`log.append`/`log.search`) persists timestamped entries scoped per project.

## Contract Test

- **`orchestrator_tools_schema_and_scope_contract` (`tamma-desktop` + `tamma`):** Validates every registered tool's argument JSON schema matches its handler, cross-project reads are rejected, refusal codes belong to the closed enum, and prod actions gate properly.

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md), [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md)
