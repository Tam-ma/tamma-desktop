//! The 15 canonical roles every AI turn runs as, the tiers a flow is implemented for, and the
//! mapping from every older role name to the canonical roles (Epic D15, story D15-1).
//!
//! * [`CanonicalRole`] — the only role names Settings shows, rankings are saved under
//!   (`desktop-<role>`) and turns record. Wire `snake_case`, in the order Settings lists them.
//! * [`Tier`] — Local (this computer only), Lite (Tamma AI Lite) or Full (the full Brain).
//!   Which roles Settings shows for a tier follows from the flows implemented for it:
//!   `SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))` (contract test CT-2).
//! * [`legacy_roles`] / [`routing_role`] — older names (stored rankings, v1/v2 wire runs,
//!   workflow stages and thread roles that still use them) mapped to canonical roles. `lead`
//!   was one ranking for research and product work and maps to both.
//!
//! A *logical owner* (catalog metadata for a deterministic or bookkeeping step) and the
//! *executed role* (what the hub admitted an AI turn as) are both canonical roles; only an AI
//! turn has an executed role.

use serde::{Deserialize, Serialize};

/// One of the 15 kinds of work an AI turn runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalRole {
    Orchestrator,
    ProductOwner,
    Developer,
    Devops,
    Sre,
    Tester,
    Architect,
    Reviewer,
    Pentester,
    TechWriter,
    UxDesigner,
    Researcher,
    Dba,
    ScrumMaster,
    Support,
}

impl CanonicalRole {
    /// Every canonical role, in the order Settings lists them (Orchestrator first).
    pub const ALL: [CanonicalRole; 15] = [
        CanonicalRole::Orchestrator,
        CanonicalRole::ProductOwner,
        CanonicalRole::Developer,
        CanonicalRole::Devops,
        CanonicalRole::Sre,
        CanonicalRole::Tester,
        CanonicalRole::Architect,
        CanonicalRole::Reviewer,
        CanonicalRole::Pentester,
        CanonicalRole::TechWriter,
        CanonicalRole::UxDesigner,
        CanonicalRole::Researcher,
        CanonicalRole::Dba,
        CanonicalRole::ScrumMaster,
        CanonicalRole::Support,
    ];

    /// The wire name (`product_owner`, `tech_writer`, ...).
    pub const fn as_str(self) -> &'static str {
        match self {
            CanonicalRole::Orchestrator => "orchestrator",
            CanonicalRole::ProductOwner => "product_owner",
            CanonicalRole::Developer => "developer",
            CanonicalRole::Devops => "devops",
            CanonicalRole::Sre => "sre",
            CanonicalRole::Tester => "tester",
            CanonicalRole::Architect => "architect",
            CanonicalRole::Reviewer => "reviewer",
            CanonicalRole::Pentester => "pentester",
            CanonicalRole::TechWriter => "tech_writer",
            CanonicalRole::UxDesigner => "ux_designer",
            CanonicalRole::Researcher => "researcher",
            CanonicalRole::Dba => "dba",
            CanonicalRole::ScrumMaster => "scrum_master",
            CanonicalRole::Support => "support",
        }
    }

    /// The canonical role with exactly this wire name. Older names are not accepted here: see
    /// [`routing_role`] for those.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.as_str() == name)
    }
}

impl std::fmt::Display for CanonicalRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where flows run: this computer alone, Tamma AI Lite, or the full Brain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Tamma AI is off: only this computer's own flows run.
    Local,
    /// Tamma AI Lite (the reference pack).
    Lite,
    /// The full Brain (Elsa cells).
    Full,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::Local, Tier::Lite, Tier::Full];

    pub const fn as_str(self) -> &'static str {
        match self {
            Tier::Local => "local",
            Tier::Lite => "lite",
            Tier::Full => "full",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == name)
    }
}

use CanonicalRole as R;

/// Older role names and the canonical roles each now stands for. A canonical name maps to
/// itself and is not listed. `scrum_master` was never renamed.
const LEGACY: &[(&str, &[CanonicalRole])] = &[
    // The Roles page's former kinds of work.
    ("chat", &[R::Orchestrator]),
    ("lead", &[R::ProductOwner, R::Researcher]),
    ("writer", &[R::TechWriter]),
    // Former routing roles and their aliases.
    ("orc", &[R::Orchestrator]),
    ("triager", &[R::ProductOwner]),
    ("analyst", &[R::ProductOwner]),
    ("planner", &[R::Architect]),
    ("security", &[R::Pentester]),
    ("implementer", &[R::Developer]),
    ("debugger", &[R::Developer]),
    ("repairer", &[R::Developer]),
    ("senior_developer", &[R::Developer]),
    ("coder", &[R::Developer]),
    ("tech-writer", &[R::TechWriter]),
    ("ux-designer", &[R::UxDesigner]),
    ("qa", &[R::Tester]),
    ("qa-lead", &[R::Tester]),
];

/// The canonical roles an older (or canonical) role name stands for: one role for every name
/// but `lead`, which maps to `product_owner` and `researcher`. Case and surrounding space are
/// ignored; `reviewer-<seat>` is `reviewer`. Empty for a name that is no role (`decisions`).
pub fn legacy_roles(name: &str) -> &'static [CanonicalRole] {
    let name = name.trim().to_ascii_lowercase();
    if let Some(i) = CanonicalRole::ALL.iter().position(|r| r.as_str() == name) {
        return std::slice::from_ref(&CanonicalRole::ALL[i]);
    }
    if name.starts_with("reviewer-") {
        return &[R::Reviewer];
    }
    LEGACY
        .iter()
        .find(|(from, _)| *from == name)
        .map_or(&[], |(_, to)| to)
}

/// The one canonical role a turn named `name` routes as: the first of [`legacy_roles`]
/// (`lead` routes as `product_owner`). `None` for a name that is no role.
pub fn routing_role(name: &str) -> Option<CanonicalRole> {
    legacy_roles(name).first().copied()
}

/// Whether `name` is an older name rather than a canonical one.
pub fn is_legacy(name: &str) -> bool {
    CanonicalRole::parse(name.trim()).is_none() && !legacy_roles(name).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_exactly_fifteen_canonical_roles_with_distinct_wire_names() {
        let names: std::collections::BTreeSet<_> =
            CanonicalRole::ALL.iter().map(|r| r.as_str()).collect();
        assert_eq!(names.len(), 15);
        assert_eq!(
            names,
            [
                "orchestrator",
                "product_owner",
                "developer",
                "devops",
                "sre",
                "tester",
                "architect",
                "reviewer",
                "pentester",
                "tech_writer",
                "ux_designer",
                "researcher",
                "dba",
                "scrum_master",
                "support",
            ]
            .into_iter()
            .collect()
        );
    }

    #[test]
    fn every_canonical_role_round_trips_through_json() {
        for role in CanonicalRole::ALL {
            let wire = serde_json::to_value(role).unwrap();
            assert_eq!(wire, role.as_str());
            assert_eq!(serde_json::from_value::<CanonicalRole>(wire).unwrap(), role);
            assert_eq!(CanonicalRole::parse(role.as_str()), Some(role));
        }
    }

    #[test]
    fn triager_and_unknown_names_are_not_canonical_roles() {
        for name in ["triager", "planner", "lead", "chat", "Developer", "nobody"] {
            assert!(serde_json::from_value::<CanonicalRole>(name.into()).is_err());
            assert_eq!(CanonicalRole::parse(name), None);
        }
    }

    #[test]
    fn legacy_names_map_as_the_story_lists_them() {
        let one = |n: &str| legacy_roles(n).to_vec();
        assert_eq!(one("triager"), [R::ProductOwner]);
        assert_eq!(one("analyst"), [R::ProductOwner]);
        assert_eq!(one("planner"), [R::Architect]);
        assert_eq!(one("security"), [R::Pentester]);
        for dev in [
            "implementer",
            "debugger",
            "repairer",
            "senior_developer",
            "coder",
        ] {
            assert_eq!(one(dev), [R::Developer], "{dev}");
        }
        assert_eq!(one("lead"), [R::ProductOwner, R::Researcher]);
        assert_eq!(one("chat"), [R::Orchestrator]);
        assert_eq!(one("orc"), [R::Orchestrator]);
        assert_eq!(one("writer"), [R::TechWriter]);
        assert_eq!(one("tech-writer"), [R::TechWriter]);
        assert_eq!(one("ux-designer"), [R::UxDesigner]);
        assert_eq!(one("scrum_master"), [R::ScrumMaster]);
        assert_eq!(one(" Reviewer-Security "), [R::Reviewer]);
        assert!(one("decisions").is_empty());
    }

    #[test]
    fn every_canonical_name_maps_to_itself_and_is_not_legacy() {
        for role in CanonicalRole::ALL {
            assert_eq!(legacy_roles(role.as_str()), [role]);
            assert_eq!(routing_role(role.as_str()), Some(role));
            assert!(!is_legacy(role.as_str()));
        }
        assert!(is_legacy("triager"));
        assert!(!is_legacy("decisions"));
    }

    #[test]
    fn lead_routes_as_product_owner() {
        assert_eq!(routing_role("lead"), Some(R::ProductOwner));
    }

    #[test]
    fn tiers_round_trip() {
        for tier in Tier::ALL {
            assert_eq!(Tier::parse(tier.as_str()), Some(tier));
            assert_eq!(serde_json::to_value(tier).unwrap(), tier.as_str());
        }
        assert_eq!(Tier::parse("saas"), None);
    }
}
