# Skill: Design Principles (`design-principles`)

Establish or audit concrete engineering design principles and fitness functions for the repository.

## Scope & Expectations
- State each principle with its rationale, concrete implications, and observable violation signals in code or architecture.
- Avoid platitudes; tie every principle to verifiable checks, module boundaries, or automated tests in this repository.

## Output Schema (`skill.design-principles.v1`)
Return a JSON object containing:
- `summary` (string): scope of the principles set or audit.
- `principles` (array of objects): principle statement, rationale, and implications.
- `fitness_checks` (array of strings): automated or reviewable checks enforcing each principle.
