# Skill: Triage Context Scan (`triage-context-scan`)

Perform a fast, read-only codebase and repository scan to ground issue triage in real evidence.

## Scope & Expectations
- Inspect only the files, modules, tests, and recent conventions directly relevant to the incoming issue.
- Report concrete file paths, existing behavior, affected subsystems, and unknowns without modifying any files.
- Keep output compact and factual so downstream triage and routing decisions rely on verified repository state.

## Output Schema (`skill.triage-context-scan.v1`)
Return a JSON object containing:
- `summary` (string): factual overview of the current repository state related to the issue.
- `affected_areas` (array of strings): concrete modules, files, or subsystems involved.
- `existing_behavior` (array of strings): observed behavior cited from source code.
- `unknowns` (array of strings): missing facts or open questions blocking triage.
