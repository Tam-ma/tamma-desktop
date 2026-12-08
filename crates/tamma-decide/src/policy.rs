//! Values shared by the layered catalog and the daemon's blocking decision port.
use super::*;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleModelPair {
    pub small: String,
    pub large: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointPolicy {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_models: BTreeMap<String, RoleModelPair>,
    pub mode: DecisionMode,
    pub thresholds: BTreeMap<String, f64>,
    pub deadline_ms: u64,
    pub retry_budget: u8,
}
impl Default for PointPolicy {
    fn default() -> Self {
        Self {
            role_models: BTreeMap::new(),
            mode: DecisionMode::Off,
            thresholds: BTreeMap::default(),
            deadline_ms: 1500,
            retry_budget: 1,
        }
    }
}
impl PointPolicy {
    pub fn valid(&self) -> bool {
        self.role_models.iter().all(|(role, pair)| {
            !role.trim().is_empty()
                && !pair.small.trim().is_empty()
                && !pair.large.trim().is_empty()
        }) && self.deadline_ms > 0
            && self.thresholds.iter().all(|(k, v)| {
                !k.is_empty() && (0.0..=1.0).contains(v) && (k != "noul_certainty" || *v > 0.5)
            })
    }
    pub fn apply(&self, point: &mut DecisionPoint) {
        point.mode = self.mode;
        point.thresholds = self.thresholds.clone();
        point.deadline = Duration::from_millis(self.deadline_ms);
        point.retry_budget = self.retry_budget;
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DecisionSettings {
    /// The raw consent switch. Use [`DecisionSettings::consented`]: a consent only counts
    /// under the current consent text.
    pub consent: bool,
    /// The consent text version `consent` was given under (stamped by the daemon when consent
    /// is given). Missing means a consent from before versioning.
    #[serde(default)]
    pub consent_version: u32,
    /// Read only from Tamma-owned runtime config (see `Threads::decision_settings`).
    #[serde(default)]
    pub context_mode: ContextMode,
    /// Experimental opt-in allowing `JevDecider` to act (tighten-only) in the shared decision module.
    /// Always off by default; runtime also requires `consent == true` and a saved TypeSafe key.
    #[serde(default)]
    pub act_enabled: bool,
    #[serde(flatten)]
    pub points: BTreeMap<String, PointPolicy>,
}
impl<'de> Deserialize<'de> for DecisionSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = DecisionSettings;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a decisions settings map with `consent` and point policies")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut consent = None;
                let mut consent_version = None;
                let mut context_mode = None;
                let mut act_enabled = None;
                let mut points = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "consent" {
                        if consent.is_some() {
                            return Err(serde::de::Error::duplicate_field("consent"));
                        }
                        consent = Some(map.next_value::<bool>()?);
                    } else if key == "consent_version" {
                        if consent_version.is_some() {
                            return Err(serde::de::Error::duplicate_field("consent_version"));
                        }
                        consent_version = Some(map.next_value::<u32>()?);
                    } else if key == "context_mode" {
                        if context_mode.is_some() {
                            return Err(serde::de::Error::duplicate_field("context_mode"));
                        }
                        context_mode = Some(map.next_value::<ContextMode>()?);
                    } else if key == "act_enabled" {
                        if act_enabled.is_some() {
                            return Err(serde::de::Error::duplicate_field("act_enabled"));
                        }
                        act_enabled = Some(map.next_value::<bool>()?);
                    } else if POINT_IDS.contains(&key.as_str()) {
                        let policy = map.next_value::<PointPolicy>()?;
                        if points.insert(key, policy).is_some() {
                            return Err(serde::de::Error::custom("duplicate decision point"));
                        }
                    } else {
                        // Ignore retired/unknown point keys (e.g. v0.1.11 P1/P2) on load so
                        // upgrades keep consent and active P3–P7 settings intact.
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                let consent = consent.ok_or_else(|| serde::de::Error::missing_field("consent"))?;
                Ok(DecisionSettings {
                    consent,
                    consent_version: consent_version.unwrap_or(0),
                    context_mode: context_mode.unwrap_or_default(),
                    act_enabled: act_enabled.unwrap_or(false),
                    points,
                })
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}
impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            consent: false,
            consent_version: 0,
            context_mode: ContextMode::Full,
            act_enabled: false,
            points: POINT_IDS
                .iter()
                .map(|id| (id.to_string(), PointPolicy::default()))
                .collect(),
        }
    }
}
/// Keys of the `decisions` section other than point ids.
pub const SETTINGS_KEYS: [&str; 4] = ["consent", "consent_version", "context_mode", "act_enabled"];

impl DecisionSettings {
    /// Consent given under the current consent text. An older consent does not count.
    pub fn consented(&self) -> bool {
        self.consent && self.consent_version >= CONSENT_VERSION
    }

    /// Retains only active point IDs (`POINT_IDS`), dropping retired/unknown keys.
    pub fn strip_unknown_points(&mut self) {
        self.points.retain(|id, _| POINT_IDS.contains(&id.as_str()));
    }

    pub fn valid(&self) -> bool {
        self.points.len() == POINT_IDS.len()
            && POINT_IDS.iter().all(|id| {
                self.points
                    .get(*id)
                    .is_some_and(|p| p.valid() && (*id == "P3" || p.role_models.is_empty()))
            })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn v0_1_11_config_with_p1_p7_loads() {
        let legacy = json!({
            "consent": true,
            "P1": {"mode": "act", "thresholds": {"propose_work": 0.8}, "deadline_ms": 1500, "retry_budget": 1},
            "P2": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1},
            "P3": {
                "mode": "recommend",
                "thresholds": {"small": 0.85, "large": 0.85},
                "deadline_ms": 1200,
                "retry_budget": 1,
                "role_models": {"implementer": {"small": "mini", "large": "max"}}
            },
            "P4": {"mode": "observe", "thresholds": {}, "deadline_ms": 1400, "retry_budget": 2},
            "P5": {"mode": "observe", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1},
            "P6": {"mode": "off", "thresholds": {}, "deadline_ms": 1500, "retry_budget": 1},
            "P7": {"mode": "recommend", "thresholds": {}, "deadline_ms": 1300, "retry_budget": 1}
        });

        let parsed: DecisionSettings = serde_json::from_value(legacy).unwrap();
        assert!(parsed.valid());
        assert!(parsed.consent);
        assert_eq!(parsed.points.len(), POINT_IDS.len());
        // P1 and P2 are active points again (#206): their rows load like any other.
        assert_eq!(parsed.points["P1"].mode, DecisionMode::Act);
        assert_eq!(parsed.points["P2"].mode, DecisionMode::Observe);
        assert_eq!(parsed.points["P3"].mode, DecisionMode::Recommend);
        assert_eq!(parsed.points["P3"].deadline_ms, 1200);
        assert_eq!(parsed.points["P3"].role_models["implementer"].small, "mini");
        assert_eq!(parsed.points["P4"].mode, DecisionMode::Observe);
        assert_eq!(parsed.points["P4"].deadline_ms, 1400);
        assert_eq!(parsed.points["P4"].retry_budget, 2);
        assert_eq!(parsed.points["P5"].mode, DecisionMode::Observe);
        assert_eq!(parsed.points["P6"].mode, DecisionMode::Off);
        assert_eq!(parsed.points["P7"].mode, DecisionMode::Recommend);
        assert_eq!(parsed.points["P7"].deadline_ms, 1300);

        // A consent from before the consent text changed does not count.
        assert!(!parsed.consented());
        assert_eq!(parsed.context_mode, ContextMode::Full);

        let reserialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(reserialized["P2"]["mode"], json!("observe"));
        // Unknown point keys are still dropped on load.
        let unknown: DecisionSettings =
            serde_json::from_value(json!({"consent": false, "P9": {"mode": "act"}})).unwrap();
        assert!(!unknown.points.contains_key("P9"));
        assert_eq!(reserialized["consent"], json!(true));
    }

    #[test]
    fn only_a_consent_under_the_current_text_counts() {
        let settings =
            |v: serde_json::Value| -> DecisionSettings { serde_json::from_value(v).unwrap() };
        assert!(!settings(json!({"consent": true})).consented());
        assert!(!settings(json!({"consent": true, "consent_version": 1})).consented());
        assert!(
            !settings(json!({"consent": false, "consent_version": CONSENT_VERSION})).consented()
        );
        assert!(settings(json!({"consent": true, "consent_version": CONSENT_VERSION})).consented());
        assert_eq!(
            settings(json!({"consent": false, "context_mode": "abstract"})).context_mode,
            ContextMode::Abstract
        );
        assert!(serde_json::from_value::<DecisionSettings>(
            json!({"consent": false, "context_mode": "everything"})
        )
        .is_err());
    }
}
