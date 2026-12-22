//! Story D15-5: Registered skills attachment (`skill: Option<String>`).
//!
//! A step may attach an optional registered skill alongside its canonical `role`.
//! - `role` ALWAYS selects the model from D13 `ModelRoutingConfig` (skills NEVER add extra
//!   Settings roles and NEVER select or swap models).
//! - `skill` loads its embedded prompt (`prompts/skills/<skill>.md`) and output schema.
//! - Any unregistered skill id (or role-incompatible skill) returns a typed [`SkillError`] and
//!   is NEVER silently ignored.
//! - `database`, `scrum`, and `support` are canonical roles (`dba`, `scrum_master`, `support`),
//!   NOT skills (`docs/architecture/FLOW-CATALOG.md` §4.2).

use serde_json::Value;
use tamma_core::roles::CanonicalRole;

/// Typed error returned when resolving or composing a skill fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillError {
    /// The requested skill id is not in the registered skill catalog.
    #[error("unregistered skill `{skill}`")]
    UnknownSkill { skill: String },
    /// The skill exists, but is not permitted for the step's canonical role.
    #[error("skill `{skill}` is not permitted for role `{role}` (allowed: {allowed})")]
    IncompatibleRole {
        skill: String,
        role: String,
        allowed: String,
    },
}

/// One registered skill: embedded prompt body, allowed canonical roles, and output schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillSpec {
    /// Stable kebab-case identifier (matches `prompts/skills/<id>.md`).
    pub id: &'static str,
    /// Canonical roles allowed to attach this skill. Model resolution ALWAYS stays on the turn's
    /// canonical role, never on the skill id.
    pub allowed_roles: &'static [CanonicalRole],
    /// Embedded markdown guidance from `prompts/skills/<id>.md`.
    pub prompt: &'static str,
    /// Versioned output schema identifier declared by this skill.
    pub output_schema_id: &'static str,
    /// Required top-level keys in a structured JSON reply conforming to `output_schema_id`.
    pub required_output_fields: &'static [&'static str],
}

impl SkillSpec {
    /// Whether `role` is permitted to attach this skill.
    pub fn allows_role(&self, role: CanonicalRole) -> bool {
        self.allowed_roles.contains(&role)
    }

    /// Validates that a JSON value is an object containing every required top-level field
    /// declared by this skill's output schema. Returns the missing field names on failure.
    pub fn validate_output(&self, output: &Value) -> std::result::Result<(), Vec<&'static str>> {
        let Some(obj) = output.as_object() else {
            return Err(self.required_output_fields.to_vec());
        };
        let missing: Vec<&'static str> = self
            .required_output_fields
            .iter()
            .copied()
            .filter(|field| !obj.contains_key(*field))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }
}

const ARCHITECT_ONLY: &[CanonicalRole] = &[CanonicalRole::Architect];
const TRIAGE_SCAN_ROLES: &[CanonicalRole] = &[
    CanonicalRole::Orchestrator,
    CanonicalRole::ProductOwner,
    CanonicalRole::Researcher,
    CanonicalRole::Developer,
];
const TRIAGE_DEFECT_ROLES: &[CanonicalRole] = &[
    CanonicalRole::Orchestrator,
    CanonicalRole::ProductOwner,
    CanonicalRole::Developer,
    CanonicalRole::Tester,
    CanonicalRole::Support,
];
const VULN_ASSESS_ROLES: &[CanonicalRole] = &[
    CanonicalRole::Pentester,
    CanonicalRole::Architect,
    CanonicalRole::Developer,
];
const INCIDENT_DIAGNOSE_ROLES: &[CanonicalRole] = &[
    CanonicalRole::Sre,
    CanonicalRole::Devops,
    CanonicalRole::Developer,
    CanonicalRole::Dba,
    CanonicalRole::Support,
];
const PROJECT_MANAGEMENT_ROLES: &[CanonicalRole] = &[
    CanonicalRole::ProductOwner,
    CanonicalRole::Architect,
    CanonicalRole::Researcher,
    CanonicalRole::TechWriter,
];
const UX_ACCESSIBILITY_ROLES: &[CanonicalRole] = &[
    CanonicalRole::UxDesigner,
    CanonicalRole::Tester,
    CanonicalRole::Developer,
];
const UX_DESIGN_ROLES: &[CanonicalRole] = &[
    CanonicalRole::UxDesigner,
    CanonicalRole::ProductOwner,
    CanonicalRole::Reviewer,
];

/// Registered built-in skills (`prompts/skills/<id>.md`).
pub const REGISTERED_SKILLS: &[SkillSpec] = &[
    // 7 decided Architect skills (Lawh D-6, FLOW-CATALOG.md §4.2)
    SkillSpec {
        id: "network-architecture",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/network-architecture.md"),
        output_schema_id: "skill.network-architecture.v1",
        required_output_fields: &[
            "summary",
            "topology",
            "security_boundaries",
            "risks",
            "verification",
        ],
    },
    SkillSpec {
        id: "solution-architecture",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/solution-architecture.md"),
        output_schema_id: "skill.solution-architecture.v1",
        required_output_fields: &[
            "summary",
            "components",
            "tradeoffs",
            "risks",
            "verification",
        ],
    },
    SkillSpec {
        id: "domain-architecture",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/domain-architecture.md"),
        output_schema_id: "skill.domain-architecture.v1",
        required_output_fields: &["summary", "bounded_contexts", "invariants", "context_map"],
    },
    SkillSpec {
        id: "cloud-architecture",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/cloud-architecture.md"),
        output_schema_id: "skill.cloud-architecture.v1",
        required_output_fields: &[
            "summary",
            "services",
            "iam_and_isolation",
            "resilience_and_cost",
        ],
    },
    SkillSpec {
        id: "enterprise-architecture",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/enterprise-architecture.md"),
        output_schema_id: "skill.enterprise-architecture.v1",
        required_output_fields: &[
            "summary",
            "capabilities",
            "standards_and_governance",
            "transition_phases",
        ],
    },
    SkillSpec {
        id: "design-principles",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/design-principles.md"),
        output_schema_id: "skill.design-principles.v1",
        required_output_fields: &["summary", "principles", "fitness_checks"],
    },
    SkillSpec {
        id: "security-design",
        allowed_roles: ARCHITECT_ONLY,
        prompt: include_str!("../prompts/skills/security-design.md"),
        output_schema_id: "skill.security-design.v1",
        required_output_fields: &[
            "summary",
            "assets_and_boundaries",
            "threats",
            "verification",
        ],
    },
    // Starter triage, security assessment & incident diagnosis skills (D15-5)
    SkillSpec {
        id: "triage-context-scan",
        allowed_roles: TRIAGE_SCAN_ROLES,
        prompt: include_str!("../prompts/skills/triage-context-scan.md"),
        output_schema_id: "skill.triage-context-scan.v1",
        required_output_fields: &["summary", "affected_areas", "existing_behavior", "unknowns"],
    },
    SkillSpec {
        id: "triage-defect",
        allowed_roles: TRIAGE_DEFECT_ROLES,
        prompt: include_str!("../prompts/skills/triage-defect.md"),
        output_schema_id: "skill.triage-defect.v1",
        required_output_fields: &[
            "summary",
            "severity",
            "cause_unknown",
            "evidence",
            "recommended_next_step",
        ],
    },
    SkillSpec {
        id: "assess-vulnerability",
        allowed_roles: VULN_ASSESS_ROLES,
        prompt: include_str!("../prompts/skills/assess-vulnerability.md"),
        output_schema_id: "skill.assess-vulnerability.v1",
        required_output_fields: &[
            "summary",
            "severity",
            "exploitability",
            "affected_components",
            "remediation",
        ],
    },
    SkillSpec {
        id: "diagnose-incident",
        allowed_roles: INCIDENT_DIAGNOSE_ROLES,
        prompt: include_str!("../prompts/skills/diagnose-incident.md"),
        output_schema_id: "skill.diagnose-incident.v1",
        required_output_fields: &[
            "summary",
            "hypotheses",
            "mitigation_options",
            "verification",
        ],
    },
    // Project management & UX skills
    SkillSpec {
        id: "project-management",
        allowed_roles: PROJECT_MANAGEMENT_ROLES,
        prompt: include_str!("../prompts/skills/project-management.md"),
        output_schema_id: "skill.project-management.v1",
        required_output_fields: &[
            "summary",
            "milestones",
            "risks",
            "dependencies",
            "next_actions",
        ],
    },
    SkillSpec {
        id: "ux-accessibility",
        allowed_roles: UX_ACCESSIBILITY_ROLES,
        prompt: include_str!("../prompts/skills/ux-accessibility.md"),
        output_schema_id: "skill.ux-accessibility.v1",
        required_output_fields: &["summary", "standard", "findings", "verification"],
    },
    SkillSpec {
        id: "ux-design",
        allowed_roles: UX_DESIGN_ROLES,
        prompt: include_str!("../prompts/skills/ux-design.md"),
        output_schema_id: "skill.ux-design.v1",
        required_output_fields: &[
            "summary",
            "user_flows",
            "states",
            "tokens_and_components",
            "verification",
        ],
    },
];

/// Returns every registered skill specification.
pub const fn all() -> &'static [SkillSpec] {
    REGISTERED_SKILLS
}

/// Looks up a registered skill by exact id. Rejects empty, whitespace, path-like, or
/// unregistered skill ids explicitly with [`SkillError::UnknownSkill`].
pub fn lookup(skill_id: &str) -> std::result::Result<&'static SkillSpec, SkillError> {
    REGISTERED_SKILLS
        .iter()
        .find(|s| s.id == skill_id)
        .ok_or_else(|| SkillError::UnknownSkill {
            skill: skill_id.to_owned(),
        })
}

/// Resolves a skill for a canonical role. Rejects unregistered skills with
/// [`SkillError::UnknownSkill`] and role mismatches with [`SkillError::IncompatibleRole`].
pub fn resolve(
    role: CanonicalRole,
    skill_id: &str,
) -> std::result::Result<&'static SkillSpec, SkillError> {
    let spec = lookup(skill_id)?;
    if !spec.allows_role(role) {
        let allowed = spec
            .allowed_roles
            .iter()
            .map(|r| r.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(SkillError::IncompatibleRole {
            skill: skill_id.to_owned(),
            role: role.as_str().to_owned(),
            allowed,
        });
    }
    Ok(spec)
}

/// Formats a resolved skill's prompt and schema guidance ahead of `base_prompt`.
pub fn format_skill_section(spec: &SkillSpec) -> String {
    format!(
        "## Attached skill: `{}` (schema: `{}`)\n\n{}",
        spec.id,
        spec.output_schema_id,
        spec.prompt.trim()
    )
}

/// Resolves `(role, skill_id)` and composes the skill prompt ahead of `base_prompt`.
/// Rejects unregistered or role-incompatible skills explicitly.
pub fn compose(
    role: CanonicalRole,
    skill_id: &str,
    base_prompt: &str,
) -> std::result::Result<String, SkillError> {
    let spec = resolve(role, skill_id)?;
    let section = format_skill_section(spec);
    if base_prompt.trim().is_empty() {
        Ok(section)
    } else {
        Ok(format!("{section}\n\n{base_prompt}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn every_registered_skill_has_unique_id_non_empty_prompt_and_schema() {
        let mut ids = BTreeSet::new();
        for skill in all() {
            assert!(ids.insert(skill.id), "duplicate skill id: {}", skill.id);
            assert!(!skill.allowed_roles.is_empty(), "{}", skill.id);
            assert!(!skill.prompt.trim().is_empty(), "{}", skill.id);
            assert!(
                skill.prompt.contains(skill.output_schema_id),
                "skill `{}` prompt should name its schema `{}`",
                skill.id,
                skill.output_schema_id
            );
            assert!(!skill.required_output_fields.is_empty(), "{}", skill.id);
            // Skills must never be canonical Settings roles (no extra Settings roles added).
            assert!(
                CanonicalRole::parse(skill.id).is_none(),
                "skill id `{}` collides with a canonical role",
                skill.id
            );
        }
    }

    #[test]
    fn architect_network_architecture_loads_prompt_and_validates_schema() {
        let spec = resolve(CanonicalRole::Architect, "network-architecture").unwrap();
        assert_eq!(spec.id, "network-architecture");
        assert_eq!(spec.output_schema_id, "skill.network-architecture.v1");
        assert!(spec.prompt.contains("Network Architecture"));

        let composed = compose(
            CanonicalRole::Architect,
            "network-architecture",
            "Design the VPC ingress.",
        )
        .unwrap();
        assert!(composed.contains("Attached skill: `network-architecture`"));
        assert!(composed.contains("Design the VPC ingress."));

        let valid = json!({
            "summary": "Zero-trust private ingress",
            "topology": [],
            "security_boundaries": ["mTLS"],
            "risks": ["NAT saturation"],
            "verification": ["probe TLS"]
        });
        assert_eq!(spec.validate_output(&valid), Ok(()));

        let invalid = json!({"summary": "Missing fields"});
        assert_eq!(
            spec.validate_output(&invalid),
            Err(vec![
                "topology",
                "security_boundaries",
                "risks",
                "verification"
            ])
        );
    }

    #[test]
    fn unregistered_and_incompatible_skills_return_typed_errors() {
        assert_eq!(
            lookup("nonexistent-skill"),
            Err(SkillError::UnknownSkill {
                skill: "nonexistent-skill".into()
            })
        );
        assert_eq!(
            lookup("../roles/architect/_system"),
            Err(SkillError::UnknownSkill {
                skill: "../roles/architect/_system".into()
            })
        );
        assert_eq!(
            lookup(""),
            Err(SkillError::UnknownSkill {
                skill: String::new()
            })
        );
        // `database`, `scrum`, `support` are canonical roles (`dba`, `scrum_master`, `support`), NOT skills.
        for non_skill in ["database", "dba", "scrum", "scrum_master", "support"] {
            assert!(
                matches!(lookup(non_skill), Err(SkillError::UnknownSkill { .. })),
                "{non_skill} must not be registered as a skill"
            );
        }
        // Architect-only skill rejected for Developer.
        assert_eq!(
            resolve(CanonicalRole::Developer, "network-architecture"),
            Err(SkillError::IncompatibleRole {
                skill: "network-architecture".into(),
                role: "developer".into(),
                allowed: "architect".into(),
            })
        );
    }

    #[test]
    fn project_management_and_ux_skills_resolve_for_their_roles_and_reject_incompatible_ones() {
        let cases: &[(&str, &str, &[CanonicalRole], &str)] = &[
            (
                "project-management",
                "skill.project-management.v1",
                &[
                    CanonicalRole::ProductOwner,
                    CanonicalRole::Architect,
                    CanonicalRole::Researcher,
                    CanonicalRole::TechWriter,
                ],
                "critical-path risks",
            ),
            (
                "ux-accessibility",
                "skill.ux-accessibility.v1",
                &[
                    CanonicalRole::UxDesigner,
                    CanonicalRole::Tester,
                    CanonicalRole::Developer,
                ],
                "WCAG 2.1 AA",
            ),
            (
                "ux-design",
                "skill.ux-design.v1",
                &[
                    CanonicalRole::UxDesigner,
                    CanonicalRole::ProductOwner,
                    CanonicalRole::Reviewer,
                ],
                "token-grounded user flows",
            ),
        ];

        for &(skill_id, schema_id, expected_roles, body_snippet) in cases {
            let mut permitted = BTreeSet::new();
            for role in CanonicalRole::ALL {
                match resolve(role, skill_id) {
                    Ok(spec) => {
                        assert_eq!(spec.output_schema_id, schema_id);
                        assert!(
                            spec.prompt.contains(body_snippet),
                            "skill `{skill_id}` missing body snippet `{body_snippet}`"
                        );
                        permitted.insert(role);
                    }
                    Err(SkillError::IncompatibleRole { .. }) => {}
                    Err(other) => panic!("unexpected error for ({role:?}, {skill_id}): {other:?}"),
                }
            }
            let expected: BTreeSet<CanonicalRole> = expected_roles.iter().copied().collect();
            assert_eq!(
                permitted, expected,
                "exact allowed roles mismatch for skill `{skill_id}`"
            );
        }
    }
}
