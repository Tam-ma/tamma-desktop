# Story D15-3: Lite Triage Playbook & Wave 0 Executed-Role Contract Test

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. Add `lite-triage` to `crates/tamma-brain-core/packs/reference/pack-1.2.0.json`: `mark` (`orchestrator`, bookkeeping) → `ambiguity.score`/`ask`/`fold` (`product_owner`) → `decision.ac` (`product_owner`) → `decision.draft` (`product_owner`) → `labels.write`/`unmark` (`orchestrator`, bookkeeping). Strict subset of Full's triage; uses zero Full-only roles (roles absent from Lite-assigned flows).
2. Add `lite-triage` receipt allowlist (preserving `executed_role` on AI turns) in `tamma-brain-protocol/src/triage.rs`.

## Evidence & Contract Test (`CT-3`)

| Tier / Job | Measurable result | Failure case |
|---|---|---|
| Local `adl.triage` | Runs under `orchestrator`; `executed_role` & admitted model from `run_turn_streaming` → `run_turn_inner` match `m-orc`; bookkeeping steps report `executed_role: None` | Invoking wrong model or referencing `"triager"` |
| Lite `lite-triage` | Runs clarity/AC/draft under `product_owner` (`m-po`, incl. failover test) and bookkeeping under `orchestrator` (`executed_role: None`) | Referencing any role absent from Lite-assigned flows or skipping `executed_role` |
| Full `desktop-triage` | Runs `developer` (`m-dev`), `product_owner` (`m-po`), and 4 specialist review seats (`m-dev`, `m-test`, `m-pen`, `m-devops`) via real admission (incl. failover) + Brain-supplied tracker labels | Any seat running on `reviewer` model or mismatching admitted `executed_role` |

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md), [D15-2](../story-D15-2/D15-2-full-and-local-triage-roles.md), [D15-2b](../story-D15-2b/D15-2b-remove-desktop-full-mode-overrides.md)
