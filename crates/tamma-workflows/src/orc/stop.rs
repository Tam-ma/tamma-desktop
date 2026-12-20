//! Stop (#976 B). Not written yet: this stub answers that nothing was stopped, so the tests in
//! `tests/chat_stop.rs` fail on behaviour and not on a missing function.

use serde_json::{json, Value};

use crate::error::Result;
use crate::service::Workflows;

impl Workflows {
    /// `orc.stop {project_id, reply_id?, workflow_id?, all_runs?}`.
    pub fn orc_stop(&self, raw: Value, _principal: &str) -> Result<Value> {
        Ok(json!({"project_id": raw["project_id"], "outcome": "not_implemented", "runs": []}))
    }
}
