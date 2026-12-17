# Story D15-11: Unified Research, Spike & Tech Selection

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`research` (Local/Lite/Full):** Unifies SaaS `research`/`context-gathering` and Local `research` (`kb-search` [Full] → `code-scan` → `history-prs-owners` → `external-docs` at pinned lockfile version → `freshness` vs. `HEAD` → `summarize`).
2. **`spike` (Lite/Full):** Throwaway prototype in scratch worktree (`developer`) answering one yes/no question with captured run output (`researcher`), then deletes worktree. Never pushes or merges.
3. **`tech-selection` (Lite/Full):** Candidate list → pinned docs/changelogs/health/license (`researcher`; Full adds `pentester` review) → build vs. buy & comparison (`architect`) → `review` (`reviewer`) → `adr`.

## Evidence & Contract Test

- **Measurable result:** `research` findings carry file:line/URL citations and match current `HEAD`; `spike` captures real stdout/exit code and removes its scratch worktree; `tech-selection` records license/health verdicts and produces an ADR.
- **Failure cases:** Uncited `research` claim or stale `HEAD` accepted, `spike` attempting `git.push`/`forge.pr.create` or leaking its scratch worktree, or `tech-selection` approving a disallowed license fails CI.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
