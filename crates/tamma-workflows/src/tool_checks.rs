//! What a run does with a step's tool call when one of Tamma's checks of it ran out of time
//! (#1008). The check failed closed, so the call would be refused as if it were out of bounds;
//! what happens instead is the flow's to say (`tool_checks.on_time_out` in `workflow.start`).
//! Code keeps only the floor: an incomplete check never allows a call by itself, and a call
//! the rules refuse is never put to a person.

use serde::{Deserialize, Serialize};

use crate::engine::WorkflowRow;

/// A run's `tool_checks` start parameter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolChecks {
    #[serde(default)]
    pub on_time_out: OnTimeOut,
}

/// What a step's call whose check ran out of time gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnTimeOut {
    /// Refused, and the refusal recorded with the check that ran out of time.
    #[default]
    Refuse,
    /// Checked once more with the matcher's full time budget; refused and recorded if that
    /// runs out too.
    Retry,
    /// Put to a person, at the level that always asks; refused and recorded instead when the
    /// rules refuse any part of the call.
    Hold,
}

/// The run's choice; [`OnTimeOut::Refuse`] when it set none (or for a call outside a run).
pub fn on_time_out(workflow: Option<&WorkflowRow>) -> OnTimeOut {
    workflow
        .and_then(|wf| serde_json::from_value::<ToolChecks>(wf.params["tool_checks"].clone()).ok())
        .map_or_else(OnTimeOut::default, |c| c.on_time_out)
}
