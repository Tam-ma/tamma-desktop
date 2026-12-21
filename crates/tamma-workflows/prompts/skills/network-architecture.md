# Skill: Network Architecture (`network-architecture`)

Produce a concise, verifiable network architecture specification grounded in the repository and stated requirements.

## Scope & Expectations
- Define trust zones, VPC/subnet boundaries, ingress/egress paths, DNS/TLS termination, and east-west service connectivity.
- Identify latency, failover, rate-limiting, and zero-trust authentication boundaries (mTLS, private endpoints, egress policies).
- Cite concrete files, IaC modules, or config paths already present in the repository; do not invent unobserved infrastructure.
- State assumptions, non-goals, and concrete verification checks (probe commands, policy checks, or topology assertions).

## Output Schema (`skill.network-architecture.v1`)
Return a JSON object containing:
- `summary` (string): one-paragraph architectural overview.
- `topology` (array of objects): components, trust zones, and directed edges with protocol/port/auth.
- `security_boundaries` (array of strings): explicit ingress, egress, and identity controls.
- `risks` (array of strings): failure modes, blast-radius notes, and mitigations.
- `verification` (array of strings): observable checks to validate the network design.
