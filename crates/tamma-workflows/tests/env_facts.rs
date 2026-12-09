//! Integration tests verifying that matrix-driven environment facts are injected into
//! tool-capable workflow, implement, and devrun agent prompts accurately (matching each
//! turn's finalized `ReadPolicy`), without prescribing tools, leaking host paths, leaking
//! into flow step definitions, or leaking into tool-less review-settlement prompts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::Harness;
use serde_json::json;
use tamma_workflows::devruns::stages::ScriptedDevAgent;
use tamma_workflows::devruns::{coding, debug, DevStart, Kind};
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::{ChatReply, ImplementPhase, Scripted};

const FORBIDDEN_TOOL_PHRASES: &[&str] = &[
    "use Edit",
    "use Write",
    "use Read",
    "use Bash",
    "don't use",
    "do not use",
    "avoid using",
    "prefer ",
    "instead of",
    "git commit",
    "git push",
];

fn extract_env_block(prompt: &str) -> &str {
    let start = prompt
        .find("Environment (dial ")
        .unwrap_or_else(|| panic!("missing environment facts note in prompt:\n{prompt}"));
    // The note is a compact contiguous block of 3-4 lines ending before a blank line or
    // the next prompt section.
    let rest = &prompt[start..];
    let mut end = 0;
    for (idx, line) in rest.split_inclusive('\n').enumerate() {
        if idx == 0 || line.starts_with("- ") {
            end += line.len();
        } else {
            break;
        }
    }
    rest[..end].trim_end()
}

fn assert_clean_env_block(block: &str, host_base: &std::path::Path) {
    assert!(
        block.lines().count() <= 4,
        "env note should stay compact (<= 4 lines):\n{block}"
    );
    assert!(
        block.len() <= 500,
        "env note should stay short (<= 500 bytes, got {}):\n{block}",
        block.len()
    );
    for phrase in FORBIDDEN_TOOL_PHRASES {
        assert!(
            !block.contains(phrase),
            "env note must not prescribe tools or engine git ops (`{phrase}`):\n{block}"
        );
    }
    let host_str = host_base.display().to_string();
    assert!(
        !block.contains(&host_str),
        "env note must not leak host path `{host_str}`:\n{block}"
    );
    for sensitive in ["/Users/", "/home/", "/tmp/", "C:\\", "~/"] {
        assert!(
            !block.contains(sensitive),
            "env note must not leak host path prefix `{sensitive}`:\n{block}"
        );
    }
}

#[test]
fn workflow_and_implement_turns_receive_matrix_env_facts_for_effective_dial() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[(
            "tests/greeting.rs",
            "#[test] fn greets() { assert_eq!(greet(), \"hi\"); }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    h.runner.outcomes(&[false, true]);
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-42",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["cargo", "test"],
                "title": "Add greeting"
            }),
            "local:test",
        )
        .unwrap();
    let _id = s["workflow_id"].as_str().unwrap();

    // Workflow stages (e.g. plan, test_spec, review) are read-only turns at dial 75.
    let stage_calls = h.agent.calls();
    assert!(!stage_calls.is_empty());
    let plan_call = stage_calls
        .iter()
        .find(|c| c.document_type == K::Plan)
        .expect("plan turn");
    // Env facts are attached via `AgentRequest.env_facts`, NOT stuffed into `brief`.
    assert!(!plan_call.brief.contains("Environment (dial "));
    let plan_prompt = plan_call.render_prompt();
    let plan_env = extract_env_block(&plan_prompt);
    assert_clean_env_block(plan_env, &h.base);
    assert!(
        plan_env.contains("Environment (dial 75, no verified OS sandbox, read-only turn):"),
        "{plan_env}"
    );
    let (plan_auto, plan_asks) = plan_env.split_once("- Asks the person:").unwrap();
    assert!(plan_auto.contains("reading files in the run folder"));
    assert!(plan_auto.contains("running the confirmed project checks"));
    assert!(plan_asks.contains("editing files in the run folder"));
    assert!(plan_asks.contains("inline interpreter scripts"));

    // Built-in implement turns are read-write turns at dial 75 without verified OS sandbox.
    let impl_calls = h.implementer.calls();
    assert!(!impl_calls.is_empty());
    for call in &impl_calls {
        let prompt = call.render_prompt();
        let env_block = extract_env_block(&prompt);
        assert_clean_env_block(env_block, &h.base);
        assert!(
            env_block.contains("Environment (dial 75, no verified OS sandbox):"),
            "{env_block}"
        );
        let (auto, asks) = env_block.split_once("- Asks the person:").unwrap();
        assert!(auto.contains("reading files in the run folder"));
        assert!(auto.contains("editing files in the run folder"));
        assert!(auto.contains("running the confirmed project checks"));
        assert!(asks.contains("inline interpreter scripts"));
        assert!(asks.contains("unconfirmed commands"));
        assert!(asks.contains("reads outside the run folder"));
        assert!(asks.contains("writes outside the run folder"));
    }
}

#[test]
fn devrun_turns_receive_matrix_env_facts_outside_flow_step_definitions() {
    // Flow step definitions themselves must NEVER embed environment facts.
    let coding_brief = coding::State::initial(&[], 60).brief();
    assert!(!coding_brief.contains("Environment (dial"));
    let debug_brief = debug::State::initial(60).brief();
    assert!(!debug_brief.contains("Environment (dial"));

    let (mut h, repo) = Harness::new().with_git();
    let dev_agent = ScriptedDevAgent::new();
    h.dev_agent = Some(Arc::clone(&dev_agent));
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();

    // Design (read-only) -> Red (read-write) -> stop after Red via scripted failure so we
    // can inspect both turns cleanly.
    let design_checks: Vec<_> = coding::required_checks(coding::DESIGN)
        .iter()
        .map(|id| json!({"id": id, "status": "done", "evidence": "checked"}))
        .collect();
    dev_agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design plan", "checks": design_checks}),
    );
    dev_agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "failed", "document": "Red report", "fail_reason": "assertion", "checks": []}),
        &[],
    );
    dev_agent.fail(
        Kind::Coding,
        coding::RED,
        tamma_workflows::ports::PortError::retryable("pause after red"),
    );

    let run_id = wf
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj".into(),
            thread_id: None,
            work_workflow_id: "wf-env-facts".into(),
            work_stage: "implement".into(),
            parent_run_id: None,
            worktree: repo.clone(),
            request: "Implement currency formatting".into(),
            labels: Vec::new(),
            origin: "local".into(),
            request_id: None,
            test_command: Some(vec!["cargo".into(), "test".into()]),
            lint_command: None,
            base_oid: None,
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();
    let _ = wf.drive(&run_id);

    let calls = dev_agent.calls();
    assert!(
        calls.len() >= 2,
        "expected design and red turns, got {}",
        calls.len()
    );

    let design = calls
        .iter()
        .find(|t| t.stage == coding::DESIGN)
        .expect("design turn");
    let design_env = extract_env_block(&design.prompt);
    assert_clean_env_block(design_env, &h.base);
    assert!(
        design_env.contains("Environment (dial 75, no verified OS sandbox, read-only turn):"),
        "{design_env}"
    );
    let (_, design_asks) = design_env.split_once("- Asks the person:").unwrap();
    assert!(design_asks.contains("editing files in the run folder"));

    let red = calls
        .iter()
        .find(|t| t.stage == coding::RED)
        .expect("red turn");
    let red_env = extract_env_block(&red.prompt);
    assert_clean_env_block(red_env, &h.base);
    assert!(
        red_env.contains("Environment (dial 75, no verified OS sandbox):"),
        "{red_env}"
    );
    let (red_auto, red_asks) = red_env.split_once("- Asks the person:").unwrap();
    assert!(red_auto.contains("reading files in the run folder"));
    assert!(red_auto.contains("editing files in the run folder"));
    // Standalone devrun without a linked work run has no confirmed commands or declared checks.
    assert!(!red_env.contains("running the confirmed project checks"));
    assert!(red_asks.contains("inline interpreter scripts"));
    assert!(red_asks.contains("unconfirmed commands"));
    assert!(red_asks.contains("reads outside the run folder"));
    assert!(red_asks.contains("writes outside the run folder"));
}

#[test]
fn ux_design_turn_does_not_advertise_automatic_project_checks() {
    let (h, repo) = Harness::new().with_git();
    // Make it a UI project so `adl.issue-to-pr` schedules the `ux_design` stage.
    std::fs::write(
        repo.join("package.json"),
        r#"{"name":"ui-app","dependencies":{"react":"19.0.0"},"scripts":{"test":"echo ok"}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/App.tsx"),
        "export function App() { return <button>Save</button>; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/theme.css"),
        ":root { --fixture-accent: #315b7d; }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/FixtureButton.svelte"),
        "<button class=\"fixture-button\"><slot /></button>\n",
    )
    .unwrap();
    common::git(&repo, &["add", "-A"]);
    common::git(&repo, &["commit", "-q", "--no-verify", "-m", "add ui"]);

    let wf = h.open();
    h.agent.push_body(K::UxSpec, common::design_brief());
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    let _ = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "issue_id": "ISSUE-UI",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "test_command": ["npm", "test"],
                "title": "Redesign settings dialog UI"
            }),
            "local:test",
        )
        .unwrap();

    let ux_call = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::UxSpec)
        .expect("ux_design turn");
    assert!(!ux_call.approval_policy.declared_checks);
    assert!(ux_call.approval_policy.commands.is_empty());
    assert!(!ux_call.approval_policy.worktree_edits);

    let prompt = ux_call.render_prompt();
    let env_block = extract_env_block(&prompt);
    assert_clean_env_block(env_block, &h.base);
    let (auto, asks) = env_block.split_once("- Asks the person:").unwrap();
    assert!(
        !auto.contains("running the confirmed project checks")
            && !env_block.contains("running the confirmed project checks"),
        "UX design cleared checks/commands and must not advertise confirmed checks:\n{env_block}"
    );
    assert!(asks.contains("editing files in the run folder"));
}

#[test]
fn review_settlement_prompts_do_not_receive_environment_facts() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    // Script 3 review rounds with a major maintainability issue so the plan review hits
    // its round cap and triggers settlement turns over `h.chat`.
    let major = json!({
        "id": "M-1",
        "severity": "major",
        "category": "maintainability",
        "description": "Tighten structure across modules.",
        "proposedAction": "Split module responsibilities."
    });
    for _ in 0..3 {
        h.agent.push(
            K::Review,
            Scripted::Review {
                verdict: "request_changes".into(),
                issues: vec![major.clone()],
            },
        );
    }
    for _ in 0..4 {
        h.chat.push(ChatReply {
            text: json!({
                "vote": "person",
                "decision": "person",
                "reason": "Let the person decide."
            })
            .to_string(),
            tool_calls: Vec::new(),
            provider_instance_id: Some("scripted-chat".into()),
            output_tokens: 0,
            models: tamma_workflows::ports::TurnModels::new(None, Some("test-model"), None),
        });
    }

    let _ = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-SETTLE",
                "project_id": "proj",
                "input": {"original_request": "Add rate limiting."}
            }),
            "local:test",
        )
        .unwrap();

    let chat_calls = h.chat.calls();
    assert!(
        !chat_calls.is_empty(),
        "expected at least one settlement chat turn"
    );
    for call in &chat_calls {
        assert!(
            !call.prompt.contains("Environment (dial "),
            "settlement turn has no tools and must not receive environment facts:\n{}",
            call.prompt
        );
    }
}

#[test]
fn no_checkout_workflow_turn_does_not_advertise_automatic_reads() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    let _ = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISSUE-NO-CHECKOUT",
                "project_id": "proj",
                "input": {"original_request": "Design an API without a checkout."}
            }),
            "local:test",
        )
        .unwrap();

    let plan_call = h
        .agent
        .calls()
        .into_iter()
        .find(|c| c.document_type == K::Plan)
        .expect("plan turn");
    assert!(plan_call.cwd.is_none());
    let prompt = plan_call.render_prompt();
    let env_block = extract_env_block(&prompt);
    assert_clean_env_block(env_block, &h.base);
    assert!(
        env_block.contains("Environment (dial 90, no verified OS sandbox, no checkout):"),
        "{env_block}"
    );
    assert!(
        env_block.contains("- Runs automatically: none."),
        "no-checkout turn must not advertise automatic repo reads:\n{env_block}"
    );
    assert!(!env_block.contains("confirmed project checks"));
}
