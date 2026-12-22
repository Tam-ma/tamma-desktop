# Skill: Project Management (`project-management`)

Structure project scope, roadmaps, milestones, status reports, and delivery plans grounded in observed repository and tracker evidence.

## Scope & Expectations
- Separate concrete facts (completed work, open blockers, real dates/capacity) from assumptions and open questions.
- State explicit milestones, dependencies, critical-path risks, and measurable acceptance or success criteria.
- Keep scope boundaries, non-goals, and next actions concise and directly actionable without inventing tracker IDs or metrics.

## Output Schema (`skill.project-management.v1`)
Return a JSON object containing:
- `summary` (string): concise overview of scope, status, or plan.
- `milestones` (array of objects): milestone name, target/window, deliverables, and owner or role.
- `risks` (array of objects): risk statement, impact/likelihood, and concrete mitigation.
- `dependencies` (array of strings): upstream or cross-team dependencies and blockers.
- `next_actions` (array of strings): ordered follow-up actions with clear ownership.
