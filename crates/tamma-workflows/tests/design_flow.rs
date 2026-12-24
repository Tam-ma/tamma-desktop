//! The design flow (`adl.design`): research → reviewed system design → reviewed measurable
//! NFRs → (the interface design, when the epic touches the interface) → reviewed component
//! designs → their files, committed in the run's worktree → governed push / PR / merge.
//!
//! It reads the epic and stories an earlier spec run (`adl.spec`) accepted for the same issue.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::{design_brief, git, status, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::AgentRequest;
use tamma_workflows::{WorkflowEvent, Workflows};

fn open(h: &Harness) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMergeForge);
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    // Dial 100: every document, push, PR and merge is automated.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    wf
}

fn start(
    wf: &Workflows,
    repo: &std::path::Path,
    definition: &str,
    dry_run: bool,
) -> tamma_workflows::Result<Value> {
    wf.workflow_start(
        json!({
            "definition_id": definition,
            "issue_id": "ISSUE-7",
            "project_id": "proj",
            "repo_path": repo.to_string_lossy(),
            "title": "Invoice export",
            "brief": "Admins export the invoices of a date range as CSV.",
            "dry_run": dry_run,
        }),
        "local:test",
    )
}

/// Runs the spec flow for the issue with `epic` and returns its accepted epic and stories ids.
fn spec(h: &Harness, wf: &Workflows, repo: &std::path::Path, epic: Value) -> (String, String) {
    h.agent.push_body(K::Epic, epic);
    let s = start(wf, repo, "adl.spec", false).unwrap();
    let run = status(wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(run["status"], "completed", "{run}");
    let id = |k: &str| run["accepted"][k].as_str().unwrap().to_owned();
    (id("epic"), id("stories"))
}

/// The document kinds the agent was asked to write, in order (reviews and repeats left out).
fn order(calls: &[AgentRequest]) -> Vec<K> {
    calls
        .iter()
        .map(|c| c.document_type)
        .filter(|k| *k != K::Review)
        .fold(Vec::new(), |mut acc, k| {
            if acc.last() != Some(&k) {
                acc.push(k);
            }
            acc
        })
}

fn input_kinds(calls: &[AgentRequest], kind: K) -> Vec<K> {
    calls
        .iter()
        .find(|c| c.document_type == kind)
        .unwrap_or_else(|| panic!("no {kind} turn"))
        .inputs
        .iter()
        .map(|i| i.document_type)
        .collect()
}

fn written(run: &Value) -> Vec<String> {
    run["outputs"]["design_docs"]["files"]
        .as_array()
        .unwrap_or_else(|| panic!("{run}"))
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn planned(s: &Value) -> Vec<String> {
    s["outputs"]["planned"]
        .as_array()
        .unwrap_or_else(|| panic!("{s}"))
        .iter()
        .map(|p| p["stage_id"].as_str().unwrap().to_owned())
        .collect()
}

const DIR: &str = "docs/design/invoice-export";

#[test]
fn a_design_run_lists_its_stages_and_needs_an_accepted_spec() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let s = start(&wf, &repo, "adl.design", true).unwrap();
    assert_eq!(s["status"], "dry_run_completed", "{s}");
    assert_eq!(
        planned(&s),
        [
            "research",
            "system_design",
            "nfr",
            "components",
            "design_docs",
            "push",
            "pr",
            "merge"
        ]
    );
    assert!(h.agent.calls().is_empty());

    // A real run reads the epic and stories accepted for the issue: there are none yet.
    let err = start(&wf, &repo, "adl.design", false).unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some("WORKFLOW.START.INPUTS_MISSING"),
        "{err}"
    );
    assert!(h.agent.calls().is_empty(), "nothing ran");
}

#[test]
fn the_design_flow_reads_the_spec_and_lands_the_design_files() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h);
    let mut epic = valid_example(K::Epic);
    epic["touchesUi"] = json!(false);
    let (epic_id, stories_id) = spec(&h, &wf, &repo, epic);
    let before = h.agent.calls().len();

    // The first components draft leaves story S2 to no component: it is sent back for repair.
    let mut bad = valid_example(K::Components);
    bad["components"][1]["storyIds"] = json!([]);
    h.agent.push_body(K::Components, bad);
    let s = start(&wf, &repo, "adl.design", false).unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let run = status(&wf, &id);
    assert_eq!(run["status"], "completed", "{run}");
    let calls = h.agent.calls()[before..].to_vec();

    // Stage order, roles and reviews.
    assert_eq!(
        order(&calls),
        [K::Findings, K::Design, K::Nfr, K::Components],
        "{run}"
    );
    for kind in [K::Design, K::Nfr, K::Components] {
        let call = calls.iter().find(|c| c.document_type == kind).unwrap();
        assert_eq!(call.role, "architect", "{kind}");
    }
    let reviewed: Vec<K> = calls
        .iter()
        .filter(|c| c.document_type == K::Review)
        .filter_map(|c| c.inputs.first().map(|i| i.document_type))
        .collect();
    for kind in [K::Design, K::Nfr, K::Components] {
        assert!(reviewed.contains(&kind), "{kind} reviewed: {reviewed:?}");
    }

    // Chaining: the spec run's accepted epic and stories are this run's inputs.
    let carried = h.events_of("WORKFLOW.INPUTS.CARRIED");
    assert_eq!(carried.len(), 1, "{carried:?}");
    assert_eq!(carried[0]["stages"]["epic"], json!(epic_id));
    assert_eq!(carried[0]["stages"]["stories"], json!(stories_id));
    let research = input_kinds(&calls, K::Findings);
    assert!(
        research.contains(&K::Epic) && research.contains(&K::Stories),
        "{research:?}"
    );
    let system = input_kinds(&calls, K::Design);
    for k in [K::Findings, K::Epic, K::Stories] {
        assert!(system.contains(&k), "system design reads {k}: {system:?}");
    }
    let nfr = input_kinds(&calls, K::Nfr);
    for k in [K::Epic, K::Stories, K::Design] {
        assert!(nfr.contains(&k), "NFRs read {k}: {nfr:?}");
    }
    let components = input_kinds(&calls, K::Components);
    for k in [K::Stories, K::Design, K::Nfr] {
        assert!(
            components.contains(&k),
            "components read {k}: {components:?}"
        );
    }
    let stories_input = calls
        .iter()
        .find(|c| c.document_type == K::Design)
        .unwrap()
        .inputs
        .iter()
        .find(|i| i.document_type == K::Stories)
        .unwrap()
        .document_id
        .clone();
    assert_eq!(stories_input, stories_id);

    // The draft that left a story uncovered came back with its violation.
    let repair = calls
        .iter()
        .filter(|c| c.document_type == K::Components)
        .nth(1)
        .expect("a repair turn");
    assert!(
        repair
            .violations
            .iter()
            .any(|v| v.code == "COMPONENTS.STORY_UNCOVERED"),
        "{:?}",
        repair.violations
    );

    // The files: written, committed and merged into main.
    let files = [
        format!("{DIR}/system-design.md"),
        format!("{DIR}/nfr.md"),
        format!("{DIR}/components/invoice-exporter.md"),
        format!("{DIR}/components/export-guard.md"),
    ];
    assert_eq!(written(&run), files);
    let merged = git(&repo, &["show", "--name-only", "--format=%s", "HEAD"]);
    assert!(
        merged.starts_with("docs: design for Invoice export"),
        "{merged}"
    );
    for file in &files {
        assert!(merged.contains(file.as_str()), "{file} in {merged}");
        assert!(repo.join(file).is_file(), "{file} on main");
    }
    let nfr_md = std::fs::read_to_string(repo.join(&files[1])).unwrap();
    assert!(nfr_md.contains("| NFR-1 |"), "{nfr_md}");
    assert!(nfr_md.contains("<= 5 s"), "measurable target: {nfr_md}");
    let exporter = std::fs::read_to_string(repo.join(&files[2])).unwrap();
    for part in [
        "## Responsibility",
        "## Interfaces",
        "## Data",
        "## Dependencies",
        "[Export guard](export-guard.md)",
        "../nfr.md#nfr-1",
        "../../../stories/invoice-export-1-export-csv.md",
    ] {
        assert!(exporter.contains(part), "{part} in {exporter}");
    }
    assert!(h
        .event_types()
        .contains(&"WORKFLOW.DESIGN_DOCS.WRITTEN".to_owned()));
}

fn interface_project(repo: &std::path::Path) {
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
    git(repo, &["commit", "-q", "--no-verify", "-m", "fixture ui"]);
}

#[test]
fn an_epic_that_touches_the_interface_adds_the_interface_design_before_the_components() {
    let (h, repo) = Harness::new().with_git();
    interface_project(&repo);
    let wf = open(&h);
    let epic = valid_example(K::Epic);
    assert_eq!(epic["touchesUi"], true);
    spec(&h, &wf, &repo, epic);

    // The dry run already shows the extra step.
    let dry = start(&wf, &repo, "adl.design", true).unwrap();
    assert_eq!(
        planned(&dry),
        [
            "research",
            "system_design",
            "nfr",
            "ux_design",
            "components",
            "design_docs",
            "push",
            "pr",
            "merge"
        ]
    );

    let before = h.agent.calls().len();
    h.agent.push_body(K::UxSpec, design_brief());
    let s = start(&wf, &repo, "adl.design", false).unwrap();
    let run = status(&wf, s["workflow_id"].as_str().unwrap());
    assert_eq!(run["status"], "completed", "{run}");
    let calls = h.agent.calls()[before..].to_vec();
    assert_eq!(
        order(&calls),
        [K::Findings, K::Design, K::Nfr, K::UxSpec, K::Components],
        "{run}"
    );
    let ux = input_kinds(&calls, K::UxSpec);
    for k in [K::Epic, K::Stories, K::Design] {
        assert!(ux.contains(&k), "the interface design reads {k}: {ux:?}");
    }
    assert!(input_kinds(&calls, K::Components).contains(&K::UxSpec));
    assert_eq!(
        written(&run),
        [
            format!("{DIR}/system-design.md"),
            format!("{DIR}/nfr.md"),
            format!("{DIR}/ux-design.md"),
            format!("{DIR}/components/invoice-exporter.md"),
            format!("{DIR}/components/export-guard.md"),
        ]
    );
    assert!(repo.join(DIR).join("ux-design.md").is_file());
}
