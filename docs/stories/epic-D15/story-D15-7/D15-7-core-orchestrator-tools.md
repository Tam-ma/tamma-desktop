# Story D15-7: Core Orchestrator Tools Parity

**Wave:** 1 · **Priority:** P1 · **Repos:** `tamma`, `tamma-desktop`

## Behaviour

1. Unify Desktop tool definitions to one handler schema (`COMPLETENESS.md` B1–B10: uniform naming, `cursor`/`limit`/`next_cursor` paging, project-scoped reads, closed refusal `code` list, remove dead `mcp.invoke`).
2. Expose single-read / safe-action tools: `git.status/diff/log/history/stash`, `worktree.list/remove`, `checkpoint.restore`, `stack.restack`, `pr.read/label/comment`, `ci.status/logs/rerun`, `issue.search`/`find_duplicates`, `code.owners`, `docs.fetch` (lockfile-pinned), `diagram.render`, `alert.ack`, `log.append/search` (per-project on-call logbook), `escalation.raise/resolve`, `cloud.read/restart/scale`, `secret.request`, `cert.status`, `dns.lookup`, and one-shot text tools (`summarize-thread`, `explain-technical`, `review-prose`, `record-decision`).
3. Add comment, ask, hand-off, schedule, git-history, search, and escalation tools to the SaaS orchestrator.

## Evidence & Contract Test

| Tool Group | Measurable result | Failure case |
|---|---|---|
| Schema & scoping | Every tool's JSON schema matches its handler args; `cursor`/`limit`/`next_cursor` consistent; reads scoped to `projectId` | Cross-project read leak, missing arg description, or untyped refusal without closed `code` |
| Search, docs & logbook | `docs.fetch` resolves pinned lockfile version; `diagram.render` returns real exit code; `log.append`/`log.search` persists per-project entries | Fetching unpinned doc version or leaking logbook across projects |
| Gated cloud & escalation tools | `cloud.restart`/`cloud.scale`/`secret.request` enforce Action Catalog / Brain gates; `escalation.raise` opens tracked record | Ungated prod restart/scale or one-way escalation without record ID |

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md), [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md)
