//! Values shared by the layered catalog and the daemon's blocking decision port.
use super::*;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointPolicy {
    pub mode: DecisionMode,
    pub thresholds: BTreeMap<String, f64>,
    pub deadline_ms: u64,
    pub retry_budget: u8,
}
impl Default for PointPolicy {
    fn default() -> Self {
        Self {
            mode: DecisionMode::Off,
            thresholds: BTreeMap::default(),
            deadline_ms: 1500,
            retry_budget: 1,
        }
    }
}
impl PointPolicy {
    pub fn valid(&self) -> bool {
        self.deadline_ms > 0
            && self
                .thresholds
                .iter()
                .all(|(k, v)| !k.is_empty() && (0.0..=1.0).contains(v))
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
            && POINT_IDS
                .iter()
                .all(|id| self.points.get(*id).is_some_and(PointPolicy::valid))
    }
}
