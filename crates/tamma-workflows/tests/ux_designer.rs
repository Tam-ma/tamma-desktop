#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{git, pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::documents::{examples, DocumentTypeKey as K};
use tamma_workflows::Workflows;

fn design_brief() -> Value {
    let states = || {
        json!({
            "empty": {"description": "Show the saved-preferences explanation and one clear action."},
            "loading": {"description": "Keep the layout stable with labelled loading rows."},
            "error": {"description": "Show an inline error and a keyboard-focusable retry action."},
            "longContent": {"description": "Wrap labels and keep actions reachable without horizontal scrolling."},
            "rtl": {"description": "Mirror the layout while preserving the reading and focus order."}
        })
    };
    json!({
        "screens": [{
            "id": "settings",
            "name": "Preferences",
            "purpose": "Review and save project preferences.",
            "layout": "A single settings column with section headings and a sticky save row.",
            "components": ["FixtureButton"],
            "copy": "Preferences, Save changes, Changes saved, Try again.",
            "states": states(),
            "accessibility": "The heading receives focus on entry; every control has a visible focus indicator."
        }],
        "flows": [{
            "id": "save",
            "name": "Save preferences",
            "steps": [{"screenId": "settings", "action": "Change a preference and activate Save changes."}]
        }],
        "designSystem": {
            "summary": "Reuse the fixture accent and the existing compact button treatment.",
            "sourceFiles": ["src/theme.css", "src/FixtureButton.svelte"],
            "tokens": [{"name": "--fixture-accent", "value": "#315b7d"}],
            "components": ["FixtureButton"]
        },
        "accessibility": {
            "contrast": "Text and controls meet WCAG AA contrast in every state.",
            "focusOrder": "Focus follows the heading, fields, save action, then status message.",
            "keyboard": "Tab and Shift+Tab traverse controls; Enter and Space activate buttons."
        },
        "responsive": {
            "breakpoints": [{
                "name": "compact",
                "range": "below 720px",
                "layout": "Use one column and full-width actions without truncating copy."
            }]
        },
        "avoid": [
            "Do not introduce purple gradients.",
            "Do not use emoji as interface icons.",
            "Do not add a centred marketing hero."
        ],
        "checkableItems": [
            {"id": "check-token", "section": "design_system", "expectation": "The accent resolves to the fixture token value #315b7d."},
            {"id": "check-layout", "section": "layout", "screenId": "settings", "expectation": "The settings column and sticky save row match the brief."},
            {"id": "check-empty", "section": "empty", "screenId": "settings", "expectation": "The empty explanation and action are visible."},
            {"id": "check-loading", "section": "loading", "screenId": "settings", "expectation": "Loading rows preserve the layout."},
            {"id": "check-error", "section": "error", "screenId": "settings", "expectation": "The inline error exposes a focusable retry action."},
            {"id": "check-long", "section": "long_content", "screenId": "settings", "expectation": "Long copy wraps without horizontal scrolling."},
            {"id": "check-rtl", "section": "rtl", "screenId": "settings", "expectation": "RTL mirrors layout without reversing focus order."},
            {"id": "check-copy", "section": "copy", "screenId": "settings", "expectation": "The specified labels and feedback copy appear verbatim."},
            {"id": "check-a11y", "section": "accessibility", "screenId": "settings", "expectation": "AA contrast, focus order and keyboard activation are observable."},
            {"id": "check-responsive", "section": "responsive", "screenId": "settings", "expectation": "Below 720px the compact layout uses full-width actions."}
        ]
    })
}

fn fixture_project(repo: &std::path::Path) {
    std::fs::create_dir(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"dependencies":{"svelte":"^5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(repo.join("index.html"), "<main>Fixture</main>\n").unwrap();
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
    git(repo, &["add", "-A"]);
    git(
        repo,
        &["commit", "-q", "--no-verify", "-m", "fixture design system"],
    );
}

fn start(wf: &Workflows, repo: &std::path::Path, brief: &str) -> Value {
    wf.workflow_start(
        json!({
            "definition_id": "adl.issue-to-pr",
            "issue_id": "ISSUE-UX-1",
            "project_id": "proj",
            "repo_path": repo,
            "test_command": ["true"],
            "brief": brief,
        }),
        "local:test",
    )
    .unwrap()
}

fn assert_design_order(run: &Value) {
    let ids: Vec<&str> = run["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["stage_id"].as_str().unwrap())
        .collect();
    let plan = ids.iter().position(|id| *id == "plan").unwrap();
    let design = ids.iter().position(|id| *id == "ux_design").unwrap();
    let tests = ids.iter().position(|id| *id == "test_spec").unwrap();
    let implement = ids.iter().position(|id| *id == "implement").unwrap();
    assert_eq!((design, tests, implement), (plan + 1, plan + 2, plan + 3));
}

#[test]
fn ui_work_produces_grounded_artifact_for_tester_and_developer() {
    let (h, repo) = Harness::new().with_git();
    fixture_project(&repo);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let brief = design_brief();
    h.agent.push_body(K::UxSpec, brief.clone());

    let run = start(&wf, &repo, "Design a settings screen");
    assert_eq!(run["status"], "waiting", "{run}");
    assert_design_order(&run);
    let approval = pending_task(&wf, run["workflow_id"].as_str().unwrap());
    assert_eq!(approval["action_key"], "agent-action:design-ux");
    assert!(h.implementer.calls().is_empty(), "design precedes code");
    assert!(h
        .agent
        .calls()
        .iter()
        .all(|call| call.document_type != K::UxSpec));

    let finished = respond(&wf, &approval, "accept", json!({}));
    assert_eq!(finished["workflow"]["status"], "completed", "{finished}");
    let run = status(&wf, run["workflow_id"].as_str().unwrap());
    let artifact = &run["outputs"]["ux_design"];
    assert_eq!(artifact["brief"], brief);
    assert_eq!(artifact["checkable_items"], brief["checkableItems"]);
    assert_eq!(
        artifact["brief"]["designSystem"]["tokens"][0]["name"],
        "--fixture-accent"
    );
    assert_eq!(artifact["artifact_id"], run["accepted"]["ux_design"]);

    let design_doc = wf
        .document_get(json!({"document_id": run["accepted"]["ux_design"]}))
        .unwrap();
    assert_eq!(design_doc["envelope"]["producer"]["role"], "ux_designer");
    let calls = h.agent.calls();
    let design = calls
        .iter()
        .find(|call| call.document_type == K::UxSpec)
        .unwrap();
    assert_eq!(design.role, "ux_designer");
    assert!(design.brief.contains("CSS variables"));
    assert!(design.brief.contains("contrast AA"));
    assert!(design.brief.contains("purple gradients"));
    assert!(design.brief.contains("checkableItems"));
    assert_eq!(design.cwd.as_deref(), Some(repo.as_path()));

    let tester = calls
        .iter()
        .find(|call| call.document_type == K::TestSpec)
        .unwrap();
    assert!(tester
        .inputs
        .iter()
        .any(|input| { input.document_type == K::UxSpec && input.body == brief }));
    let implementations = h.implementer.calls();
    assert!(!implementations.is_empty());
    for call in implementations {
        assert_eq!(call.design_brief.as_ref(), Some(&brief));
        let prompt = call.render_prompt();
        assert!(prompt.contains("Design brief (required):"));
        assert!(prompt.contains("--fixture-accent"));
    }
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    assert!(h
        .events_of("SUBTHREAD.SPAWN.RECORDED")
        .iter()
        .any(|event| event["agent"] == "ux_designer"));
}

#[test]
fn non_ui_work_does_not_get_a_design_step() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let run = start(&wf, &repo, "Fix database pagination");
    assert_eq!(run["status"], "completed", "{run}");
    assert!(!run["stages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|stage| stage["stage_id"] == "ux_design"));
    assert!(h
        .agent
        .calls()
        .iter()
        .all(|call| call.document_type != K::UxSpec));
    assert!(h
        .implementer
        .calls()
        .iter()
        .all(|call| call.design_brief.is_none()));
}

#[test]
fn frontend_files_in_the_accepted_plan_insert_the_step() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent.push_body(
        K::Plan,
        json!({
            "summary": "Update the preferences view.",
            "tasks": [{
                "id": "task-view",
                "title": "Update preferences view",
                "files": ["src/Preferences.svelte"],
                "testIntent": "Check the rendered states.",
                "dependsOn": []
            }]
        }),
    );
    let run = start(&wf, &repo, "Implement the planned storage changes");
    assert_eq!(run["status"], "waiting", "{run}");
    assert_design_order(&run);
    assert_eq!(
        pending_task(&wf, run["workflow_id"].as_str().unwrap())["action_key"],
        "agent-action:design-ux"
    );
    assert!(h.implementer.calls().is_empty());
}

#[test]
fn a_ui_only_project_gets_the_step_without_ui_wording() {
    let (h, repo) = Harness::new().with_git();
    fixture_project(&repo);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let run = start(&wf, &repo, "Remember my preferences");
    assert_eq!(run["status"], "waiting", "{run}");
    assert_design_order(&run);
}

#[test]
fn incomplete_brief_retries_once_then_fails_clearly() {
    let (h, repo) = Harness::new().with_git();
    fixture_project(&repo);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let incomplete = examples::valid_example(K::UxSpec);
    h.agent.push_body(K::UxSpec, incomplete.clone());
    h.agent.push_body(K::UxSpec, incomplete);
    let run = start(&wf, &repo, "Design a settings page");
    let approval = pending_task(&wf, run["workflow_id"].as_str().unwrap());
    let finished = respond(&wf, &approval, "accept", json!({}));
    assert_eq!(finished["workflow"]["status"], "failed", "{finished}");
    let run = status(&wf, run["workflow_id"].as_str().unwrap());
    assert_eq!(
        run["escalation"]["code"], "UX_DESIGN.BRIEF_INVALID",
        "{run}"
    );
    assert!(run["escalation"]["message"]
        .as_str()
        .unwrap()
        .contains("after one retry"));
    let calls: Vec<_> = h
        .agent
        .calls()
        .into_iter()
        .filter(|call| call.document_type == K::UxSpec)
        .collect();
    assert_eq!(calls.len(), 2);
    assert!(calls[1]
        .violations
        .iter()
        .any(|violation| violation.code == "UX_DESIGN.SECTION_MISSING"));
    assert!(h.implementer.calls().is_empty());
}

#[test]
fn one_valid_repair_can_complete_the_design_step() {
    let (h, repo) = Harness::new().with_git();
    fixture_project(&repo);
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.agent
        .push_body(K::UxSpec, examples::valid_example(K::UxSpec));
    h.agent.push_body(K::UxSpec, design_brief());
    let run = start(&wf, &repo, "Design a settings page");
    let approval = pending_task(&wf, run["workflow_id"].as_str().unwrap());
    let finished = respond(&wf, &approval, "accept", json!({}));
    assert_eq!(finished["workflow"]["status"], "completed", "{finished}");
    assert_eq!(
        h.agent
            .calls()
            .iter()
            .filter(|call| call.document_type == K::UxSpec)
            .count(),
        2
    );
}
