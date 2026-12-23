//! A step blocked by a program it needs and could not install (the tabby-currency run, v0.1.44:
//! `wrangler` was not installed, a global install was refused, and the run went back to the same
//! check round after round). Both the coding and the debug policy use these rules:
//!
//! - The agent installs a missing program into the run folder as a governed action (for npm,
//!   `npm install --no-save <package>`), never for the whole computer.
//! - When it truly cannot, the run asks the person once: "needs X, could not install it because
//!   Y", and offers to skip the checks that need X, to use an alternative, or to stop.
//! - The answer changes what happens next. A step blocked by a missing program after the person
//!   answered (whatever it is called: `npx wrangler`, `wrangler@4`, `./node_modules/.bin/wrangler`)
//!   is not tried again unchanged and not asked about again: the run escalates. The answer holds
//!   across the chain: a debug hand-off starts with it, and the coding run gets back what the
//!   debug run was answered.

use super::receipt::MissingTool;
use crate::requirements::WaitChoice;
use serde::{Deserialize, Serialize};

/// The reason code of the wait a step stops at when it needs a program it could not install.
pub const MISSING_TOOL: &str = "missing_tool";
/// Skip the checks that need the missing program (the run goes on without them): the
/// debug policy's "proceed".
pub use super::debug::CHOICE_PROCEED;
/// The escalation code of a step blocked by the same program after the person answered.
pub const STILL_MISSING: &str = "missing_tool_after_answer";
/// The escalation code of a step that got, right after the person's answer, the same result
/// the person was asked about.
pub const SAME_AFTER_ANSWER: &str = "same_result_after_answer";
/// Install the program: the agent's next attempt installs it as a normal action, under the
/// run's action levels (it runs when the dial allows it, and asks through the usual approval
/// when it is above the level). The run never stops at a recommendation.
pub const CHOICE_INSTALL: &str = "install";

/// The longest program name and reason kept from a reply.
const MAX_TOOL_CHARS: usize = 80;
const MAX_WHY_CHARS: usize = 400;

/// The program and reason a reply gave, on one line, without control characters, and bounded;
/// `None` without a program name. The agent wrote them: they reach the person's card.
pub fn read(tool: Option<&str>, why: Option<&str>) -> Option<MissingTool> {
    let tool = one_line(tool?, MAX_TOOL_CHARS);
    if tool.is_empty() {
        return None;
    }
    let why = Some(one_line(why.unwrap_or_default(), MAX_WHY_CHARS))
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "no reason was given".into());
    Some(MissingTool { tool, why })
}

/// `text` with every control character (newlines too) read as a space, runs of spaces as one,
/// and at most `max` characters.
fn one_line(text: &str, max: usize) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// The program a name means: `npx wrangler dev`, `pnpm dlx wrangler`, `wrangler@4` and
/// `./node_modules/.bin/wrangler` are all `wrangler` (a runner, flags, a path, a version and
/// arguments dropped).
pub fn key(tool: &str) -> String {
    let lower = tool.trim().to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    let rest = match words.as_slice() {
        ["npx" | "pnpx" | "bunx", rest @ ..]
        | ["pnpm" | "yarn", "dlx", rest @ ..]
        | ["npm", "exec", rest @ ..] => rest,
        all => all,
    };
    let program = rest
        .iter()
        .find(|w| !w.starts_with('-'))
        .copied()
        .unwrap_or_default();
    let base = program.rsplit(['/', '\\']).next().unwrap_or_default();
    match base.split('@').next().unwrap_or_default() {
        "" => lower,
        name => name.to_owned(),
    }
}

/// What the person was answered about missing programs, in a run and the runs it hands off to
/// (a debug run starts with its coding run's, and gives its own back).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    /// The programs the person was asked about.
    #[serde(default)]
    pub asked: Vec<String>,
    /// Those whose checks the person chose to skip.
    #[serde(default)]
    pub skipped: Vec<String>,
}

impl Answered {
    /// Whether the person was already asked: any later step blocked by a missing program,
    /// whatever its name, escalates instead of asking again.
    pub fn any(&self) -> bool {
        !self.asked.is_empty()
    }

    pub fn ask(&mut self, t: &MissingTool) {
        self.asked.push(key(&t.tool));
    }

    /// The program last asked about.
    pub fn last_asked(&self) -> Option<&str> {
        self.asked.last().map(String::as_str)
    }

    /// The person chose to skip the checks that need the program last asked about.
    pub fn skip_last(&mut self) {
        self.skipped.extend(self.asked.last().cloned());
    }

    /// Another run's answers added to these (each program once).
    pub fn merge(&mut self, other: &Answered) {
        for (mine, theirs) in [
            (&mut self.asked, &other.asked),
            (&mut self.skipped, &other.skipped),
        ] {
            for t in theirs {
                if !mine.contains(t) {
                    mine.push(t.clone());
                }
            }
        }
    }

    /// The standing notes the next turns get, one per skipped program.
    pub fn notes(&self) -> impl Iterator<Item = String> + '_ {
        self.skipped.iter().map(|t| skip_note(t))
    }
}

/// The one question the run asks about a program.
pub fn question(stage_label: &str, t: &MissingTool) -> String {
    format!(
        "{stage_label}: this needs {}, and Tamma could not install it because {}. How should it go on: install it, skip the checks that need {}, use an alternative (say which), or stop?",
        t.tool,
        t.why.trim_end_matches('.'),
        t.tool
    )
}

/// The choices at that question.
pub fn options(t: &MissingTool) -> Vec<WaitChoice> {
    vec![
        WaitChoice::new(CHOICE_INSTALL, &format!("Install {}", key(&t.tool))),
        WaitChoice::new(
            CHOICE_PROCEED,
            &format!("Skip the checks that need {}", key(&t.tool)),
        ),
        WaitChoice::new(
            super::debug::CHOICE_MORE_INFO,
            "Use an alternative (say which)",
        ),
        WaitChoice::new(super::debug::CHOICE_ABORT, "Stop"),
    ]
}

/// The longest install step kept from `tool-availability`'s output.
const MAX_HOW_CHARS: usize = 300;

/// `tool-availability`'s `install?: {tool, how}`: the exact tool, and the one command or step
/// that installs it, taken from the project's own setup. The flow installs nothing: the next
/// attempt, or the card's Install choice, runs `how` as a normal action under the run's levels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub tool: String,
    pub how: String,
}

/// The `install` of a `tool-availability` output, kept only when Tamma measured the tool
/// absent and the flow found it `not_available`: never for a denial (that keeps its own denied
/// route), a failing tool, or an alternative. Bounded and on one line.
pub fn read_install(
    output: &serde_json::Value,
    measured: Option<super::refusal::ToolState>,
) -> Option<Install> {
    if measured != Some(super::refusal::ToolState::Absent)
        || output["availability"].as_str() != Some("not_available")
    {
        return None;
    }
    let tool = one_line(output["install"]["tool"].as_str()?, MAX_TOOL_CHARS);
    let how = one_line(output["install"]["how"].as_str()?, MAX_HOW_CHARS);
    (!tool.is_empty() && !how.is_empty()).then_some(Install { tool, how })
}

/// What the next attempt is told once the person chose to install `tool`; `how`, when the
/// project's own setup names the step, is the one to run.
pub fn install_note(tool: &str, how: Option<&str>) -> String {
    let step = match how {
        Some(h) => format!("Run this step from the project's own setup: `{h}`."),
        None => "Install it into the run folder where its package manager can (for an npm package, `npm install --no-save <package>`), otherwise with its usual installer.".to_owned(),
    };
    format!(
        "The person chose to install {tool}. Install it now as a normal action. {step} It runs if the automation level allows it and otherwise asks for approval as usual; wait for that answer. Then run the checks that need {tool} and finish the step. Do not stop at recommending the install."
    )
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
mod install_tests {
    use super::*;
    use crate::devruns::refusal::ToolState;
    use serde_json::json;

    fn output() -> serde_json::Value {
        json!({
            "availability": "not_available",
            "install": { "tool": "wrangler", "how": "npm install --no-save wrangler@4" },
        })
    }

    #[test]
    fn an_absent_tool_s_install_is_kept_and_reaches_the_next_attempt() {
        let i = read_install(&output(), Some(ToolState::Absent)).unwrap();
        assert_eq!(i.tool, "wrangler");
        let note = install_note(&i.tool, Some(&i.how));
        assert!(
            note.contains("`npm install --no-save wrangler@4`"),
            "{note}"
        );
        assert!(note.contains("as a normal action"));
        // Without a known step the agent picks the usual installer.
        assert!(install_note("wrangler", None).contains("its usual installer"));
    }

    #[test]
    fn install_is_ignored_when_the_tool_is_denied() {
        assert_eq!(read_install(&output(), Some(ToolState::Denied)), None);
    }

    #[test]
    fn install_is_ignored_unless_absent_and_not_available() {
        assert_eq!(read_install(&output(), Some(ToolState::Failing)), None);
        assert_eq!(read_install(&output(), None), None);
        let mut alt = output();
        alt["availability"] = json!("alternative");
        assert_eq!(read_install(&alt, Some(ToolState::Absent)), None);
        let mut empty = output();
        empty["install"]["how"] = json!("  ");
        assert_eq!(read_install(&empty, Some(ToolState::Absent)), None);
        let mut long = output();
        long["install"]["how"] = json!(format!("npm i {}\nrm -rf /", "x".repeat(400)));
        let kept = read_install(&long, Some(ToolState::Absent)).unwrap();
        assert!(!kept.how.contains('\n') && kept.how.chars().count() <= 300);
    }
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
        let ids: Vec<String> = options(&t).into_iter().map(|o| o.id).collect();
        assert_eq!(ids, [CHOICE_PROCEED, "more_info", "abort"]);
    }

    #[test]
    fn the_agent_s_program_name_reaches_the_card_on_one_line() {
        let t = read(Some("wran\ngler\u{1b}[31m\t "), Some("off\r\nline\u{7}")).expect("a program");
        assert_eq!(
            (t.tool.as_str(), t.why.as_str()),
            ("wran gler [31m", "off line")
        );
        assert_eq!(read(Some("\n\u{0}\t"), None), None);
        assert_eq!(
            read(Some("wrangler"), Some("\n")).expect("a program").why,
            "no reason was given"
        );
    }

    #[test]
    fn every_spelling_of_a_program_is_the_same_program() {
        for spelled in [
            "wrangler",
            " Wrangler ",
            "npx wrangler",
            "npx -y wrangler@4 dev --local",
            "pnpx wrangler",
            "bunx wrangler",
            "pnpm dlx wrangler",
            "yarn dlx wrangler",
            "npm exec wrangler",
            "wrangler@4",
            "./node_modules/.bin/wrangler",
            "node_modules\\.bin\\wrangler@1",
            "wrangler dev",
            "@cloudflare/wrangler@3.1",
        ] {
            assert_eq!(key(spelled), "wrangler", "{spelled}");
        }
        // A name that is only a runner or a version is kept as it was written.
        assert_eq!(key("npx"), "npx");
        assert_eq!(key("@4"), "@4");
    }

    #[test]
    fn answers_carry_over_once_each() {
        let wrangler = read(Some("npx wrangler"), None).expect("a program");
        let mut coding = Answered::default();
        assert!(!coding.any());
        coding.ask(&wrangler);
        coding.skip_last();
        assert!(coding.any());
        assert_eq!(coding.notes().collect::<Vec<_>>(), [skip_note("wrangler")]);
        let mut debug = Answered::default();
        debug.merge(&coding);
        debug.asked.push("miniflare".into());
        coding.merge(&debug);
        assert_eq!(coding.asked, ["wrangler", "miniflare"]);
        assert_eq!(coding.skipped, ["wrangler"]);
    }
}
