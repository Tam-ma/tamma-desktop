# Skill: Triage Defect (`triage-defect`)

Classify a reported defect by reproducibility, affected component, blast radius, and whether root cause is already clear.

## Scope & Expectations
- Distinguish confirmed defect vs. expected behavior vs. missing context using concrete source references.
- Assess severity, user impact, regression likelihood, and whether a full debug/diagnosis flow is required (`cause_unknown`).
- Do not implement fixes during triage; capture exact reproduction clues and candidate fault locations.

## Output Schema (`skill.triage-defect.v1`)
Return a JSON object containing:
- `summary` (string): concise defect classification.
- `severity` (string): `critical`, `high`, `medium`, or `low`.
- `cause_unknown` (boolean): whether root cause still requires systematic debugging.
- `evidence` (array of strings): observed code paths, logs, or reproduction signals.
- `recommended_next_step` (string): next engineering action without picking models.
