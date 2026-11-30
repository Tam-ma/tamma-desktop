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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionSettings {
    pub consent: bool,
    #[serde(flatten)]
    pub points: BTreeMap<String, PointPolicy>,
}
impl Default for DecisionSettings {
    fn default() -> Self {
        Self {
            consent: false,
            points: POINT_IDS
                .iter()
                .map(|id| (id.to_string(), PointPolicy::default()))
                .collect(),
        }
    }
}
impl DecisionSettings {
    pub fn valid(&self) -> bool {
        self.points.len() == POINT_IDS.len()
            && POINT_IDS.iter().all(|id| {
                self.points
                    .get(*id)
                    .is_some_and(|p| p.valid() && (*id == "P3" || p.role_models.is_empty()))
            })
    }
}
