# Skill: Enterprise Architecture (`enterprise-architecture`)

Align cross-system capabilities, governance standards, integration contracts, and transition roadmaps.

## Scope & Expectations
- Map business/engineering capabilities to systems, shared platforms, data ownership, and compliance requirements.
- Define target-state principles, transition phases, and cross-team dependency boundaries without prescribing low-level code.
- Cite existing architecture records and system boundaries observed in the repository.

## Output Schema (`skill.enterprise-architecture.v1`)
Return a JSON object containing:
- `summary` (string): target-state executive summary.
- `capabilities` (array of objects): capability-to-system mapping and owners.
- `standards_and_governance` (array of strings): cross-system constraints and compliance controls.
- `transition_phases` (array of strings): ordered migration steps with clear exit criteria.
