# Story D15-3: Lite Triage Playbook & Wave 0 Executed-Role Contract Test

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. Add `lite-triage` to `crates/tamma-brain-core/packs/reference/pack-1.2.0.json`: `mark` (`orchestrator`, bookkeeping) → `ambiguity.score`/`ask`/`fold` (`product_owner`) → `decision.ac` (`product_owner`) → `decision.draft` (`product_owner`) → `labels.write`/`unmark` (`orchestrator`, bookkeeping). Strict subset of Full's triage; uses zero Full-only roles (`devops`, `sre`, `pentester`).
2. Add `lite-triage` receipt allowlist in `tamma-brain-protocol/src/triage.rs`.

## Evidence & Contract Test (`CT-3`)

- **Measurable result:** Configures distinct model names per role (`m-orc`, `m-po`, `m-dev`, `m-test`, `m-pen`, `m-devops`) and executes `adl.triage` (Local), `lite-triage` (Lite), and `desktop-triage` (Full). Asserts every AI turn reports `executed_role` AND invokes that role's exact model, while bookkeeping steps report `executed_role: None` and make zero provider calls.
- **Failure cases:** Any Lite triage step referencing a Full-only role, any mismatch between invoked model and step role, or a bookkeeping step unexpectedly triggering a provider call fails CI.

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md), [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md), [D15-2b](../story-D15-2b/D15-2b-remove-desktop-full-mode-overrides.md)
