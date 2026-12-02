//! Raise-only environment access floor for live tool approvals (5i part A).
//!
//! A shell command that reaches a labeled target (`ssh`, `kubectl exec|logs|debug`, a database
//! CLI) gets the floor's entry next to its own; the decision takes the highest level, so the
//! floor can only ever ask more of a person, never less. See [`tamma_decide::env_floor`].

use std::path::Path;

use tamma_decide::decision::ActionEntry;
use tamma_decide::env_floor::{self, EnvAction, Floor};

use crate::driver::ApprovalRequest;

/// The shell command a tool approval runs (a string, or an argv array).
fn command_of(req: &ApprovalRequest) -> Option<String> {
    if !matches!(req.tool_name.as_str(), "Bash" | "shell") {
        return None;
    }
    let command = &req.input["command"];
    if let Some(s) = command.as_str() {
        return Some(s.to_owned());
    }
    let argv = command
        .as_array()?
        .iter()
        .map(|v| v.as_str())
        .collect::<Option<Vec<_>>>()?;
    shlex::try_join(argv).ok()
}

/// The floor for this request, if its command reaches a known kind of target.
pub(crate) fn floor_for(root: Option<&Path>, req: &ApprovalRequest) -> Option<(EnvAction, Floor)> {
    env_floor::live_command_floor(&command_of(req)?, root)
}

/// The decision entry carrying this request's floor (`None` when the floor adds nothing).
pub(crate) fn floor_entry(root: Option<&Path>, req: &ApprovalRequest) -> Option<ActionEntry> {
    let (action, floor) = floor_for(root, req)?;
    floor.entry(action)
}

/// True when the floor denies this request outright (no person can allow it).
pub(crate) fn denied(root: Option<&Path>, req: &ApprovalRequest) -> bool {
    floor_for(root, req).is_some_and(|(_, f)| f == Floor::Never)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(tool: &str, input: serde_json::Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
        }
    }

    #[test]
    fn reads_string_and_argv_commands_only_for_shell_tools() {
        assert_eq!(
            command_of(&req("Bash", json!({"command": "ssh a"}))).as_deref(),
            Some("ssh a")
        );
        assert_eq!(
            command_of(&req("shell", json!({"command": ["kubectl", "exec", "p"]}))).as_deref(),
            Some("kubectl exec p")
        );
        assert_eq!(command_of(&req("Read", json!({"command": "ssh a"}))), None);
    }

    /// A host nobody labels, so it is prod.
    const HOST: &str = "tamma-floor-test-unlabeled-7f3a";

    #[test]
    fn the_live_approval_path_raises_but_never_lowers() {
        use crate::approvals::ReadPolicy;
        use tamma_decide::decision::{DecisionModule, DecisionOutcome};
        let root = tempfile::tempdir().unwrap();
        let policy = ReadPolicy {
            dial: 100,
            ..ReadPolicy::default()
        };
        let decide = |command: &str| {
            let r = req("Bash", json!({ "command": command }));
            let d = policy.classify_decision("p", "r", Some(root.path()), &r);
            (
                DecisionModule::with_rules(100).preview(&d),
                policy.env_denied(Some(root.path()), &r),
            )
        };
        // Prod server shell without a read-only role: denied, even at the highest dial.
        let (d, denied) = decide(&format!("ssh {HOST} uptime"));
        assert_eq!(d.outcome, DecisionOutcome::Refuse);
        assert_eq!(d.action_id, "effect:env.shell");
        assert!(denied);
        // Prod database read without a read-only role: always a person.
        let (d, denied) = decide(&format!("psql -h {HOST} -c 'select 1'"));
        assert_eq!(d.outcome, DecisionOutcome::Escalate);
        assert_eq!(d.level, tamma_decide::decision::ALWAYS_HUMAN);
        assert!(!denied);
        // Everything else keeps today's rules: a read-only command still runs by itself.
        let (d, denied) = decide("ls");
        assert!(d.is_proceed());
        assert!(!denied);
    }
}
