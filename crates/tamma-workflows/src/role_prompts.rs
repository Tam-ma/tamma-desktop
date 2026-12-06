//! Which SaaS role+action prompt each Desktop stage uses.
//!
//! Tamma SaaS resolves every step's prompt by `(role, action)` from its prompt store. Desktop
//! vendors that store into the built-in config layer (`tamma-threads`, `prompts/roles/`), and the
//! host resolves an entry through the config layers (project, then user, then built-in action,
//! then built-in role `_system`; anything else is an error). This module only names the entry a
//! stage needs; it never reads files.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

/// One stage's prompt: a SaaS wire role and one of its actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagePrompt {
    /// Canonical stage name (see [`canonical_stage`]).
    pub stage: &'static str,
    /// SaaS wire role (the folder under `prompts/roles/`).
    pub role: &'static str,
    /// Action file name without `.md`.
    pub action: &'static str,
}

const fn sp(stage: &'static str, role: &'static str, action: &'static str) -> StagePrompt {
    StagePrompt {
        stage,
        role,
        action,
    }
}

/// The stage map. `implement` has two entries: features and bug fixes.
pub const STAGE_PROMPTS: &[StagePrompt] = &[
    sp("plan", "architect", "plan-system-design"),
    sp("implement", "developer", "implement-feature"),
    sp("implement", "developer", "implement-fix"),
    sp("test", "tester", "write-tests"),
    sp("review", "senior_developer", "code-review"),
    sp("docs", "tech_writer", "write-user-docs"),
    sp("triage", "product_owner", "triage-intake"),
    sp("accept", "product_owner", "review-acceptance"),
];

/// The canonical stage a Desktop stage id belongs to, if it has a role+action prompt.
/// Stages without one (research, clarity check, visual check, effects) keep Tamma's own
/// contract alone.
pub fn canonical_stage(stage_id: &str) -> Option<&'static str> {
    Some(match stage_id {
        "plan" => "plan",
        "implement" => "implement",
        "test" | "test_spec" => "test",
        "review" | "diff_review" => "review",
        "docs" => "docs",
        "triage" => "triage",
        "accept" | "acceptance" => "accept",
        _ => return None,
    })
}

/// The `(role, action)` prompt for a stage. `bug` picks `implement-fix` over
/// `implement-feature`.
pub fn stage_prompt(stage_id: &str, bug: bool) -> Option<StagePrompt> {
    let stage = canonical_stage(stage_id)?;
    let mut entries = STAGE_PROMPTS.iter().filter(|p| p.stage == stage);
    if stage == "implement" {
        let want = if bug {
            "implement-fix"
        } else {
            "implement-feature"
        };
        return entries.find(|p| p.action == want).copied();
    }
    entries.next().copied()
}

/// Whether a run's issue is a bug fix, from bug words in its title (a run's start parameters
/// carry no issue type).
pub fn issue_is_bug(params: &Value) -> bool {
    const BUG_WORDS: &[&str] = &["bug", "bugfix", "fix", "regression", "crash", "defect"];
    params["title"].as_str().is_some_and(|title| {
        title
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| BUG_WORDS.contains(&w.to_ascii_lowercase().as_str()))
    })
}

/// Resolves `(repository root, role, action)` to the rendered role+action prompt. Installed by
/// the host (the config catalog); an `Err` is a loud resolution failure that fails the step.
pub type RolePromptSource =
    Arc<dyn Fn(Option<&Path>, &str, &str) -> crate::Result<String> + Send + Sync>;

/// Places the role+action prompt, without its own reply examples, before Tamma's step contract.
pub fn compose(role_prompt: Option<&str>, contract: String) -> String {
    match role_prompt.map(str::trim).filter(|p| !p.is_empty()) {
        None => contract,
        Some(prompt) => format!(
            "{}\n\n## Tamma step contract\nWhere the guidance above names an output format, the contract below takes precedence.\n\n{contract}",
            without_reply_examples(prompt)
        ),
    }
}

/// A role prompt without the reply shapes it was written for: each fenced `json` example, the
/// sentence that introduces it (the one ending in `:` just before the fence) and the paragraph
/// of field rules right after it. Desktop's steps reply in the shape their contract gives, and
/// never read `.tamma/report.json`; v0.1.46 tabby-currency's diff review copied the example in
/// `senior_developer/code-review.md` (`file`/`line`/`issue`/`fix`) and was sent back 8 times.
/// The prompt files stay as pinned from the SaaS prompt store.
fn without_reply_examples(prompt: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut lines = prompt.lines();
    while let Some(line) = lines.next() {
        if !line.trim_start().starts_with("```json") {
            out.push(line.to_owned());
            continue;
        }
        // The introducing sentence: the end of the line before the fence, from the last
        // sentence break.
        if let Some(intro) = out.pop() {
            let text = intro.trim_end();
            if text.ends_with(':') {
                let kept = text.rfind(". ").map_or("", |at| &text[..=at]);
                if !kept.trim().is_empty() {
                    out.push(kept.to_owned());
                }
            } else {
                out.push(intro);
            }
        }
        for fenced in lines.by_ref() {
            if fenced.trim() == "```" {
                break;
            }
        }
        for after in lines.by_ref() {
            if after.trim().is_empty() {
                out.push(String::new());
                break;
            }
        }
    }
    let mut text = String::new();
    let mut blank = false;
    for line in out {
        let is_blank = line.trim().is_empty();
        if !(is_blank && blank) {
            text.push_str(&line);
            text.push('\n');
        }
        blank = is_blank;
    }
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The diff review's role prompt reaches the model without its reply example: the
    /// sentence before it, the fenced object and the field rules after it are gone, and the
    /// review guidance around them is kept.
    #[test]
    fn a_role_prompt_loses_its_reply_example_and_keeps_its_guidance() {
        let prompt = "Review the change.\n\nSeverity: `critical` breaks production.\nDecision: `REQUEST_CHANGES` when any critical issue remains.\n\nReply with one JSON object of this shape:\n```json\n{\n  \"issues\": [{\"file\": \"p\", \"line\": \"12\", \"issue\": \"what\", \"fix\": \"how\"}],\n  \"summary\": {\"decision\": \"APPROVE\", \"filesReviewed\": 0}\n}\n```\nWhen you find nothing, return `\"issues\": []`. `filesReviewed` is a count.\n\nDo not change files.";
        let out = compose(Some(prompt), "CONTRACT".into());
        for gone in [
            "```",
            "\"fix\"",
            "filesReviewed",
            "Reply with one JSON object",
        ] {
            assert!(!out.contains(gone), "{gone}: {out}");
        }
        for kept in [
            "Review the change.",
            "Severity: `critical`",
            "Do not change files.",
            "CONTRACT",
        ] {
            assert!(out.contains(kept), "{kept}: {out}");
        }
        // A sentence before the introducing one, on the same line, is kept.
        let inline = "Write the test and run it. Also write `.tamma/report.json` as JSON:\n```json\n{\"reproduced\": true}\n```\n`reproduced` is a boolean.\n\nIf there is no defect, write no test.";
        assert_eq!(
            without_reply_examples(inline),
            "Write the test and run it.\n\nIf there is no defect, write no test."
        );
    }

    /// Every pinned role prompt a Desktop step uses reaches its model with no JSON example
    /// (`senior_developer/code-review.md` held the one the v0.1.46 diff review copied).
    #[test]
    fn no_role_prompt_a_step_uses_keeps_a_json_example() {
        let roles =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tamma-threads/prompts/roles");
        for (role, action) in [
            ("senior_developer", "code-review"),
            ("developer", "self-review"),
            ("developer", "debug"),
            ("architect", "plan-system-design"),
            ("tester", "write-tests"),
            ("tester", "write-regression-test"),
            ("product_owner", "triage-intake"),
        ] {
            let text = std::fs::read_to_string(roles.join(role).join(format!("{action}.md")))
                .unwrap_or_else(|e| panic!("{role}/{action}: {e}"));
            assert!(
                text.contains("```json"),
                "{role}/{action} has an example to remove"
            );
            let out = without_reply_examples(&text);
            assert!(!out.contains("```json"), "{role}/{action}: {out}");
        }
    }

    #[test]
    fn every_stage_names_one_prompt() {
        for (stage, role, action) in [
            ("plan", "architect", "plan-system-design"),
            ("test_spec", "tester", "write-tests"),
            ("diff_review", "senior_developer", "code-review"),
            ("docs", "tech_writer", "write-user-docs"),
            ("triage", "product_owner", "triage-intake"),
            ("accept", "product_owner", "review-acceptance"),
        ] {
            let p = stage_prompt(stage, false).expect(stage);
            assert_eq!((p.role, p.action), (role, action), "{stage}");
        }
        assert_eq!(
            stage_prompt("implement", false).map(|p| p.action),
            Some("implement-feature")
        );
        assert_eq!(
            stage_prompt("implement", true).map(|p| p.action),
            Some("implement-fix")
        );
        assert_eq!(stage_prompt("research", false), None);
        assert_eq!(stage_prompt("visual_verify", false), None);
    }

    #[test]
    fn engine_stages_with_prompts_are_mapped() {
        for def in crate::engine::catalog() {
            for stage in &def.stages {
                let id = stage.id();
                if matches!(
                    id,
                    "plan" | "test_spec" | "implement" | "diff_review" | "triage"
                ) {
                    assert!(stage_prompt(id, false).is_some(), "{id}");
                }
            }
        }
    }

    #[test]
    fn bug_detection() {
        assert!(issue_is_bug(&json!({"title": "Fix crash on save"})));
        assert!(issue_is_bug(&json!({"title": "Regression: login loops"})));
        assert!(!issue_is_bug(&json!({"title": "Add dark mode"})));
        assert!(!issue_is_bug(&json!({"title": "Prefix the debug log"})));
        assert!(!issue_is_bug(&json!({})));
    }

    #[test]
    fn contract_follows_the_role_prompt() {
        assert_eq!(compose(None, "C".into()), "C");
        assert_eq!(compose(Some("  "), "C".into()), "C");
        let out = compose(Some("You are a developer."), "Reply with JSON.".into());
        assert!(out.starts_with("You are a developer."));
        assert!(out.ends_with("Reply with JSON."));
    }
}
