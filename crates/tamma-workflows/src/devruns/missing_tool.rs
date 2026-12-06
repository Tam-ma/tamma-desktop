//! A step blocked by a program it needs and could not install (the tabby-currency run, v0.1.44:
//! `wrangler` was not installed, a global install was refused, and the run went back to the same
//! check round after round). Both the coding and the debug policy use these rules:
//!
//! - The agent installs a missing program into the run folder as a governed action (for npm,
//!   `npm install --no-save <package>`), never for the whole computer.
//! - When it truly cannot, the run asks the person once: "needs X, could not install it because
//!   Y", and offers to skip the checks that need X, to use an alternative, or to stop.
//! - The answer changes what happens next. A step blocked by the same program after the person
//!   answered is not tried again unchanged and not asked about again: the run escalates.

use super::receipt::MissingTool;
use crate::requirements::WaitChoice;

/// The reason code of the wait a step stops at when it needs a program it could not install.
pub const MISSING_TOOL: &str = "missing_tool";
/// Skip the checks that need the missing program (the run goes on without them).
pub const CHOICE_SKIP: &str = "proceed";
/// The escalation code of a step blocked by the same program after the person answered.
pub const STILL_MISSING: &str = "missing_tool_after_answer";
/// The escalation code of a step that got, right after the person's answer, the same result
/// the person was asked about.
pub const SAME_AFTER_ANSWER: &str = "same_result_after_answer";

/// The longest program name and reason kept from a reply.
const MAX_TOOL_CHARS: usize = 80;
const MAX_WHY_CHARS: usize = 400;

/// The program and reason a reply gave, trimmed and bounded; `None` without a program name.
pub fn read(tool: Option<&str>, why: Option<&str>) -> Option<MissingTool> {
    let tool: String = tool?.trim().chars().take(MAX_TOOL_CHARS).collect();
    if tool.is_empty() {
        return None;
    }
    let why: String = why
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .unwrap_or("no reason was given")
        .chars()
        .take(MAX_WHY_CHARS)
        .collect();
    Some(MissingTool { tool, why })
}

/// The key a program is remembered by (asked about once per run).
pub fn key(tool: &str) -> String {
    tool.trim().to_ascii_lowercase()
}

/// The one question the run asks about a program.
pub fn question(stage_label: &str, t: &MissingTool) -> String {
    format!(
        "{stage_label}: this needs {}, and Tamma could not install it because {}. How should it go on: skip the checks that need {}, use an alternative (say which), or stop?",
        t.tool,
        t.why.trim_end_matches('.'),
        t.tool
    )
}

/// The choices at that question.
pub fn options(tool: &str) -> Vec<WaitChoice> {
    vec![
        WaitChoice::new(CHOICE_SKIP, &format!("Skip the checks that need {tool}")),
        WaitChoice::new(
            super::debug::CHOICE_MORE_INFO,
            "Use an alternative (say which)",
        ),
        WaitChoice::new(super::debug::CHOICE_ABORT, "Stop"),
    ]
}

/// What the next turns are told once the person chose to skip the checks that need `tool`.
pub fn skip_note(tool: &str) -> String {
    format!(
        "The person chose to skip the checks that need {tool}: {tool} is not available here. Do not run, install or look for {tool} again. Report each check that needs it as n/a (not_applicable) with the reason \"{tool} is not available\", and finish the rest of the step."
    )
}

/// Why the run stopped when a step is blocked by the same program after the person answered.
pub fn still_missing_message(tool: &str) -> String {
    format!(
        "The step is still blocked: it needs {tool} after you answered. Tamma stopped instead of asking again or trying the same thing again."
    )
}

/// Why the run stopped when a step got the same result right after the person's answer.
pub fn same_after_answer_message(stage_label: &str) -> String {
    format!(
        "{stage_label}: the same result again after your answer. Tamma stopped instead of trying the same way again."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_without_a_program_name_names_no_missing_program() {
        assert_eq!(read(None, Some("offline")), None);
        assert_eq!(read(Some("  "), Some("offline")), None);
        let t = read(Some(" wrangler "), None).expect("a program");
        assert_eq!(
            (t.tool.as_str(), t.why.as_str()),
            ("wrangler", "no reason was given")
        );
        let long = "x".repeat(1000);
        let t = read(Some(&long), Some(&long)).expect("a program");
        assert_eq!(t.tool.chars().count(), MAX_TOOL_CHARS);
        assert_eq!(t.why.chars().count(), MAX_WHY_CHARS);
    }

    #[test]
    fn the_question_says_what_is_needed_and_why_it_could_not_be_installed() {
        let t = MissingTool {
            tool: "wrangler".into(),
            why: "a global install was refused and the project allows no packages.".into(),
        };
        let q = question("Fixing the cause", &t);
        assert!(q.starts_with("Fixing the cause: this needs wrangler, and Tamma could not install it because a global install was refused and the project allows no packages. How should it go on"), "{q}");
        let ids: Vec<String> = options("wrangler").into_iter().map(|o| o.id).collect();
        assert_eq!(ids, [CHOICE_SKIP, "more_info", "abort"]);
    }
}
