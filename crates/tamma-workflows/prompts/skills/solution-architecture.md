# Skill: Solution Architecture (`solution-architecture`)

Design an end-to-end solution architecture grounded in existing repository code and requirements.

## Scope & Expectations
- Decompose the solution into clear components, interfaces, data flows, and failure-handling contracts.
- Document trade-offs considered, alternatives rejected, and migration or backward-compatibility constraints.
- Cite existing modules and entry points verbatim; keep every recommendation actionable for downstream implementation.

## Output Schema (`skill.solution-architecture.v1`)
Return a JSON object containing:
- `summary` (string): concise statement of the proposed solution.
- `components` (array of objects): responsibilities, boundaries, and interfaces.
- `tradeoffs` (array of strings): key decisions and rejected alternatives.
- `risks` (array of strings): operational, compatibility, or delivery risks with mitigations.
- `verification` (array of strings): objective criteria confirming architectural conformance.
