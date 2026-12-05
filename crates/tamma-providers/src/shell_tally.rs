//! What a turn's shell commands did: how many ran, and the failures at the end of the turn
//! with each command and its error output. A turn's caller reads it to tell an agent that
//! cannot run commands at all (every command failing the same way) from a step that failed
//! (see `tamma_workflows::devruns::shell`). It stays on this computer: the result value only,
//! never an event.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;

/// The most failures kept from the end of a turn.
const MAX_FAILURES: usize = 16;
/// Calls started and not finished yet that are remembered (a misbehaving harness never grows
/// the map past this).
const MAX_OPEN: usize = 256;
const MAX_COMMAND_CHARS: usize = 200;
const MAX_ERROR_CHARS: usize = 500;

/// One failed shell command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShellFailure {
    pub command: String,
    pub error: String,
}

/// The shell commands of one turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ShellTally {
    /// Shell commands that finished.
    pub calls: u32,
    /// The failures since the last successful shell command (oldest first, bounded).
    pub trailing_failures: Vec<ShellFailure>,
    #[serde(skip)]
    open: HashMap<String, String>,
}

fn clip(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// The command text of a shell tool call, or `None` when the tool is not a shell tool. Only a
/// shell tool's name counts: another tool with a `command` argument (an MCP tool, say) does
/// not run the agent's shell, and its errors say nothing about it.
fn shell_command(name: &str, input: &Value) -> Option<String> {
    if !crate::env_access::SHELL_TOOLS.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    let field = ["command", "cmd", "commands"]
        .iter()
        .find_map(|k| input.get(*k))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(items) => {
                let parts: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
                (!parts.is_empty()).then(|| parts.join(" "))
            }
            _ => None,
        });
    Some(field.unwrap_or_else(|| name.to_owned()))
}

impl ShellTally {
    /// A tool call started.
    pub fn started(&mut self, call_id: &str, name: &str, input: &Value) {
        if let Some(command) = shell_command(name, input) {
            if self.open.len() < MAX_OPEN {
                self.open
                    .insert(call_id.to_owned(), clip(&command, MAX_COMMAND_CHARS));
            }
        }
    }

    /// A tool call finished: a shell command's result is counted.
    pub fn completed(&mut self, call_id: &str, output: &str, is_error: bool) {
        let Some(command) = self.open.remove(call_id) else {
            return;
        };
        self.calls = self.calls.saturating_add(1);
        if is_error {
            self.trailing_failures.push(ShellFailure {
                command,
                error: clip(output, MAX_ERROR_CHARS),
            });
            if self.trailing_failures.len() > MAX_FAILURES {
                self.trailing_failures.remove(0);
            }
        } else {
            self.trailing_failures.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn counts_shell_commands_and_keeps_the_failures_after_the_last_success() {
        let mut t = ShellTally::default();
        t.started("1", "Bash", &json!({"command": "echo hi"}));
        t.started("2", "Read", &json!({"file_path": "a"}));
        t.completed("2", "contents", false);
        t.completed("1", "Exit code 1", true);
        t.started("3", "shell", &json!({"command": ["npm", "test"]}));
        t.completed("3", "Exit code 1\n", true);
        assert_eq!(t.calls, 2);
        assert_eq!(
            t.trailing_failures,
            [
                ShellFailure {
                    command: "echo hi".into(),
                    error: "Exit code 1".into()
                },
                ShellFailure {
                    command: "npm test".into(),
                    error: "Exit code 1".into()
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({"calls": 2, "trailing_failures": [
                {"command": "echo hi", "error": "Exit code 1"},
                {"command": "npm test", "error": "Exit code 1"}
            ]})
        );
        // A success clears the trailing failures; the count goes on.
        t.started("4", "Bash", &json!({"command": "ls"}));
        t.completed("4", "a b", false);
        assert_eq!((t.calls, t.trailing_failures.len()), (3, 0));
        // Unknown and non-shell calls are not counted.
        t.completed("nope", "x", true);
        assert_eq!(t.calls, 3);
        // A tool with a `command` argument is not a shell tool unless its name says so.
        t.started("5", "mcp__deploy__trigger", &json!({"command": "deploy"}));
        t.completed("5", "denied", true);
        t.started("6", "Task", &json!({"command": "review"}));
        t.completed("6", "error", true);
        assert_eq!((t.calls, t.trailing_failures.len()), (3, 0));
    }
}
