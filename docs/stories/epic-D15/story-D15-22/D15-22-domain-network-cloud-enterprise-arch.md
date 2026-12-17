# Story D15-22: Domain, Network, Cloud & Enterprise (TOGAF) Architecture

**Wave:** 6 · **Priority:** P2 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`domain-model` (Full):** Glossary (`product_owner`, `architect` skill `domain-architecture`), bounded contexts, aggregates, domain events, context map, service split/merge → review → `adr`. Stored so `design-principles(check)` enforces domain boundaries.
2. **`network-design` (Full):** Topology, VPC/subnets, firewalls, LB, zero-trust (`architect` skill `network-architecture`, `devops`), DNS/TLS/latency (`devops`, `sre`), rendered diagram, **`pentester` security review**, `adr` → feeds `hosting`.
3. **`cloud-architecture` (Full):** Services, managed vs. self-hosted, multi-region, IAM design (`architect` skill `cloud-architecture`, `devops`), DR with RPO/RTO & monthly cost (`sre`, `devops`), 6-pillar well-architected review (`reviewer`, `sre`, `pentester`), `adr` → feeds `hosting`.
4. **`enterprise-architecture` (Full — TOGAF ADM):** Principles, vision, stakeholder map, baseline/target (business/data/application/tech), gap analysis, work packages, migration roadmap, and reusable compliance review (`architect` skill `enterprise-architecture`, `product_owner`, `devops`, `reviewer`).

## Evidence & Contract Test

- **Measurable result:** All 4 flows attach domain skills to `architect` (zero extra Settings roles per **D-6**); `network-design` validates Mermaid render exit 0 + `pentester` security review; `cloud-architecture` validates numeric RPO/RTO + 6-pillar verdicts; `domain-model` feeds `design-principles(check)`.
- **Failure cases:** Adding extra architecture roles to Settings (failing `CT-2`), missing RPO/RTO in `cloud-architecture`, invalid Mermaid in `network-design`, or skipping `pentester` review on network/IAM designs fails CI.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md) · Lawh decision **D-6**
