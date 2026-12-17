# Story D15-22: Domain, Network, Cloud & Enterprise (TOGAF) Architecture

**Wave:** 6 · **Priority:** P2 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`domain-model` (Full):** Glossary (`product_owner`, `architect` skill `domain-architecture`), bounded contexts, aggregates, domain events, context map, service split/merge → review → `adr`. Stored so `design-principles(check)` enforces domain boundaries.
2. **`network-design` (Full):** Topology, VPC/subnets, firewalls, LB, zero-trust (`architect` skill `network-architecture`, `devops`), DNS/TLS/latency (`devops`, `sre`), rendered diagram, **`pentester` security review**, `adr` → feeds `hosting`.
3. **`cloud-architecture` (Full):** Services, managed vs. self-hosted, multi-region, IAM design (`architect` skill `cloud-architecture`, `devops`), DR with RPO/RTO & monthly cost (`sre`, `devops`), 6-pillar well-architected review (`reviewer`, `sre`, `pentester`), `adr` → feeds `hosting`.
4. **`enterprise-architecture` (Full — TOGAF ADM):** Principles, vision, stakeholder map, baseline/target (business/data/application/tech), gap analysis, work packages, migration roadmap, and reusable compliance review (`architect` skill `enterprise-architecture`, `product_owner`, `devops`, `reviewer`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `domain-model` | Glossary, bounded contexts, aggregates, events, context map + `adr` stored under `architect` (skill `domain-architecture`) and read by `design-principles(check)` | Adding an extra Settings role (failing `CT-2`) or skipping review/`adr` |
| `network-design` | Topology/VPC/firewall/DNS/TLS spec under `architect` (skill `network-architecture`), rendered Mermaid (`diagram.render` exit 0), `pentester` security review, `adr` | Invalid Mermaid syntax or skipping `pentester` review on network/zero-trust design |
| `cloud-architecture` | Services/IAM/multi-region spec under `architect` (skill `cloud-architecture`), numeric RPO/RTO + monthly cost, 6-pillar review verdicts (`reviewer`, `sre`, `pentester`), `adr` | Missing numeric RPO/RTO, missing cost estimate, or skipping 6-pillar/`pentester` review |
| `enterprise-architecture` | TOGAF ADM principles, vision, stakeholder map, baseline/target, gap analysis, work packages, migration roadmap, and compliance review under `architect` (skill `enterprise-architecture`) | Omitting gap analysis/migration roadmap or adding extra Settings roles |

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md) · Lawh decision **D-6**
