# Story D15-11: Unified Research, Spike & Tech Selection

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`research` (Local/Lite/Full):** Unifies SaaS `research`/`context-gathering` and Local `research` (`kb-search` [Full] → `code-scan` → `history-prs-owners` → `external-docs` at pinned lockfile version → `freshness` vs. `HEAD` → `summarize`).
2. **`spike` (Lite/Full):** Throwaway prototype in scratch worktree (`developer`) answering one yes/no question with captured run output (`researcher`), then deletes worktree. Never pushes or merges.
3. **`tech-selection` (Lite/Full):** Candidate list → pinned docs/changelogs/health/license (`researcher`; Full adds `pentester` review) → build vs. buy & comparison (`architect`) → `review` (`reviewer`) → `adr`.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `research` | Every finding carries file:line or pinned-version doc URL citation + `HEAD` freshness verified | Accepting uncited claim or reusing findings after `HEAD` advanced |
| `spike` | Captured real command stdout/exit code answering yes/no + scratch worktree deleted on exit | Attempting `git.push`/`forge.pr.create` or leaving scratch worktree behind |
| `tech-selection` | Candidate matrix with health, changelog breaking changes, license verdict + accepted ADR | Recommending a candidate with disallowed license or missing build-vs-buy trade-off |

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
