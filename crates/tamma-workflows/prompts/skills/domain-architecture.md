# Skill: Domain Architecture (`domain-architecture`)

Model bounded contexts, aggregates, domain invariants, and ubiquitous language grounded in the codebase.

## Scope & Expectations
- Identify bounded contexts, core entities/value objects, ownership boundaries, and context-map relationships.
- State hard domain invariants and anti-corruption layers explicitly so cross-context coupling is prevented.
- Ground every entity and boundary in existing types, schemas, or specifications in the workspace.

## Output Schema (`skill.domain-architecture.v1`)
Return a JSON object containing:
- `summary` (string): overview of the domain model.
- `bounded_contexts` (array of objects): context names, responsibilities, and owned aggregates.
- `invariants` (array of strings): rules that must hold across all state transitions.
- `context_map` (array of strings): upstream/downstream contracts and integration patterns.
