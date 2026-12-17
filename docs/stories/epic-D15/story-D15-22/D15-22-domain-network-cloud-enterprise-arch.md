# Story D15-22: Domain, Network, Cloud & Enterprise (TOGAF) Architecture

**Wave:** 6 (Architecture Depth, Docs, Scrum & PM) · **Priority:** P2 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As an **architect designing complex domains, networks, cloud estates, or enterprise roadmaps**,  
I want dedicated Full flows using skills attached to `architect` (paired with `devops`, `sre`, and `pentester` on specialist steps),  
So that deep architecture work produces reviewed, traceable documents and ADRs without multiplying Settings roles.

## Scope

- **`domain-model` (Full):** `glossary` (`product_owner`, `architect`, skill `domain-architecture`) → `contexts-aggregates-events` (`architect`) → `context-map` & service split/merge (`architect`) → review (`reviewer`, `product_owner`) → `adr`. Stored so `design-principles(check)` can enforce domain boundaries.
- **`network-design` (Full):** `topology-subnets-lb` (`architect` skill `network-architecture`, `devops`) → `firewalls-zero-trust` (`architect`, `pentester`) → `dns-tls-latency` (`devops`, `sre`) → `diagram` (`architect`, Mermaid render check) → `security-review` (`pentester`) → `adr` → feeds `hosting`.
- **`cloud-architecture` (Full):** `services-compute-region` (`architect` skill `cloud-architecture`, `devops`) → `iam-landing-zone` (`architect`, `pentester`) → `dr-cost` (`sre`, `devops` with explicit RPO/RTO & monthly cost) → `well-architected-review` (6 pillars across `reviewer`, `sre`, `pentester`) → `adr` → feeds `hosting`.
- **`enterprise-architecture` (Full — TOGAF ADM):** One run per ADM cycle, one reviewed document per phase: `principles-vision` (`architect` skill `enterprise-architecture`, `product_owner` stakeholder map) → `baseline-target-domains` (business, data, application, tech; `architect`, `devops`) → `gap-packages` (`architect`) → `migration-roadmap` (`architect`, `product_owner`) → `compliance-review` (`architect`, `reviewer`, callable later on any project).

## Acceptance Criteria

1. All 4 flows attach domain skills (`domain-architecture`, `network-architecture`, `cloud-architecture`, `enterprise-architecture`) to `architect` without adding extra Settings roles (per **D-6**).
2. `network-design` and `cloud-architecture` validate rendered diagrams, zero-trust/IAM review by `pentester`, RPO/RTO numbers, and hand off cleanly to `hosting`.
3. `domain-model` publishes its glossary and context map so `design-principles` checks code diffs against them.
4. `enterprise-architecture` maintains traceable ADM phase documents with lineage in the architecture repository.

## Contract Test

- **`wave6_deep_architecture_contract` (all 3 repos):** Asserts `skill` tags attach to `architect` (zero extra Settings roles), verifies `pentester`/`devops`/`sre` specialist steps report their exact `executed_role`, validates new document schemas (`DomainModel`, `NetworkDesign`, `CloudDesign`, EA phase docs), and verifies Mermaid render proof.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md) · Lawh decision **D-6**
