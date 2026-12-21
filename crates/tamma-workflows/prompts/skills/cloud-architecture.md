# Skill: Cloud Architecture (`cloud-architecture`)

Design cloud platform topology, managed-service choices, resilience tiers, and cost/quota guardrails.

## Scope & Expectations
- Specify compute, storage, messaging, IAM least-privilege boundaries, regionality, and disaster-recovery targets (RPO/RTO).
- Surface cost drivers, scaling limits, and operational observability hooks.
- Ground every choice in existing infrastructure definitions and deployment constraints in the repository.

## Output Schema (`skill.cloud-architecture.v1`)
Return a JSON object containing:
- `summary` (string): concise cloud architecture overview.
- `services` (array of objects): chosen cloud primitives, sizing assumptions, and failover strategy.
- `iam_and_isolation` (array of strings): tenant/workload isolation and least-privilege controls.
- `resilience_and_cost` (array of strings): RPO/RTO targets, scaling bounds, and cost guardrails.
