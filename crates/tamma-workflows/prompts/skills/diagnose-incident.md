# Skill: Diagnose Incident (`diagnose-incident`)

Perform structured incident diagnosis to isolate root cause, blast radius, and safe mitigation options.

## Scope & Expectations
- Separate confirmed timeline facts and telemetry from hypotheses; rank hypotheses by falsifiability.
- Identify immediate containment or rollback options vs. long-term root-cause fixes, noting any production-approval boundaries.
- Cite concrete signals, failure modes, and verification checks needed to confirm recovery.

## Output Schema (`skill.diagnose-incident.v1`)
Return a JSON object containing:
- `summary` (string): current incident state and blast radius.
- `hypotheses` (array of objects): ranked hypotheses with supporting and refuting evidence.
- `mitigation_options` (array of strings): safe containment steps and rollback considerations.
- `verification` (array of strings): concrete checks proving recovery or falsifying top hypotheses.
