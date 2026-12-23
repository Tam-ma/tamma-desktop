//! A step's calls held for the person: a program the command map does not list, which only the
//! person may allow (`tamma_providers::turns::HeldCall`). The step's agent is refused and
//! stops; the run waits at a wait the Orchestrator puts to the person in the main chat (or on
//! the card), and the Orchestrator's model may only refuse it, never allow it. The person's
//! "allow" is kept for each command exactly as written, in its folder, and the same step goes
//! on in the same agent session, told the answer; their "no" is told to it the same way.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The reason code of the wait a run stops at while a step's calls are held for the person.
pub const HELD_COMMAND: &str = "held_command";
/// The person allows the held commands: each is kept for itself, and the step goes on.
pub const CHOICE_ALLOW: &str = "allow";
/// The commands are not run: the step goes on without them.
pub const CHOICE_DENY: &str = "deny";
/// The most of one command the question shows.
const MAX_SHOWN_CHARS: usize = 300;

/// One held call, as the turn returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldCommand {
    pub request_id: String,
    pub command: String,
    pub key: tamma_decide::approval_memory::ShapeKey,
}

/// The held calls of a turn's result (`held`); none when it has none or they do not read.
pub fn from_value(v: &Value) -> Vec<HeldCommand> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

fn shown(held: &[HeldCommand]) -> String {
    held.iter()
        .map(|h| {
            let mut c: String = h.command.chars().take(MAX_SHOWN_CHARS).collect();
            if h.command.chars().count() > MAX_SHOWN_CHARS {
                c.push('…');
            }
            format!("`{c}`")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The wait's question: what the agent wants to run, and what each answer does.
pub fn question(held: &[HeldCommand]) -> String {
    format!(
        "The agent needs to run {} in this step. Tamma's command map does not list the program, so only you can allow it. Allow runs exactly this command (each word and value, in this folder) now and next time; any other command still asks. Or say no, and the step goes on without it.",
        shown(held)
    )
}

/// What the step is told when it goes on, in the same session.
pub fn answer_note(held: &[HeldCommand], allowed: bool) -> String {
    if allowed {
        format!(
            "The person allowed {} exactly as written. Run it again now, unchanged, and finish the step.",
            shown(held)
        )
    } else {
        format!(
            "The person did not allow {}. Do not run it; finish the step another way within its scope, or report the blocker.",
            shown(held)
        )
    }
}

/// The wait's choices: only "no" is marked for the Orchestrator, so only the person can allow.
pub fn options() -> Vec<crate::requirements::WaitChoice> {
    let mut deny = crate::requirements::WaitChoice::new(CHOICE_DENY, "Don't allow");
    deny.orchestrator = true;
    vec![
        crate::requirements::WaitChoice::new(CHOICE_ALLOW, "Allow this command"),
        deny,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(command: &str) -> HeldCommand {
        HeldCommand {
            request_id: "r1".into(),
            command: command.into(),
            key: tamma_decide::approval_memory::ShapeKey {
                key: "v3:abc".into(),
                shape: "acme-cloud".into(),
                action_id: "unknown".into(),
            },
        }
    }

    #[test]
    fn a_turns_held_calls_read_back_and_only_no_is_the_orchestrators() {
        let v = serde_json::to_value(vec![held("acme-cloud push --all")]).unwrap();
        assert_eq!(from_value(&v), [held("acme-cloud push --all")]);
        assert!(from_value(&Value::Null).is_empty());
        let q = question(&from_value(&v));
        assert!(q.contains("`acme-cloud push --all`"), "{q}");
        let opts = options();
        assert_eq!(
            opts.iter()
                .map(|o| (o.id.as_str(), o.orchestrator))
                .collect::<Vec<_>>(),
            [(CHOICE_ALLOW, false), (CHOICE_DENY, true)]
        );
        assert!(answer_note(&[held("x")], true).contains("allowed `x`"));
        assert!(answer_note(&[held("x")], false).contains("did not allow `x`"));
    }
}
