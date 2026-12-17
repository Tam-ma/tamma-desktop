# Story D15-11: Unified Research, Spike & Tech Selection

**Wave:** 2 (Owner's First Four) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer investigating code, libraries, or feasibility**,  
I want a unified `research` root on every tier, a throwaway `spike` flow backed by real run output, and a `tech-selection` flow with pinned-version docs and health/license checks,  
So that technical decisions are grounded in real citations and runnable proof.

## Scope

- **`research` (Local `adl.research`, Lite `lite-research`, Full `research`):**
  - Unifies SaaS `research`, SaaS `context-gathering`, and Desktop's `research` stage into one job across all tiers.
  - Steps: `kb-search` (Full) → `code-scan` (`researcher`) → `history-prs-owners` (`researcher`, Lite/Full) → `external-docs` (`researcher`, pinned lockfile version via `docs.fetch`, noting version gaps) → `freshness-check` (`orchestrator`, HEAD check) → `summarize` (`product_owner`). Every claim cites file:line or doc URL.
- **`spike` (Lite & Full):**
  - `state-question` (`architect`) → `scratch-worktree` (`orchestrator`) → `prototype-and-run` (`developer`) → `record-proof` (`researcher`, yes/no + run output) → `delete-worktree` (`orchestrator`). Hard invariant: scratch branch never pushes or merges.
- **`tech-selection` (Lite & Full):**
  - `candidates` (`researcher`) → `docs-health-license` (`researcher`; Full adds `pentester`) → `build-vs-buy` (`architect`) → `compare` (`architect`) → `review` (`reviewer`) → `adr` (`architect`).

## Acceptance Criteria

1. `research` runs on Local, Lite, and Full, checks context freshness against `HEAD`, and cites every external-doc claim at the repo's pinned dependency version.
2. `spike` always runs code in an isolated scratch worktree, captures real execution output, deletes the worktree, and can never merge.
3. `tech-selection` checks maintenance health, changelog breaking changes, and license compatibility before writing a comparison table and ADR.

## Contract Test

- **`wave2_research_spike_tech_selection_contract` (all 3 repos):** Asserts `research` rejects uncited findings or stale `HEAD` context; asserts `spike` removes its scratch worktree and blocks `git.push`/`forge.pr.create`; asserts `executed_role` (`researcher`, `developer`, `architect`, `reviewer`) and tier nesting across Local/Lite/Full.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
