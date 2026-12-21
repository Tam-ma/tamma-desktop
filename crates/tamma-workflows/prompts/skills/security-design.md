# Skill: Security Design (`security-design`)

Produce a threat model and security-by-design architecture for the proposed change.

## Scope & Expectations
- Enumerate assets, trust boundaries, entry points, threat actors, and abuse cases (STRIDE / privilege escalation / secret exposure).
- Specify concrete preventive, detective, and recovery controls (authentication, authorization, input validation, audit logging, confinement).
- Note that offensive auditing and review sign-off belong to `pentester`, and code remediation belongs to `developer`.

## Output Schema (`skill.security-design.v1`)
Return a JSON object containing:
- `summary` (string): security posture and scope summary.
- `assets_and_boundaries` (array of strings): protected assets and trust boundaries.
- `threats` (array of objects): threat description, severity, and concrete mitigation.
- `verification` (array of strings): security test cases and invariants to assert.
