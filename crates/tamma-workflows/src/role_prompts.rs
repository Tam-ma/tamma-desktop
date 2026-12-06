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

/// The guidance a role prompt brings into a step: the prompt without its reply examples.
pub(crate) fn guidance(prompt: &str) -> String {
    without_reply_examples(prompt)
}

/// A role prompt without the reply shapes it was written for. A reply block is a JSON object or
/// array that starts a line, fenced (``` or ~~~, any info string or none) or not; serde finds
/// where it ends, and a closing fence right after it goes with it, so an unclosed fence takes
/// nothing else. The sentence that introduces a block (the end of the line just before it, when
/// that line ends in `:`) goes too. Everything else stays, the field rules after a block
/// included: Desktop's contracts say how those map onto the reply they ask for. Desktop's steps
/// reply in their contract's shape; v0.1.46 tabby-currency's diff review copied the example in
/// `senior_developer/code-review.md` (`file`/`line`/`issue`/`fix`) and was sent back 8 times.
/// The prompt files stay as pinned from the SaaS prompt store.
fn without_reply_examples(prompt: &str) -> String {
    let lines = lines_with_offsets(prompt);
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].1;
        let fenced = is_fence(line);
        let mut next = if fenced { i + 1 } else { i };
        let mut blocks = 0;
        // A fence may hold more than one value; each one goes.
        while let Some(end) = json_block_end(prompt, &lines, next) {
            blocks += 1;
            next = end + 1;
            if !fenced {
                break;
            }
            while next < lines.len() && lines[next].1.trim().is_empty() {
                next += 1;
            }
        }
        if blocks == 0 {
            out.push(line);
            i += 1;
            continue;
        }
        if fenced && next < lines.len() && is_fence_close(lines[next].1) {
            next += 1;
        }
        if let Some(intro) = out.pop() {
            let text = intro.trim_end();
            if text.ends_with(':') {
                let kept = text.rfind(". ").map_or("", |cut| &text[..=cut]);
                if !kept.trim().is_empty() {
                    out.push(kept);
                }
            } else {
                out.push(intro);
            }
        }
        i = next;
    }
    let mut text = String::new();
    let mut blank = false;
    for line in out {
        let is_blank = line.trim().is_empty();
        if !(is_blank && blank) {
            text.push_str(line);
            text.push('\n');
        }
        blank = is_blank;
    }
    text.trim().to_owned()
}

/// Each line of `text` with the byte offset it starts at (line ends removed).
fn lines_with_offsets(text: &str) -> Vec<(usize, &str)> {
    let mut at = 0;
    text.split_inclusive('\n')
        .map(|raw| {
            let start = at;
            at += raw.len();
            (start, raw.trim_end_matches(['\n', '\r']))
        })
        .collect()
}

/// A line that opens or closes a fenced block.
fn is_fence(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("```") || t.starts_with("~~~")
}

/// A line that only closes a fenced block.
fn is_fence_close(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3 && (t.bytes().all(|b| b == b'`') || t.bytes().all(|b| b == b'~'))
}

/// The index of the last line of the JSON object or array starting line `from`, when one does
/// and nothing but whitespace follows it on that line.
fn json_block_end(text: &str, lines: &[(usize, &str)], from: usize) -> Option<usize> {
    let &(start, line) = lines.get(from)?;
    if !line.trim_start().starts_with(['{', '[']) {
        return None;
    }
    let rest = &text[start..];
    let mut values = serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
    values.next()?.ok()?;
    let end = start + values.byte_offset();
    let last = lines.partition_point(|&(at, _)| at < end) - 1;
    let (at, line) = lines[last];
    line[(end - at).min(line.len())..]
        .trim()
        .is_empty()
        .then_some(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::devruns::{coding, debug, stages as devrun, Kind};
    use crate::documents::DocumentTypeKey;
    use crate::ports::{AgentRequest, ImplementPhase, ImplementRequest};
    use crate::requirements::{policy, stages as req};

    /// A pinned prompt-store file, as the host's built-in layer holds it.
    fn pinned(role: &str, action: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tamma-threads/prompts/roles")
            .join(role)
            .join(format!("{action}.md"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// What reaches the model ahead of the contract.
    fn guidance_part(composed: &str) -> &str {
        composed.split("## Tamma step contract").next().unwrap()
    }

    /// The first reply shape left in the guidance a composed prompt places before its
    /// contract: a fence, a reply member, or a line that starts a JSON object or array.
    fn reply_shape_left(composed: &str) -> Option<String> {
        let guidance = guidance_part(composed);
        for mark in ["```", "~~~", "\"filesReviewed\""] {
            if guidance.contains(mark) {
                return Some(mark.into());
            }
        }
        let decision = regex::Regex::new(r#""decision"\s*:"#).unwrap();
        if let Some(m) = decision.find(guidance) {
            return Some(m.as_str().into());
        }
        let lines = lines_with_offsets(guidance);
        (0..lines.len())
            .find(|&i| json_block_end(guidance, &lines, i).is_some())
            .map(|i| lines[i].1.to_owned())
    }

    fn document_step(key: DocumentTypeKey, role_prompt: Option<&str>) -> String {
        let mut request: AgentRequest = serde_json::from_value(json!({
            "op_id": "op", "workflow_id": "wf", "project_id": "p", "issue_id": "i",
            "role": "r", "action": "a", "document_type": key, "brief": "b",
            "inputs": [], "attempt": 0, "round": 0
        }))
        .unwrap();
        request.role_prompt = role_prompt.map(str::to_owned);
        request.render_prompt()
    }

    fn implement_step(phase: ImplementPhase, role_prompt: &str) -> String {
        ImplementRequest {
            stage_id: None,
            approval_policy: Default::default(),
            project_id: "p".into(),
            workflow_id: "wf".into(),
            worktree_path: std::path::PathBuf::new(),
            phase,
            plan: json!({}),
            test_spec: None,
            design_brief: None,
            diagnosis: None,
            attempt: 0,
            role_prompt: Some(role_prompt.into()),
            context: Vec::new(),
            requirements: None,
            checks: None,
            open_review: None,
            env_facts: None,
        }
        .render_prompt()
    }

    fn devrun_step(kind: Kind, stage: &str, role_prompt: &str) -> String {
        devrun::prompt(
            kind,
            stage,
            Some(role_prompt),
            "brief",
            &devrun::PromptInputs::default(),
        )
    }

    fn requirements_step(stage: &str, role_prompt: &str) -> String {
        let inp = req::StageInputs {
            request: "r".into(),
            ..Default::default()
        };
        req::prompt(stage, Some(role_prompt), &inp)
    }

    /// Every prompt Desktop composes, from the stage tables: the document stages (with the
    /// document type the built-in catalog gives each, and the implementation cells through the
    /// implementer, test-first red included), the coding and debug runs' stages (both bug
    /// settings) and the requirements stages. Each is `(role/action, where, composed prompt)`.
    fn composed_cells() -> Vec<(String, String, String)> {
        let mut cells = Vec::new();
        let catalog = crate::engine::catalog();
        for p in STAGE_PROMPTS {
            let text = pinned(p.role, p.action);
            let cell = format!("{}/{}", p.role, p.action);
            if p.stage == "implement" {
                for phase in [ImplementPhase::Green, ImplementPhase::Fix] {
                    cells.push((
                        cell.clone(),
                        format!("implement {phase:?}"),
                        implement_step(phase, &text),
                    ));
                }
                continue;
            }
            if p.stage == "test" {
                cells.push((
                    cell.clone(),
                    "implement Red".into(),
                    implement_step(ImplementPhase::Red, &text),
                ));
            }
            // A stage the built-in catalog does not run (docs, accept) composes as prose.
            let key = catalog
                .iter()
                .flat_map(|d| &d.stages)
                .find_map(|s| match s {
                    crate::engine::StageDef::Lifecycle { spec, .. }
                        if canonical_stage(&spec.stage_id) == Some(p.stage) =>
                    {
                        Some(spec.document_type)
                    }
                    _ => None,
                })
                .unwrap_or(DocumentTypeKey::Prose);
            cells.push((
                cell,
                format!("{} {key:?}", p.stage),
                document_step(key, Some(&text)),
            ));
        }
        let coding_stages = [
            coding::DESIGN,
            coding::RED,
            coding::GREEN,
            coding::RED_REVIEW,
            coding::REFACTOR,
            coding::VERIFY,
            coding::SELF_REVIEW,
        ];
        for bug in [false, true] {
            for stage in coding_stages {
                let (role, action) = coding::stage_prompt(stage, bug).expect(stage);
                cells.push((
                    format!("{role}/{action}"),
                    format!("coding {stage} bug={bug}"),
                    devrun_step(Kind::Coding, stage, &pinned(role, action)),
                ));
            }
        }
        for stage in [
            debug::INTAKE,
            debug::GATHER,
            debug::INSTRUMENT,
            debug::REPRODUCE,
            debug::HYPOTHESIZE,
            debug::EXPERIMENT,
            debug::ROOT_CAUSE,
            debug::ROOT_CAUSE_REVIEW,
            debug::FIX,
            debug::VERIFY,
            debug::REVIEW,
        ] {
            let (role, action) = debug::stage_prompt(stage).expect(stage);
            cells.push((
                format!("{role}/{action}"),
                format!("debug {stage}"),
                devrun_step(Kind::Debug, stage, &pinned(role, action)),
            ));
        }
        for stage in [
            policy::ASSESS,
            policy::ASK,
            policy::INCORPORATE,
            policy::WRITE,
        ] {
            let action = req::prompt_action(stage).expect(stage);
            cells.push((
                format!("{}/{action}", req::PROMPT_ROLE),
                format!("requirements {stage}"),
                requirements_step(stage, &pinned(req::PROMPT_ROLE, action)),
            ));
        }
        cells
    }

    /// No prompt Desktop composes reaches a step's model with a reply shape of its own: no
    /// fence, no `"decision":` or `"filesReviewed"` member and no JSON object or array line
    /// is left in the guidance before any of the 24 cells' contracts.
    #[test]
    fn no_composed_prompt_brings_a_reply_shape_into_a_step() {
        let cells = composed_cells();
        let distinct: std::collections::BTreeSet<&str> =
            cells.iter().map(|(cell, _, _)| cell.as_str()).collect();
        assert_eq!(distinct.len(), 24, "{distinct:?}");
        for (cell, place, composed) in &cells {
            assert!(
                composed.contains("## Tamma step contract"),
                "{cell} at {place}"
            );
            assert_eq!(reply_shape_left(composed), None, "{cell} at {place}");
        }
    }

    /// The field rules after each reply block are kept: the first line after every closing
    /// fence of every composed cell reaches the step.
    #[test]
    fn every_rule_after_a_reply_block_reaches_the_step() {
        let mut checked = 0;
        for (cell, place, composed) in composed_cells() {
            let (role, action) = cell.split_once('/').unwrap();
            let source = pinned(role, action);
            let lines: Vec<&str> = source.lines().collect();
            let mut inside = false;
            for (i, line) in lines.iter().enumerate() {
                if !line.trim_start().starts_with("```") {
                    continue;
                }
                inside = !inside;
                if inside {
                    continue;
                }
                if let Some(after) = lines[i + 1..].iter().find(|l| !l.trim().is_empty()) {
                    assert!(
                        guidance_part(&composed).contains(after.trim()),
                        "{cell} at {place}: {after}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked >= 25, "{checked}");
    }

    /// The reply block in `senior_developer/code-review.md`, however it is fenced, is stripped
    /// with its introducing sentence, and the guidance around it stays.
    #[test]
    fn every_way_of_writing_a_reply_block_is_stripped() {
        let text = pinned("senior_developer", "code-review");
        let open = text.find("```json").unwrap();
        let close = open + text[open..].find("\n```\n").unwrap();
        let body = &text[open + "```json\n".len()..=close];
        let with = |opening: &str, closing: &str| {
            let opening = if opening.is_empty() {
                String::new()
            } else {
                format!("{opening}\n")
            };
            format!(
                "{}{opening}{body}{closing}{}",
                &text[..open],
                &text[close + 5..]
            )
        };
        let variants = [
            ("JSON", with("```JSON", "```\n")),
            ("spaced", with("``` json", "```\n")),
            ("bare", with("```", "```\n")),
            ("tilde", with("~~~json", "~~~\n")),
            ("long", with("````json", "````\n")),
            ("unfenced", with("", "")),
            ("unclosed", with("```json", "")),
        ];
        for (name, prompt) in variants {
            let composed = compose(Some(&prompt), "CONTRACT".into());
            assert_eq!(reply_shape_left(&composed), None, "{name}: {composed}");
            for kept in [
                "Decision: `REQUEST_CHANGES`",
                "When you find nothing, return `\"issues\": []`",
                "[conventions]",
            ] {
                assert!(composed.contains(kept), "{name}: {kept}");
            }
            assert!(!composed.contains("Reply with one JSON object"), "{name}");
        }
        // A sentence before the introducing one, on the same line, is kept.
        let inline = "Write the test and run it. Also write `.tamma/report.json` as JSON:\n```json\n{\"reproduced\": true}\n```\n`reproduced` is a boolean.\n\nIf there is no defect, write no test.";
        assert_eq!(
            without_reply_examples(inline),
            "Write the test and run it.\n`reproduced` is a boolean.\n\nIf there is no defect, write no test."
        );
        // Template placeholders and tags are not JSON and stay.
        let tags = "The story:\n{{story}}\n[subject]\n[ ] a box";
        assert_eq!(without_reply_examples(tags), tags);
    }

    /// A reply block the strip cannot read as JSON is left in place, and the check fails on
    /// it, so a pinned prompt with such a block cannot pass the build unnoticed.
    #[test]
    fn a_reply_block_the_strip_does_not_recognise_fails_the_check() {
        let text = pinned("senior_developer", "code-review");
        for broken in [
            // A trailing comma is not JSON.
            text.replacen("\"issues\": [", "\"issues\": [,", 1),
            // Nor is a comment.
            text.replacen("```json\n{", "```json\n// the shape\n{", 1),
            // Nor YAML.
            format!("{text}\n```yaml\ndecision: APPROVE\n```\n"),
        ] {
            assert_ne!(broken, text);
            let composed = compose(Some(&broken), "CONTRACT".into());
            assert!(reply_shape_left(&composed).is_some(), "{composed}");
        }
    }

    /// The criteria writer is told every member its parser reads, the given-when-then members
    /// included: a criterion without them is dropped.
    #[test]
    fn the_criteria_writer_is_told_every_member_its_parser_reads() {
        let p = requirements_step(
            policy::WRITE,
            &pinned("product_owner", "define-acceptance-criteria"),
        );
        for key in [
            "\"statement\"",
            "\"given\"",
            "\"when\"",
            "\"then\"",
            "\"form\"",
            "\"verifiable\"",
            "\"id\"",
        ] {
            assert!(p.contains(key), "{key}");
        }
    }

    /// Every member each requirements parser reads, from its source, is named (quoted) in that
    /// stage's composed prompt. An alternate spelling the parser also accepts is not asked for.
    #[test]
    fn every_member_a_requirements_parser_reads_is_in_its_prompt() {
        const ALTERNATES: &[(&str, &str)] = &[
            ("reason", "rationale"),
            ("question", "text"),
            ("impact", "severity"),
        ];
        let source = include_str!("requirements/stages.rs");
        let body = |name: &str| {
            let start = source.find(&format!("\nfn {name}(")).expect(name);
            // A top-level function ends at the first closing brace in column 0.
            let end = start + source[start..].find("\n}\n").expect(name);
            &source[start..end]
        };
        let key = regex::Regex::new(r#"\["([A-Za-z]+)"\]"#).unwrap();
        for (stage, readers) in [
            (policy::ASSESS, &["read_assess", "changes_the_work"][..]),
            (policy::ASK, &["read_ask"]),
            (policy::INCORPORATE, &["read_incorporate"]),
            (policy::WRITE, &["read_write"]),
        ] {
            let action = req::prompt_action(stage).unwrap();
            let p = requirements_step(stage, &pinned(req::PROMPT_ROLE, action));
            let contract = p
                .split("## Tamma step contract")
                .skip(1)
                .collect::<String>();
            let mut keys = 0;
            for reader in readers {
                for k in key.captures_iter(body(reader)).map(|c| c[1].to_owned()) {
                    keys += 1;
                    let wanted = ALTERNATES
                        .iter()
                        .find(|(alt, _)| *alt == k)
                        .map_or(k.as_str(), |(_, primary)| primary);
                    assert!(contract.contains(&format!("\"{wanted}\"")), "{stage}: {k}");
                }
            }
            assert!(keys > 0, "{stage}");
        }
    }

    /// plan-implementation's stop rule (a single task with id BLOCKED) stays, and the design
    /// step's contract says it is a blocked status.
    #[test]
    fn a_planning_stop_in_the_guidance_is_a_blocked_status() {
        let p = devrun_step(
            Kind::Coding,
            coding::DESIGN,
            &pinned("developer", "plan-implementation"),
        );
        assert!(guidance_part(&p).contains("`\"id\": \"BLOCKED\"`"));
        let contract = p.split("## Tamma step contract").nth(1).unwrap();
        assert!(
            contract.contains("`\"id\": \"BLOCKED\"`")
                && contract.contains("\"status\": \"blocked\""),
            "{contract}"
        );
    }

    /// A review that finds nothing still says what it checked: code-review's, self-review's and
    /// plan-review's rule stays, and each contract says where that goes.
    #[test]
    fn a_review_that_finds_nothing_says_what_it_checked() {
        let review = document_step(
            DocumentTypeKey::Review,
            Some(&pinned("senior_developer", "code-review")),
        );
        assert!(guidance_part(&review).contains("When you find nothing, return `\"issues\": []` and say in `summary.text` what you checked."));
        assert!(review
            .contains("When you find nothing, issues is [] and summary says what you checked."));
        assert!(review.contains("`summary.text` → `summary`"));
        // The mapping is the guidance's: a review without that guidance is not given it.
        assert!(!document_step(DocumentTypeKey::Review, None).contains("map them onto this body"));
        for (kind, stage, role, action, rule) in [
            (
                Kind::Debug,
                debug::ROOT_CAUSE_REVIEW,
                "senior_developer",
                "plan-review",
                "When you find nothing, return `\"issues\": []` with `approve`.",
            ),
            (
                Kind::Debug,
                debug::REVIEW,
                "senior_developer",
                "code-review",
                "When you find nothing, return `\"issues\": []`",
            ),
            (
                Kind::Coding,
                coding::RED_REVIEW,
                "senior_developer",
                "code-review",
                "When you find nothing, return `\"issues\": []`",
            ),
            (
                Kind::Coding,
                coding::SELF_REVIEW,
                "developer",
                "self-review",
                "When you find nothing, return `\"issues\": []`.",
            ),
        ] {
            let p = devrun_step(kind, stage, &pinned(role, action));
            assert!(guidance_part(&p).contains(rule), "{stage}");
            assert!(p.contains("When you find nothing, `review_approved` is true and `document` says what you checked"), "{stage}");
            assert!(p.contains("`request-changes`, `needs-discussion`, `REQUEST_CHANGES` or any other is false"), "{stage}");
        }
    }

    /// The meanings of a planned task's `kind` and of triage's `split` stay, and the plan and
    /// triage contracts say where each lands.
    #[test]
    fn task_kinds_and_split_keep_their_meaning() {
        let plan = document_step(
            DocumentTypeKey::Plan,
            Some(&pinned("architect", "plan-system-design")),
        );
        assert!(guidance_part(&plan).contains("`investigation`: a research spike"));
        assert!(plan.contains("its `kind` (code, test, docs, infra, design, investigation, chore) has no member here but still decides the work"));
        let triage = document_step(
            DocumentTypeKey::TriageDecision,
            Some(&pinned("product_owner", "triage-intake")),
        );
        assert!(guidance_part(&triage)
            .contains("`split` is `true` only when the work has two or more parts"));
        assert!(triage.contains("when the work should be split, say so there and why"));
        let spec = document_step(
            DocumentTypeKey::TestSpec,
            Some(&pinned("tester", "write-tests")),
        );
        assert!(spec.contains("`testCases` → `cases`"));
        let red = implement_step(ImplementPhase::Red, &pinned("tester", "write-tests"));
        assert!(red.contains("write each test into the project's test files instead"));
        let red_run = devrun_step(Kind::Coding, coding::RED, &pinned("tester", "write-tests"));
        assert!(red_run.contains("into the project's test files, not into this object"));
        let gather = devrun_step(
            Kind::Debug,
            debug::GATHER,
            &pinned("devops", "collect-telemetry"),
        );
        assert!(guidance_part(&gather)
            .contains("`telemetry` is `available`, `missing` or `unredacted`."));
        assert!(gather.contains("this object's `evidence` is only \"enough\" or \"thin\""));
    }

    /// Every acceptance criterion carries `"verifiable": true`: the guidance's rule stays and
    /// the writer's contract asks for it.
    #[test]
    fn every_criterion_is_stated_verifiable() {
        let p = requirements_step(
            policy::WRITE,
            &pinned("product_owner", "define-acceptance-criteria"),
        );
        assert!(guidance_part(&p).contains("Every criterion carries `\"verifiable\": true`."));
        let contract = p
            .split("## Tamma step contract")
            .skip(1)
            .collect::<String>();
        assert!(contract.contains("and \"verifiable\": true"), "{contract}");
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
