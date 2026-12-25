//! Shared local flows: a flow runs from the definition the host provides (here made-up sample
//! flows; the app ships none), its steps
//! take the flow's parameters, and its events carry the flow id and version, counts and
//! repository identities only (never a folder or a name taken from one).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_git::repos::FoundRepo;
use tamma_workflows::engine::StageDef;
use tamma_workflows::shared_flows::{
    load, load_dir, outcome, primitive, FlowRange, FlowStamp, FlowVersion, Loaded, OnGone,
    RecordSummary, RepoRegistry, DISABLED_EVENT, ENGINE_API_VERSION, FOUND_EVENT, REPOS_EVENT,
};

/// One `record_found` call: project, relative folders, gone rule, stamp.
type Call = (String, Vec<String>, OnGone, FlowStamp);

#[derive(Debug, Default)]
struct Recorded {
    calls: Mutex<Vec<Call>>,
    /// Refuse every record (a broken host list).
    refuse: bool,
}

impl RepoRegistry for Recorded {
    fn record_found(
        &self,
        project_id: &str,
        found: &[FoundRepo],
        on_gone: OnGone,
        stamp: &FlowStamp,
    ) -> tamma_workflows::Result<RecordSummary> {
        if self.refuse {
            return Err(tamma_workflows::WorkflowError::invalid(
                "the list is unavailable",
            ));
        }
        let rels: Vec<String> = found.iter().map(|f| f.rel.clone()).collect();
        self.calls.lock().unwrap().push((
            project_id.to_owned(),
            rels.clone(),
            on_gone,
            stamp.clone(),
        ));
        Ok(RecordSummary {
            active: u32::try_from(rels.len()).unwrap(),
            added: u32::try_from(rels.len()).unwrap(),
            repo_ids: found.iter().map(|f| f.repo_id.clone()).collect(),
            ..RecordSummary::default()
        })
    }
}

/// A made-up flow (the app ships no definition): find, record and report, like discovery.
const SAMPLE: &str = "sample.repos.scan";

/// The folder of made-up flows the tests provide, one file per version.
fn samples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample-flows")
}

/// The workflows of `h`, with the sample flows provided.
fn plain(h: &Harness) -> tamma_workflows::Workflows {
    let wf = h.open();
    wf.set_shared_flows(load_dir(&samples()));
    wf
}

/// A harness with the host's Git workspace, which the search uses.
fn harness() -> Harness {
    Harness::new().with_git().0
}

fn repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
}

/// A plain project folder (no Git) holding two repositories and one too deep to look at.
fn project(h: &Harness) -> PathBuf {
    let root = h.base.join("shop");
    repo(&root.join("web"));
    repo(&root.join("services/api"));
    repo(&root.join("a/b/c/too-deep"));
    repo(&root.join("node_modules/dep"));
    root
}

fn open(
    h: &Harness,
    root: &Path,
    before_tutorial: bool,
) -> (tamma_workflows::Workflows, Arc<Recorded>) {
    let wf = if before_tutorial {
        h.open_before_tutorial()
    } else {
        h.open()
    };
    wf.set_shared_flows(load_dir(&samples()));
    let root = root.to_owned();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    let registry = Arc::new(Recorded::default());
    wf.set_repo_registry(registry.clone());
    (wf, registry)
}

fn run(wf: &tamma_workflows::Workflows, trigger: &str) -> serde_json::Value {
    start(wf, trigger, true)
}

fn start(wf: &tamma_workflows::Workflows, trigger: &str, wait: bool) -> serde_json::Value {
    wf.shared_flow_run(
        json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": trigger, "wait": wait}),
        "local:test",
    )
    .unwrap()
}

/// What the caller asks a flow is taken only where each start is its own run: a trigger that
/// shares one run between starts takes the trigger and the version, never the caller's input.
#[test]
fn input_is_taken_only_where_each_start_is_its_own_run() {
    let h = harness();
    let root = project(&h);
    let (wf, _registry) = open(&h, &root, true);
    let out = wf
        .shared_flow_run(
            json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "project-added",
                   "input": {"question": "Is the login fix done?"}, "wait": true}),
            "local:test",
        )
        .unwrap();
    let id = out["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let input: String = db
        .query_row(
            "SELECT json_extract(params, '$.input') FROM workflows WHERE workflow_id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    let input: serde_json::Value = serde_json::from_str(&input).unwrap();
    assert!(input.get("question").is_none(), "{input}");
    assert_eq!(input["trigger"], "project-added", "{input}");
    assert_eq!(input["own_run"], false, "{input}");
}

/// #967 review, item 8: a run's step names one primitive the code knows, every one by name; a
/// stored step naming any other action fails the run, never runs another primitive.
#[test]
fn a_step_naming_an_action_the_code_does_not_know_fails_its_run() {
    let h = harness();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, true);
    let started = start(&wf, "project-added", false);
    let id = started["workflow_id"].as_str().unwrap();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let changed = db
        .execute(
            "UPDATE workflows SET graph = json_set(graph, '$[0].action', 'repos.vanish')
             WHERE workflow_id = ?1",
            [id],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let said = match wf.shared_flow_run(
        json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "project-added", "wait": true}),
        "local:test",
    ) {
        Ok(out) => {
            assert_ne!(out["status"], "completed", "{out}");
            common::status(&wf, id).to_string()
        }
        Err(e) => e.to_string(),
    };
    assert!(
        said.contains("no primitive action named repos.vanish"),
        "{said}"
    );
    assert!(
        registry.calls.lock().unwrap().is_empty(),
        "another primitive ran"
    );
}

/// The sample flow's definition, to change for one test.
fn sample_value() -> serde_json::Value {
    let text = std::fs::read_to_string(samples().join("sample.repos.scan/1.0.0.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The sample flow with one of its search's parameters set to `value`.
fn sample_searching(param: &str, value: u64) -> String {
    let mut flow = sample_value();
    flow["stages"][0]["params"][param] = json!(value);
    flow.to_string()
}

/// The rows `workflow.list` shows for the definition `id`.
fn listed(wf: &tamma_workflows::Workflows, id: &str) -> Vec<serde_json::Value> {
    wf.workflow_list(json!({})).unwrap()["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["id"] == id)
        .cloned()
        .collect()
}

fn found_rows(h: &Harness, workflow_id: &str) -> i64 {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM repos_found WHERE workflow_id = ?1",
        [workflow_id],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn discovery_finds_what_the_flow_asks_for_and_records_it() {
    let h = harness();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, false);
    let out = run(&wf, "project-added");
    assert_eq!(out["skipped"], false, "{out}");
    let id = out["workflow_id"].as_str().unwrap();
    let status = common::status(&wf, id);
    assert_eq!(status["status"], "completed", "{status}");

    let calls = registry.calls.lock().unwrap();
    let (project, rels, on_gone, stamp) = &calls[0];
    assert_eq!(project, "proj");
    // The flow's depth (2) and skip list (`node_modules`) decided what was found.
    assert_eq!(rels, &["services/api", "web"]);
    assert_eq!(*on_gone, OnGone::MarkMissing);
    // The run pinned the version that loaded, and every event carries it in full.
    let loaded = wf.shared_flows().flow(SAMPLE).unwrap().version.to_string();
    assert_eq!(loaded, "1.0.0");
    assert_eq!(stamp.flow_id, SAMPLE);
    assert_eq!(stamp.flow_version.as_deref(), Some(loaded.as_str()));
    assert_eq!(stamp.trigger.as_deref(), Some("project-added"));

    let reported = h.events_of(REPOS_EVENT);
    assert_eq!(reported.len(), 1);
    let e = &reported[0];
    assert_eq!(e["flowId"], SAMPLE);
    assert_eq!(e["flowVersion"], loaded.as_str());
    let found = h.events_of(FOUND_EVENT);
    assert_eq!(
        (
            found[0]["flowId"].as_str(),
            found[0]["flowVersion"].as_str()
        ),
        (Some(SAMPLE), Some(loaded.as_str()))
    );
    assert_eq!(e["outcome"], "changed");
    assert_eq!(e["found"], 2);
    assert_eq!(e["repoIds"].as_array().unwrap().len(), 2);
    // What was found is not kept once the run ends.
    assert_eq!(found_rows(&h, id), 0);
}

#[test]
fn nothing_a_run_records_or_reports_holds_a_folder_path() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let id = run(&wf, "project-added")["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let base = h.base.to_string_lossy().into_owned();
    let mut texts: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .map(|e| serde_json::to_string(&e.payload).unwrap())
        .collect();
    texts.push(common::status(&wf, &id).to_string());
    for text in texts {
        assert!(!text.contains(&base), "a path leaked: {text}");
        // Names come from folders, so they stay local too.
        assert!(!text.contains("services"), "a folder name leaked: {text}");
    }
}

#[test]
fn before_the_tutorial_a_first_project_is_recorded_without_a_question() {
    let h = harness();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, true);
    let out = run(&wf, "project-added");
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["steps"]["find"]["found"], 2, "{out}");
    assert_eq!(registry.calls.lock().unwrap().len(), 1);
    assert!(
        !h.event_types().iter().any(|t| t == "WORKFLOW.RUN.WAITING"),
        "{:?}",
        h.event_types()
    );
}

#[test]
fn a_run_already_going_is_answered_with_its_status_never_skipped_silently() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    // No driver in this harness: the run stays `running`.
    let first = start(&wf, "project-added", false);
    assert_eq!(first["status"], "running", "{first}");
    for trigger in ["person-request", "project-opened"] {
        let again = start(&wf, trigger, false);
        assert_eq!(again["skipped"], false, "{again}");
        assert_eq!(again["workflow_id"], first["workflow_id"]);
        assert_eq!(again["status"], "running");
    }
    // A caller that waits gets the run's end.
    let done = run(&wf, "person-request");
    assert_eq!(done["workflow_id"], first["workflow_id"]);
    assert_eq!(done["status"], "completed", "{done}");
}

#[test]
fn two_triggers_at_once_start_one_run() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let ids: Vec<serde_json::Value> = std::thread::scope(|s| {
        let a = s.spawn(|| run(&wf, "project-opened")["workflow_id"].clone());
        let b = s.spawn(|| run(&wf, "project-opened")["workflow_id"].clone());
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(ids[0], ids[1]);
    assert_eq!(h.events_of(FOUND_EVENT).len(), 1);
}

#[test]
fn a_failed_run_does_not_hold_back_the_next_open() {
    let h = harness();
    let root = project(&h);
    let wf = plain(&h);
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    // No list to record into: the run completes with a failed report.
    let first = run(&wf, "project-added");
    assert_eq!(h.events_of(REPOS_EVENT)[0]["outcome"], "failed");
    let again = run(&wf, "project-opened");
    assert_eq!(again["skipped"], false, "{again}");
    assert_ne!(again["workflow_id"], first["workflow_id"]);
}

#[test]
fn a_run_that_fails_keeps_nothing_it_found() {
    let h = harness();
    let root = project(&h);
    let wf = plain(&h);
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf.set_repo_registry(Arc::new(Recorded {
        refuse: true,
        ..Recorded::default()
    }));
    // The step's error ends the run (the reply may carry it).
    let _ = wf.shared_flow_run(
        json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "project-added", "wait": true}),
        "local:test",
    );
    let found = h.events_of(FOUND_EVENT);
    let id = found[0]["workflowId"].as_str().unwrap();
    assert_eq!(found[0]["found"], 2);
    assert_eq!(common::status(&wf, id)["status"], "failed");
    assert_eq!(found_rows(&h, id), 0);
}

#[test]
fn a_shared_flow_never_starts_through_a_plain_workflow_start() {
    let h = harness();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, false);
    // Not even pointed at another folder: the step looks the project folder up by its id.
    let elsewhere = h.base.join("elsewhere");
    repo(&elsewhere.join("secret"));
    let refused = wf
        .workflow_start(
            json!({
                "definition_id": SAMPLE,
                "project_id": "proj",
                "repo_path": elsewhere,
                "input": {"trigger": "project-added"},
            }),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(refused.stable_code(), Some("WORKFLOW.SHARED_FLOW.START"));
    assert!(registry.calls.lock().unwrap().is_empty());
}

#[test]
fn a_flow_that_runs_inside_a_checkout_is_never_started_by_itself() {
    let h = harness();
    let wf = plain(&h);
    for trigger in ["workflow-checkout", "thread-checkout"] {
        let refused = wf
            .shared_flow_run(
                json!({"flow_id": "sample.worktrees.make", "project_id": "proj", "trigger": trigger}),
                "local:test",
            )
            .unwrap_err();
        assert!(
            refused.to_string().contains("runs inside a checkout"),
            "{refused}"
        );
    }
    let listed = wf.workflow_list(json!({})).unwrap();
    assert!(listed["workflows"].as_array().unwrap().is_empty());
    // Nor is it offered as a workflow; a flow that runs as its own run is.
    let offered = |id: &str| {
        let all = listed["definitions"].as_array().unwrap();
        all.iter().any(|d| d["id"] == id)
    };
    assert!(offered(SAMPLE));
    assert!(!offered("sample.worktrees.make"));
}

#[test]
fn a_version_this_engine_cannot_run_turns_the_flow_off_and_says_which() {
    let h = harness();
    let wf = plain(&h);
    let mut newer = sample_value();
    let sample = newer.to_string();
    newer["version"] = json!("2.0.0");
    let newer_engine = ENGINE_API_VERSION + 1;
    newer["requires"]["engine"] = json!(format!(">={newer_engine}"));
    let newer = newer.to_string();
    let flows = load(&[(SAMPLE, &sample), (SAMPLE, &newer)]);
    let refused = wf
        .shared_flow_run_in(
            &flows,
            json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(refused.stable_code(), Some("WORKFLOW.SHARED_FLOW.DISABLED"));
    let off = h.events_of(DISABLED_EVENT);
    assert_eq!(off.len(), 1);
    assert_eq!(off[0]["flowId"], SAMPLE);
    assert_eq!(off[0]["flowVersion"], "2.0.0");
    assert_eq!(
        off[0]["reason"],
        format!(
            "sample.repos.scan 2.0.0 needs engine >={newer_engine}; this engine is \
             {ENGINE_API_VERSION}"
        )
    );
}

#[test]
fn a_flow_whose_definition_did_not_load_is_off_and_says_why() {
    let h = harness();
    let wf = plain(&h);
    let flows = load(&[
        ("broken.flow", "{\"id\": "),
        (
            "other.flow",
            "{\"id\": \"other.flow\", \"version\": \"3.0.0\"}",
        ),
    ]);
    let start = |flow_id: &str| {
        wf.shared_flow_run_in(
            &flows,
            json!({"flow_id": flow_id, "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .unwrap_err()
    };
    // Every start is refused; each flow and version is reported off once.
    for flow_id in ["broken.flow", "broken.flow", "other.flow", "other.flow"] {
        assert_eq!(
            start(flow_id).stable_code(),
            Some("WORKFLOW.SHARED_FLOW.DISABLED")
        );
    }
    let off = h.events_of(DISABLED_EVENT);
    assert_eq!(off.len(), 2);
    assert_eq!(off[0]["flowId"], "broken.flow");
    assert!(off[0]["flowVersion"].is_null());
    assert!(off[0]["reason"]
        .as_str()
        .unwrap()
        .contains("does not parse"));
    assert_eq!(off[1]["flowId"], "other.flow");
    assert_eq!(off[1]["flowVersion"], "3.0.0");
}

#[test]
fn the_format_schema_refuses_a_parameter_the_reuse_step_does_not_take() {
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let schema = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("flows/shared-flow.schema.json"));
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut flow = read(&samples().join("sample.worktrees.make/1.0.0.json"));
    assert!(validator.is_valid(&flow));
    let reuse = flow["stages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["action"] == "worktree.reuse")
        .unwrap();
    // An older definition's `registered` is refused, never silently ignored.
    reuse["params"] = json!({"registered": "adopt"});
    assert!(!validator.is_valid(&flow));
}

#[test]
fn the_sample_flows_match_the_format_schema_and_their_files() {
    let dir = samples();
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let schema = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("flows/shared-flow.schema.json"));
    let validator = jsonschema::validator_for(&schema).unwrap();
    let provided = load_dir(&dir);
    assert!(provided.broken.is_empty(), "{:?}", provided.broken);
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        // Every version is its own file: `<id>/<major.minor.patch>.json`.
        assert!(
            entry.file_type().unwrap().is_dir(),
            "{name} is not a flow folder"
        );
        let mut versions = Vec::new();
        for file in std::fs::read_dir(entry.path()).unwrap() {
            let path = file.unwrap().path();
            let flow = read(&path);
            let errors: Vec<String> = validator
                .iter_errors(&flow)
                .map(|e| e.to_string())
                .collect();
            assert!(errors.is_empty(), "{}: {errors:?}", path.display());
            assert_eq!(flow["id"], name.as_str(), "{}", path.display());
            let stem = path.file_stem().unwrap().to_str().unwrap();
            assert_eq!(flow["version"], stem, "{}", path.display());
            assert_eq!(path.extension().unwrap(), "json");
            versions.push(FlowVersion::try_from(stem.to_owned()).unwrap());
            checked += 1;
        }
        // New runs use the highest version provided.
        assert_eq!(
            Some(provided.flow(&name).unwrap().version),
            versions.into_iter().max()
        );
    }
    assert!(checked >= 1);
    // What the schema refuses in a version, an engine requirement and a step's kind.
    let mut bad = read(&dir.join("sample.repos.scan/1.0.0.json"));
    for version in [json!(1), json!("1.0"), json!("01.0.0"), json!("1.0.0-beta")] {
        bad["version"] = version.clone();
        assert!(!validator.is_valid(&bad), "{version}");
    }
    bad["version"] = json!("1.0.0");
    for engine in [json!(">=0"), json!("1"), json!(">1"), json!(1)] {
        bad["requires"]["engine"] = engine.clone();
        assert!(!validator.is_valid(&bad), "{engine}");
    }
    bad["requires"] = json!({"engine": ">=1"});
    assert!(validator.is_valid(&bad));
    bad["stages"][0]["kind"] = json!("local");
    assert!(!validator.is_valid(&bad));
    // A trigger's skip and its outcomes, on a sample flow written for this test: both the
    // schema and the loader refuse a skip without outcomes, outcomes without a skip, an
    // empty list, an outcome listed twice, a negative skip, and either given as null.
    let sample = |rule: serde_json::Value| {
        json!({
            "id": "sample.throttle",
            "version": "1.0.0",
            "requires": {"engine": ">=1"},
            "title": "Sample",
            "description": "A sample flow for a test.",
            "triggers": {"project-opened": rule},
            "stages": read(&samples().join("sample.repos.scan/1.0.0.json"))["stages"],
        })
    };
    let good = sample(json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchanged"]}));
    assert!(validator.is_valid(&good));
    assert!(load(&[("sample.throttle", &good.to_string())])
        .flow("sample.throttle")
        .is_some());
    for rule in [
        json!({"skip_if_completed_within_secs": 600}),
        json!({"outcomes": ["unchanged"]}),
        json!({"skip_if_completed_within_secs": 600, "outcomes": []}),
        json!({"skip_if_completed_within_secs": 600, "outcomes": ["unchanged", "unchanged"]}),
        json!({"skip_if_completed_within_secs": -1, "outcomes": ["unchanged"]}),
        json!({"skip_if_completed_within_secs": null, "outcomes": ["unchanged"]}),
        json!({"skip_if_completed_within_secs": 600, "outcomes": null}),
    ] {
        let flow = sample(rule.clone());
        assert!(!validator.is_valid(&flow), "schema: {rule}");
        assert!(
            load(&[("sample.throttle", &flow.to_string())])
                .flow("sample.throttle")
                .is_none(),
            "loader: {rule}"
        );
    }
}

/// A registry that finds nothing changed since the last record.
#[derive(Debug)]
struct Unchanged;

impl RepoRegistry for Unchanged {
    fn record_found(
        &self,
        _: &str,
        found: &[FoundRepo],
        _: OnGone,
        _: &FlowStamp,
    ) -> tamma_workflows::Result<RecordSummary> {
        Ok(RecordSummary {
            active: u32::try_from(found.len()).unwrap(),
            repo_ids: found.iter().map(|f| f.repo_id.clone()).collect(),
            ..RecordSummary::default()
        })
    }
}

#[test]
fn every_outcome_a_step_gives_is_one_its_primitive_lists() {
    // Each step of the sample flow, with its primitive.
    let provided = load_dir(&samples());
    let steps: Vec<_> = provided
        .flow(SAMPLE)
        .unwrap()
        .stages
        .iter()
        .map(|stage| match stage {
            StageDef::Action {
                stage_id, action, ..
            } => (stage_id.as_str(), primitive(action).unwrap()),
            other => panic!("{other:?}"),
        })
        .collect();
    let mut given = std::collections::BTreeSet::new();
    let mut check = |out: &serde_json::Value| {
        assert_eq!(out["status"], "completed", "{out}");
        for (stage_id, p) in &steps {
            let said = out["steps"][stage_id]["outcome"].as_str().unwrap();
            assert!(p.outcomes.contains(&said), "{} gave {said}: {out}", p.id);
            given.insert((p.id, said.to_owned()));
        }
    };
    // Found, recorded, changed.
    let h = harness();
    let (wf, _) = open(&h, &project(&h), false);
    check(&run(&wf, "person-request"));
    // Found, recorded, unchanged.
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    wf.set_repo_registry(Arc::new(Unchanged));
    check(&run(&wf, "person-request"));
    // Found, then no list to record in: failed, failed.
    let h = harness();
    let root = project(&h);
    let wf = plain(&h);
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    check(&run(&wf, "person-request"));
    // A search that cannot run: failed, skipped, failed.
    let h = Harness::new();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    check(&run(&wf, "person-request"));
    // A search that stops at its limit: found, recorded, limited.
    let h = harness();
    let (wf, _) = open(&h, &project(&h), false);
    wf.set_shared_flows(load(&[(SAMPLE, &sample_searching("max_entries", 0))]));
    check(&run(&wf, "person-request"));
    // Every outcome the primitives list was given.
    let listed: std::collections::BTreeSet<_> = steps
        .iter()
        .flat_map(|(_, p)| p.outcomes.iter().map(move |o| (p.id, (*o).to_owned())))
        .collect();
    assert_eq!(listed, given);
}

#[test]
fn a_search_that_stops_at_a_limit_says_which_and_never_counts_as_recent() {
    for (limit, said) in [("max_entries", "entries"), ("deadline_ms", "deadline")] {
        let h = harness();
        let (wf, _) = open(&h, &project(&h), false);
        wf.set_shared_flows(load(&[(SAMPLE, &sample_searching(limit, 0))]));
        let first = run(&wf, "project-opened");
        assert_eq!(first["status"], "completed", "{first}");
        assert_eq!(first["steps"]["find"]["limited"], said, "{first}");
        assert_eq!(first["steps"]["report"]["outcome"], outcome::LIMITED);
        assert_eq!(h.events_of(REPOS_EVENT)[0]["outcome"], outcome::LIMITED);
        assert_eq!(h.events_of(REPOS_EVENT)[0]["limited"], said);
        // The next open searches again at once, though the flow skips after a recent run.
        let again = run(&wf, "project-opened");
        assert_eq!(again["skipped"], false, "{limit}: {again}");
        assert_ne!(again["workflow_id"], first["workflow_id"], "{limit}");
    }
}

#[test]
fn a_provided_definition_never_takes_a_built_in_workflows_id() {
    let valid = {
        let mut flow = sample_value();
        flow["id"] = json!("adl.plan");
        flow.to_string()
    };
    for text in [valid.as_str(), "{\"id\": "] {
        let h = harness();
        let (wf, _) = open(&h, &project(&h), false);
        let flows = load(&[("adl.plan", text)]);
        assert!(flows.flow("adl.plan").is_none());
        assert_eq!(
            flows.broken("adl.plan").unwrap().reason,
            "adl.plan is the id of a workflow built into Tamma"
        );
        wf.set_shared_flows(flows);
        let shared = || {
            wf.shared_flow_run(
                json!({"flow_id": "adl.plan", "project_id": "proj", "trigger": "person-request"}),
                "local:test",
            )
            .unwrap_err()
        };
        assert_eq!(
            shared().stable_code(),
            Some("WORKFLOW.SHARED_FLOW.DISABLED")
        );
        let off = h.events_of(DISABLED_EVENT);
        assert_eq!(off.len(), 1);
        assert_eq!(off[0]["flowId"], "adl.plan");
        // The built-in workflow still starts, and is listed once, as itself.
        let started = wf
            .workflow_start(
                json!({"definition_id": "adl.plan", "project_id": "proj",
                       "repo_path": h.base.join("shop/web"), "wait": false}),
                "local:test",
            )
            .unwrap();
        assert_eq!(started["status"], "running", "{started}");
        let listed = listed(&wf, "adl.plan");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["title"], "Research and plan");
        // Nor does a shared start answer with the built-in workflow's run.
        assert_eq!(
            shared().stable_code(),
            Some("WORKFLOW.SHARED_FLOW.DISABLED")
        );
    }
}

#[test]
fn a_run_already_going_is_answered_even_when_its_flow_is_off_or_gone() {
    let h = harness();
    let (wf, _) = open(&h, &project(&h), false);
    let first = start(&wf, "project-added", false);
    assert_eq!(first["status"], "running", "{first}");
    for flows in [load(&[]), load(&[(SAMPLE, "{\"id\": ")])] {
        wf.set_shared_flows(flows);
        let again = start(&wf, "person-request", false);
        assert_eq!(again["skipped"], false, "{again}");
        assert_eq!(again["workflow_id"], first["workflow_id"]);
        assert_eq!(again["status"], "running");
    }
    assert!(h.events_of(DISABLED_EVENT).is_empty());
    // It ends, and then the next start says the flow is off.
    assert_eq!(run(&wf, "person-request")["status"], "completed");
    let off = wf
        .shared_flow_run(
            json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(off.stable_code(), Some("WORKFLOW.SHARED_FLOW.DISABLED"));
}

#[test]
fn a_start_without_a_project_or_a_trigger_is_refused_before_the_flow_is_looked_at() {
    let h = harness();
    let wf = h.open();
    // No definition is provided, and still the mistake in the call is what it hears about.
    for (call, why) in [
        (
            json!({"flow_id": SAMPLE, "trigger": "project-added"}),
            "project_id",
        ),
        (
            json!({"flow_id": SAMPLE, "project_id": "", "trigger": "project-added"}),
            "project_id",
        ),
        (json!({"flow_id": SAMPLE, "project_id": "proj"}), "trigger"),
        (
            json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "a\nb"}),
            "trigger",
        ),
        (
            json!({"project_id": "proj", "trigger": "project-added"}),
            "flow_id",
        ),
    ] {
        let refused = wf.shared_flow_run(call.clone(), "local:test").unwrap_err();
        assert!(refused.message.contains(why), "{call}: {}", refused.message);
    }
}

#[test]
fn a_run_finishes_on_the_version_it_started_with_when_the_flows_are_swapped() {
    let h = harness();
    let (wf, registry) = open(&h, &project(&h), false);
    let first = start(&wf, "person-request", false);
    assert_eq!(first["status"], "running", "{first}");
    // Version 2 looks one folder less deep and names its last step otherwise.
    let mut next = sample_value();
    next["version"] = json!("2.0.0");
    next["stages"][0]["params"]["max_depth"] = json!(1);
    next["stages"][2]["stage_id"] = json!("tell");
    let next = load(&[(SAMPLE, &next.to_string())]);
    assert!(next.broken.is_empty(), "{:?}", next.broken);
    wf.set_shared_flows(next);
    let done = run(&wf, "person-request");
    assert_eq!(done["workflow_id"], first["workflow_id"]);
    assert_eq!(done["status"], "completed", "{done}");
    assert!(done["steps"]["report"].is_object(), "{done}");
    // The next run is the new version's.
    let after = run(&wf, "person-request");
    assert_ne!(after["workflow_id"], first["workflow_id"]);
    assert!(after["steps"]["tell"].is_object(), "{after}");
    let calls = registry.calls.lock().unwrap();
    let seen: Vec<_> = calls
        .iter()
        .map(|(_, rels, _, stamp)| (rels.join(" "), stamp.flow_version.clone().unwrap()))
        .collect();
    assert_eq!(
        seen,
        [
            ("services/api web".to_owned(), "1.0.0".to_owned()),
            ("web".to_owned(), "2.0.0".to_owned()),
        ]
    );
}

#[test]
fn the_list_shows_each_flow_once_at_the_version_a_start_runs() {
    let h = harness();
    let wf = h.open();
    let version = |v: &str| {
        let mut flow = sample_value();
        flow["version"] = json!(v);
        flow["title"] = json!(format!("Sample {v}"));
        flow.to_string()
    };
    let (two, ten) = (version("2.0.0"), version("10.0.0"));
    wf.set_shared_flows(load(&[(SAMPLE, &ten), (SAMPLE, &two)]));
    let rows = listed(&wf, SAMPLE);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["version"], 10);
    assert_eq!(rows[0]["title"], "Sample 10.0.0");
    // A version that does not load turns the flow off, so no version of it is listed.
    wf.set_shared_flows(load(&[(SAMPLE, &two), (SAMPLE, "{\"id\": ")]));
    assert!(listed(&wf, SAMPLE).is_empty());
}

#[test]
fn only_triggers_the_flow_declares_start_it_with_their_rules() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let start_in = |flows: &Loaded, flow_id: &str, trigger: Value| {
        wf.shared_flow_run_in(
            flows,
            json!({"flow_id": flow_id, "project_id": "proj", "trigger": trigger}),
            "local:test",
        )
    };
    // A name nothing fires is refused whatever the flow: provided, unknown or off.
    let off = load(&[("broken.flow", "{")]);
    let provided = wf.shared_flows();
    for (flows, flow_id) in [
        (&*provided, SAMPLE),
        (&*provided, "no.such.flow"),
        (&off, "broken.flow"),
    ] {
        for name in [json!("future-trigger"), json!("project-opend")] {
            let refused = start_in(flows, flow_id, name.clone()).unwrap_err();
            assert_eq!(
                refused.message, "nothing fires that trigger",
                "{flow_id} {name}"
            );
        }
    }
    // One that is fired, but that the flow does not declare.
    let one = load(&[(
        "sample.one",
        &json!({
            "id": "sample.one",
            "version": "1.0.0",
            "requires": {"engine": ">=2"},
            "title": "Sample",
            "description": "A made-up flow for a test.",
            "triggers": {"person-request": {}},
            "stages": [{
                "kind": "action",
                "stage_id": "list",
                "action": "processes.list",
                "params": {"kinds": ["preview"], "max_processes": 1, "kept_by_thread": []},
            }],
        })
        .to_string(),
    )]);
    let refused = start_in(&one, "sample.one", json!("project-added")).unwrap_err();
    assert_eq!(refused.message, "this flow does not start on that trigger");
    // A flow nobody provided runs nothing and says it is unavailable.
    let unknown = wf
        .shared_flow_run(
            json!({"flow_id": "no.such.flow", "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(unknown["reason"], "flow_unavailable", "{unknown}");

    let first = run(&wf, "project-added");
    // `project-opened` skips a run that completed in the last 300 s (the flow's rule), and
    // says so with that run's status...
    let again = run(&wf, "project-opened");
    assert_eq!(again["skipped"], true);
    assert_eq!(again["reason"], "recent");
    assert_eq!(again["status"], "completed");
    assert_eq!(again["workflow_id"], first["workflow_id"]);
    // ...and a person's request has no such rule.
    assert_eq!(run(&wf, "person-request")["skipped"], false);
    h.clock.advance(301_000);
    assert_eq!(run(&wf, "project-opened")["skipped"], false);
}

#[test]
fn a_removed_project_starts_nothing() {
    let h = harness();
    let wf = plain(&h);
    wf.set_registered_project_folder(Arc::new(|_| Ok(None)));
    let out = run(&wf, "project-added");
    assert_eq!(out["skipped"], true);
    assert_eq!(out["reason"], "no_project");
    assert!(out["workflow_id"].is_null());
}

#[test]
fn without_a_registry_the_run_says_it_recorded_nothing() {
    let h = harness();
    let root = project(&h);
    let wf = plain(&h);
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    let out = run(&wf, "project-added");
    assert_eq!(out["steps"]["report"]["reason"], "no_registry", "{out}");
    let report = &h.events_of(REPOS_EVENT)[0];
    assert_eq!(report["outcome"], "failed");
    assert_eq!(report["reason"], "no_registry");
}

/// The reason the report gives when the start finds the project at its folder and every later
/// look finds `later` instead. Checks the step's output and the event say the same.
fn reason_when(h: &Harness, later: Option<PathBuf>) -> serde_json::Value {
    let root = project(h);
    let wf = plain(h);
    let looks = std::sync::atomic::AtomicUsize::new(0);
    wf.set_registered_project_folder(Arc::new(move |_| {
        let first = looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
        Ok(if first {
            Some(root.clone())
        } else {
            later.clone()
        })
    }));
    wf.set_repo_registry(Arc::new(Recorded::default()));
    let out = run(&wf, "person-request");
    assert_eq!(out["status"], "completed", "{out}");
    let event = h.events_of(REPOS_EVENT).pop().unwrap();
    assert_eq!(event["outcome"], "failed", "{event}");
    assert_eq!(event["found"], 0);
    assert_eq!(out["steps"]["report"]["outcome"], "failed", "{out}");
    assert_eq!(out["steps"]["report"]["reason"], event["reason"]);
    event["reason"].clone()
}

#[test]
fn a_search_that_cannot_run_reports_why() {
    // The project went away between the start and the search.
    assert_eq!(reason_when(&harness(), None), "no_folder");
    // Its folder is no longer there.
    let h = harness();
    let gone = h.base.join("gone");
    assert_eq!(reason_when(&h, Some(gone)), "io");
    // A folder that is not a full path is refused.
    assert_eq!(
        reason_when(&harness(), Some(PathBuf::from("shop"))),
        "refused"
    );
}

#[test]
fn without_git_the_search_reports_it() {
    // No Git workspace on this host.
    let h = Harness::new();
    let root = h.base.join("shop");
    assert_eq!(reason_when(&h, Some(root)), "git_missing");
}

#[test]
fn a_run_that_waits_on_the_person_is_answered_with_its_wait_by_every_trigger() {
    let h = harness();
    let root = project(&h);
    let (wf, registry) = open(&h, &root, false);
    // The record step's gate asks the person, so the run stops there.
    wf.ask_person_for_tests("effect:project.repos.record");
    let first = run(&wf, "project-added");
    let waits = first["status"].as_str().unwrap().to_owned();
    assert!(waits == "waiting" || waits == "escalated", "{first}");
    assert_eq!(
        common::status(&wf, first["workflow_id"].as_str().unwrap())["status"],
        waits
    );
    for trigger in ["project-opened", "person-request", "project-added"] {
        for wait in [false, true] {
            let again = start(&wf, trigger, wait);
            assert_eq!(again["skipped"], false, "{again}");
            assert_eq!(again["workflow_id"], first["workflow_id"]);
            assert_eq!(again["status"], waits.as_str());
        }
    }
    assert!(registry.calls.lock().unwrap().is_empty());
}

#[test]
fn with_no_definition_provided_a_start_says_the_flow_is_unavailable_and_runs_nothing() {
    let h = harness();
    let root = project(&h);
    // The host provided no definitions: the app ships none.
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    let registry = Arc::new(Recorded::default());
    wf.set_repo_registry(registry.clone());
    for trigger in ["project-added", "project-opened", "person-request"] {
        let out = run(&wf, trigger);
        assert_eq!(
            out,
            json!({"flow_id": SAMPLE, "skipped": true, "reason": "flow_unavailable", "workflow_id": null})
        );
    }
    assert!(registry.calls.lock().unwrap().is_empty());
    assert!(h.events_of(FOUND_EVENT).is_empty());
    assert!(h.events_of(DISABLED_EVENT).is_empty());
    // Nor does a plain start know it: it is no built-in workflow.
    let refused = wf
        .workflow_start(
            json!({"definition_id": SAMPLE, "project_id": "proj", "repo_path": h.base}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(refused.stable_code(), Some("WORKFLOW.DEFINITION.UNKNOWN"));
    // Provided later, the same start runs it.
    wf.set_shared_flows(load_dir(&samples()));
    assert_eq!(run(&wf, "person-request")["status"], "completed");
}

#[test]
fn a_definitions_folder_holds_one_file_per_version_and_sets_aside_what_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    // A folder that is not there holds no definition.
    let none = load_dir(&dir.path().join("not-there"));
    assert!(none.flows.is_empty() && none.broken.is_empty());
    let text = std::fs::read_to_string(samples().join("sample.repos.scan/1.0.0.json")).unwrap();
    let flow = dir.path().join(SAMPLE);
    std::fs::create_dir(&flow).unwrap();
    std::fs::write(flow.join("1.0.0.json"), &text).unwrap();
    // Not definitions, so passed over: a file beside the flow folders, and one that is not
    // `.json` inside one.
    std::fs::write(dir.path().join("README.md"), "notes").unwrap();
    std::fs::write(flow.join("notes.txt"), "notes").unwrap();
    // A file named for another version than it holds.
    std::fs::write(flow.join("1.0.1.json"), &text).unwrap();
    // One that cannot be read as text (here a folder).
    std::fs::create_dir(flow.join("1.0.2.json")).unwrap();
    let loaded = load_dir(dir.path());
    assert_eq!(loaded.flows.len(), 1);
    assert_eq!(loaded.flow(SAMPLE).unwrap().version.to_string(), "1.0.0");
    let broken: Vec<_> = loaded
        .broken
        .iter()
        .map(|b| (b.id.as_str(), b.version.as_deref(), b.reason.as_str()))
        .collect();
    assert_eq!(
        broken,
        [
            (
                SAMPLE,
                Some("1.0.0"),
                "the file 1.0.1.json holds version 1.0.0"
            ),
            (SAMPLE, Some("1.0.2"), "the definition cannot be read"),
        ]
    );
    // A definition under another id's folder is that id's, and refused for it.
    let other = dir.path().join("sample.other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("1.0.0.json"), &text).unwrap();
    let loaded = load_dir(dir.path());
    assert!(loaded.flow("sample.other").is_none());
    assert!(loaded
        .broken("sample.other")
        .unwrap()
        .reason
        .contains("another id"));
}

/// The sample flows, with the flow store's switch off for `off`.
fn turned_off(off: &[&str]) -> Loaded {
    let mut flows = load_dir(&samples());
    flows.turned_off = off.iter().map(|id| (*id).to_owned()).collect();
    flows
}

#[test]
fn a_run_going_when_its_flow_is_turned_off_finishes_also_after_a_restart() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let first = start(&wf, "person-request", false);
    assert_eq!(first["status"], "running", "{first}");
    wf.set_shared_flows(turned_off(&[SAMPLE]));
    // Another start is answered with the run already going: it goes on.
    let again = start(&wf, "project-opened", false);
    assert_eq!(again["joined"], true, "{again}");
    assert_eq!(again["workflow_id"], first["workflow_id"]);
    drop(wf);
    // After a restart it resumes and ends on the version it started with.
    let (restarted, registry) = open(&h, &root, false);
    restarted.set_shared_flows(turned_off(&[SAMPLE]));
    restarted.recover().unwrap();
    let id = first["workflow_id"].as_str().unwrap();
    assert_eq!(common::status(&restarted, id)["status"], "completed");
    assert_eq!(registry.calls.lock().unwrap().len(), 1);
    // Once it ended, a start runs nothing and says why.
    let next = start(&restarted, "person-request", true);
    assert_eq!(next["skipped"], true, "{next}");
    assert_eq!(next["reason"], "flow_turned_off");
    assert_eq!(next["workflow_id"], Value::Null);
    assert!(h.events_of(DISABLED_EVENT).is_empty());
}

/// A flow turned off two levels down what a flow starts (`requires.flows`) refuses the start
/// up front, naming it: no run, no step.
#[test]
fn a_flow_turned_off_deep_in_what_a_flow_starts_refuses_its_start_before_any_step() {
    let h = harness();
    let (wf, registry) = open(&h, &project(&h), false);
    let range = FlowRange::try_from("^1.0".to_owned()).unwrap();
    let mut flows = turned_off(&["sample.leaf"]);
    let base = flows.flow(SAMPLE).unwrap().clone();
    let starting = |id: &str, to: Option<&str>| {
        let mut flow = base.clone();
        flow.id = id.to_owned();
        flow.requires.flows = to.map(|to| (to.to_owned(), range)).into_iter().collect();
        flow
    };
    // Made past the load's checks: no step of the sample starts a flow.
    flows.flows.retain(|f| f.id != SAMPLE);
    flows.flows.extend([
        starting(SAMPLE, Some("sample.mid")),
        starting("sample.mid", Some("sample.leaf")),
        starting("sample.leaf", None),
    ]);
    let ask = json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request",
                     "wait": true});
    let refused = wf
        .shared_flow_run_in(&flows, ask.clone(), "local:test")
        .unwrap();
    assert_eq!(
        refused,
        json!({"flow_id": SAMPLE, "skipped": true, "reason": "flow_turned_off",
               "turned_off": "sample.leaf",
               "why": "a flow it starts is turned off in the flow store",
               "workflow_id": null})
    );
    let list = wf.workflow_list(json!({})).unwrap();
    let runs = list["workflows"].as_array().unwrap();
    assert!(
        !runs.iter().any(|r| r["definition_id"] == SAMPLE),
        "{runs:?}"
    );
    assert!(registry.calls.lock().unwrap().is_empty());
    assert!(h.events_of(FOUND_EVENT).is_empty());
    // On again, the same start runs.
    flows.turned_off.clear();
    let ran = wf.shared_flow_run_in(&flows, ask, "local:test").unwrap();
    assert_eq!(ran["status"], "completed", "{ran}");
}

/// The sample flows, with the sample starting a chain of flows one level deeper than a run may
/// start child runs (made past the load's checks).
fn nesting_too_deep() -> Loaded {
    let range = FlowRange::try_from("^1.0".to_owned()).unwrap();
    let mut flows = turned_off(&[]);
    let base = flows.flow(SAMPLE).unwrap().clone();
    let depth = usize::from(tamma_core::MAX_WORKFLOW_DEPTH);
    let ids: Vec<String> = std::iter::once(SAMPLE.to_owned())
        .chain((1..=depth + 1).map(|n| format!("sample.level{n}")))
        .collect();
    flows.flows.retain(|f| f.id != SAMPLE);
    for (i, id) in ids.iter().enumerate() {
        let mut flow = base.clone();
        flow.id = id.clone();
        flow.requires.flows = ids
            .get(i + 1)
            .map(|to| (to.clone(), range))
            .into_iter()
            .collect();
        flows.flows.push(flow);
    }
    flows
}

/// Flows that start each other deeper than a run may start child runs are refused up front
/// through `workflow.shared.run` (`flow_too_deep`), with no flow named and nothing run.
#[test]
fn a_flow_whose_starts_nest_too_deep_refuses_its_start_before_any_step() {
    let h = harness();
    let (wf, registry) = open(&h, &project(&h), false);
    let flows = nesting_too_deep();
    let depth = usize::from(tamma_core::MAX_WORKFLOW_DEPTH);
    let ask = json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request",
                     "wait": true});
    let refused = wf.shared_flow_run_in(&flows, ask, "local:test").unwrap();
    assert_eq!(
        refused,
        json!({"flow_id": SAMPLE, "skipped": true, "reason": "flow_too_deep",
               "turned_off": null,
               "why": format!("the flows it starts nest deeper than {depth} levels"),
               "workflow_id": null})
    );
    assert!(registry.calls.lock().unwrap().is_empty());
    assert!(h.events_of(FOUND_EVENT).is_empty());
}

/// Review of #1124 (M3, round 3 L2): how long a trigger's starts may be kept while the flow
/// downloads is the flow's (`held_start_max_age_secs`, engine 3, optional, at least 1 s), with
/// no most of Tamma's: a definition asking for 0, or naming it below engine 3, is refused when
/// it loads. The format schema says the same.
#[test]
fn a_trigger_keeps_starts_as_long_as_it_says() {
    // Ten years: no most of Tamma's stops it.
    const LONG: u64 = 10 * 365 * 24 * 60 * 60;
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let schema = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("flows/shared-flow.schema.json"));
    let option = &schema["properties"]["triggers"]["additionalProperties"]["properties"]
        ["held_start_max_age_secs"];
    assert_eq!(option.get("maximum"), None);
    assert_eq!(option["minimum"], json!(1));
    let validator = jsonschema::validator_for(&schema).unwrap();

    let mut flow = read(&samples().join("sample.repos.scan/1.0.0.json"));
    flow["requires"]["engine"] = json!(">=3");
    let with = |engine: &str, secs: u64| {
        let mut f = flow.clone();
        f["requires"]["engine"] = json!(engine);
        f["triggers"]["person-request"]["held_start_max_age_secs"] = json!(secs);
        f
    };
    let long = with(">=3", LONG);
    assert!(validator.is_valid(&long));
    let loaded = load(&[(SAMPLE, &long.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    assert_eq!(
        loaded.flow(SAMPLE).unwrap().triggers["person-request"].held_start_max_age_secs,
        Some(LONG)
    );
    // Not given: none, and a kept start has no limit.
    let plain = load(&[(SAMPLE, &flow.to_string())]);
    assert_eq!(
        plain.flow(SAMPLE).unwrap().triggers["person-request"].held_start_max_age_secs,
        None
    );
    for (engine, secs) in [(">=3", 0), (">=2", 60)] {
        let loaded = load(&[(SAMPLE, &with(engine, secs).to_string())]);
        assert!(loaded.flow(SAMPLE).is_none(), "engine {engine}, {secs} s");
        assert_eq!(loaded.broken.len(), 1, "engine {engine}, {secs} s");
    }
    assert!(!validator.is_valid(&with(">=3", 0)));
}

/// No flow index here yet: every flow may still come, so a person's start is kept.
fn not_fetched() -> Loaded {
    Loaded {
        no_index: true,
        ..Default::default()
    }
}

/// A start of the sample flow on `trigger` by `principal`, kept while the flows download.
fn kept_start(wf: &tamma_workflows::Workflows, trigger: &str, principal: &str) -> String {
    kept_start_in(wf, "proj", trigger, principal)
}

/// [`kept_start`] for `project`. A start of a project whose run of the flow is still going
/// joins that run and is not kept.
fn kept_start_in(
    wf: &tamma_workflows::Workflows,
    project: &str,
    trigger: &str,
    principal: &str,
) -> String {
    let ask = json!({"flow_id": SAMPLE, "project_id": project, "trigger": trigger});
    let answer = wf.shared_flow_start(ask, principal).unwrap();
    assert_eq!(
        answer["held"], true,
        "joined: {}, reason: {}",
        answer["joined"], answer["reason"]
    );
    answer["held_id"].as_str().unwrap().to_owned()
}

/// The kinds of the lines said about kept starts that ended without a run, in order.
fn held_lines(h: &Harness) -> Vec<String> {
    h.events_of("ORC.MESSAGE.APPENDED")
        .into_iter()
        .filter_map(|p| {
            p["kind"]
                .as_str()
                .filter(|k| k.starts_with("flows.held"))
                .map(str::to_owned)
        })
        .collect()
}

fn workflows_db(h: &Harness) -> rusqlite::Connection {
    rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap()
}

/// How many runs of the sample flow there are, and how many starts are kept.
fn sample_runs_and_kept(h: &Harness) -> (i64, i64) {
    let db = workflows_db(h);
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    (
        count("SELECT COUNT(*) FROM workflows WHERE definition_id = 'sample.repos.scan'"),
        count("SELECT COUNT(*) FROM held_flow_starts"),
    )
}

/// Review of #1124 (M6, L8): a kept start its flow does not run says why by how the flow came:
/// not offered, a definition that did not load, a flow that does not take the start (never
/// "ask again"), or a run a moment ago that answers it.
#[test]
fn a_kept_start_its_flow_does_not_run_says_why_by_how_the_flow_came() {
    use tamma_workflows::prompt_wait::HeldStartEnd;
    let kind = |end: HeldStartEnd| end.kind().to_owned();
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();

    // The index came and does not list the flow.
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(Loaded::default());
    assert_eq!(held_lines(&h), [kind(HeldStartEnd::Unavailable)]);
    // Its definition came and does not load.
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(load(&[(SAMPLE, "{")]));
    assert_eq!(
        held_lines(&h),
        [kind(HeldStartEnd::Unavailable), kind(HeldStartEnd::Off)]
    );
    // The flow came, and does not start on the trigger asked.
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "status-request", "local:test");
    wf.set_shared_flows(provided.clone());
    assert_eq!(
        held_lines(&h),
        [
            kind(HeldStartEnd::Unavailable),
            kind(HeldStartEnd::Off),
            kind(HeldStartEnd::Invalid)
        ]
    );
    assert!(!HeldStartEnd::Invalid.text().contains("again"));
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
    // A run a moment ago did it: its result stands (`project-opened` skips one 300 s old).
    let first = run(&wf, "project-added");
    assert_eq!(first["status"], "completed", "reason: {}", first["reason"]);
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "project-opened", "local:test");
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h).last(), Some(&kind(HeldStartEnd::Recent)));
    assert_eq!(held_lines(&h).len(), 4);
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
}

/// Re-review of #1116 (1): a kept start whose flow comes switched off in the flow store, or
/// nesting too deep, ends saying so, never that the store no longer offers it. One whose flow
/// the index lists as switched off while its file still downloads is not kept waiting for it,
/// and a new start of that flow is refused with its reason, never kept.
#[test]
fn a_kept_start_whose_flow_comes_switched_off_or_too_deep_says_so() {
    use tamma_workflows::prompt_wait::HeldStartEnd;
    let kind = |end: HeldStartEnd| end.kind().to_owned();
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);

    // Its flow comes, switched off.
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(turned_off(&[SAMPLE]));
    assert_eq!(held_lines(&h), [kind(HeldStartEnd::TurnedOff)]);
    // The index lists it switched off, its file still downloading: the kept start ends now.
    let listed_off = Loaded {
        downloading: [SAMPLE.to_owned()].into(),
        turned_off: [SAMPLE.to_owned()].into(),
        ..Default::default()
    };
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(listed_off);
    assert_eq!(
        held_lines(&h),
        [kind(HeldStartEnd::TurnedOff), kind(HeldStartEnd::TurnedOff)]
    );
    let ask = json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, "local:test").unwrap();
    assert_eq!(answer["reason"], "flow_turned_off", "{answer}");
    assert_eq!(answer["held"], Value::Null, "{answer}");
    // The flows it starts come nesting too deep.
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(nesting_too_deep());
    assert_eq!(held_lines(&h).last(), Some(&kind(HeldStartEnd::TooDeep)));
    assert_eq!(held_lines(&h).len(), 3);
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
    assert!(!held_lines(&h).contains(&kind(HeldStartEnd::Unavailable)));
}

/// How kept start `id` ended, by what a cancel of it answers: its run started, or it is gone
/// (it ended without a run).
fn ended_as(wf: &tamma_workflows::Workflows, id: &str) -> String {
    let e = wf
        .workflow_cancel(json!({"workflow_id": id}), "local:test")
        .unwrap_err();
    e.stable_code().unwrap_or("none").to_owned()
}

/// Review of #1124 (M3, shepherd ruling; round 3 M1): a kept start waits with no limit unless
/// its flow's trigger says how long (`held_start_max_age_secs`): with no value, one kept for
/// years still runs when its flow comes; with one, a start kept longer ends without a run and
/// says so, and one kept for as long or less runs.
#[test]
fn a_kept_start_ages_out_only_when_its_flow_says_how_long_it_may_wait() {
    use tamma_workflows::prompt_wait::{HeldStartEnd, HELD_START_GONE, HELD_START_STARTED};
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();

    // The flow says nothing: no limit, also after ten years.
    wf.set_shared_flows(not_fetched());
    let unlimited = kept_start(&wf, "person-request", "local:test");
    h.clock.advance(10 * 365 * 24 * 60 * 60 * 1000);
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
    assert_eq!(ended_as(&wf, &unlimited), HELD_START_STARTED);

    // The flow says 60 s: kept 61 s ends; kept exactly 60 s and kept 58 s run. Each in a project
    // of its own: the run made above may still be going, and a start of its project, or of a
    // project another of these started, would join that run.
    let mut doc = sample_value();
    doc["requires"]["engine"] = json!(">=3");
    doc["triggers"]["person-request"]["held_start_max_age_secs"] = json!(60);
    let sixty = load(&[(SAMPLE, &doc.to_string())]);
    assert!(sixty.broken.is_empty(), "{:?}", sixty.broken);
    wf.set_shared_flows(not_fetched());
    let over = kept_start_in(&wf, "over", "person-request", "local:test");
    h.clock.advance(1_000);
    let at = kept_start_in(&wf, "at", "person-request", "local:test");
    h.clock.advance(2_000);
    let under = kept_start_in(&wf, "under", "person-request", "local:test");
    h.clock.advance(58_000);
    wf.set_shared_flows(sixty);
    assert_eq!(held_lines(&h), [HeldStartEnd::Expired.kind()]);
    assert_eq!(sample_runs_and_kept(&h), (3, 0));
    assert_eq!(ended_as(&wf, &over), HELD_START_GONE);
    assert_eq!(ended_as(&wf, &at), HELD_START_STARTED);
    assert_eq!(ended_as(&wf, &under), HELD_START_STARTED);
}

/// Review of #1124 (M3, M5): the code floors on kept starts. A project keeps at most
/// `MAX_HELD_STARTS_PER_PROJECT`, and a start keeps at most `MAX_HELD_START_BYTES`; one past
/// either is refused with its code, never dropped, and keeps nothing. Each kept start is
/// recorded, by its ids only.
#[test]
fn kept_starts_past_the_code_floors_are_refused_with_their_code() {
    use tamma_workflows::prompt_wait::{
        HELD_START_TOO_LARGE, HELD_START_TOO_MANY, MAX_HELD_STARTS_PER_PROJECT,
        MAX_HELD_START_BYTES,
    };
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    wf.set_shared_flows(not_fetched());
    let floor = i64::from(MAX_HELD_STARTS_PER_PROJECT);
    for _ in 0..MAX_HELD_STARTS_PER_PROJECT {
        kept_start(&wf, "person-request", "local:test");
    }
    let ask = |project: &str, q: String| {
        json!({"flow_id": SAMPLE, "project_id": project, "trigger": "person-request",
               "input": {"q": q}})
    };
    let many = wf
        .shared_flow_start(ask("proj", String::new()), "local:test")
        .unwrap_err();
    assert_eq!(many.stable_code(), Some(HELD_START_TOO_MANY));
    assert_eq!(many.code, tamma_core::ErrorCode::Conflict);
    assert_eq!(sample_runs_and_kept(&h), (0, floor));
    // Another project has its own room; a start just under the size floor is kept there.
    let under = ask("other", "x".repeat(MAX_HELD_START_BYTES - 512));
    assert_eq!(
        wf.shared_flow_start(under, "local:test").unwrap()["held"],
        true
    );
    let large = wf
        .shared_flow_start(ask("other", "x".repeat(MAX_HELD_START_BYTES)), "local:test")
        .unwrap_err();
    assert_eq!(large.stable_code(), Some(HELD_START_TOO_LARGE));
    assert_eq!(sample_runs_and_kept(&h), (0, floor + 1));

    let kept = h.events_of("WORKFLOW.HELD_START.KEPT");
    assert_eq!(kept.len(), usize::try_from(floor + 1).unwrap());
    let mut fields: Vec<&str> = kept[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(fields, ["flowId", "heldId", "projectId", "trigger"]);
    assert_eq!(kept[0]["flowId"], SAMPLE);
}

/// Review of #1124 (M4): with no flow store on this computer, no flow that is not here comes:
/// the starts kept end, saying why, and no start is kept any more.
#[test]
fn with_no_flow_store_no_start_is_kept_and_those_kept_end() {
    use tamma_workflows::prompt_wait::HeldStartEnd;
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows_off();
    assert_eq!(held_lines(&h), [HeldStartEnd::Unavailable.kind()]);
    let ask = json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, "local:test").unwrap();
    assert_eq!(
        answer["reason"], "flows_not_fetched",
        "skipped: {}",
        answer["skipped"]
    );
    assert!(answer.get("held").is_none(), "held: {}", answer["held"]);
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
}

/// Review of #1124 (L9): a kept start made before a restart that came ahead of letting it go is
/// its run: made again with its flow off since, it is let go, nothing runs and nothing is said
/// (never a false "couldn't start").
#[test]
fn a_kept_start_made_before_a_restart_is_let_go_without_a_line() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "local:test");
    let db = workflows_db(&h);
    db.execute_batch("CREATE TABLE kept_before AS SELECT * FROM held_flow_starts")
        .unwrap();
    wf.set_shared_flows(provided);
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
    drop(wf);
    db.execute_batch("INSERT INTO held_flow_starts SELECT * FROM kept_before")
        .unwrap();
    assert_eq!(sample_runs_and_kept(&h), (1, 1));

    let wf = h.open();
    wf.set_shared_flows(load(&[(SAMPLE, "{")]));
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
}

/// Review of #1124 (L11): who asked for a kept start is checked again as it is made: one a
/// paired device since revoked asked for ends without a run, saying so; the others run.
#[test]
fn a_kept_start_whose_asker_may_no_longer_ends_without_a_run() {
    use tamma_workflows::prompt_wait::{Asker, HeldStartEnd};
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = asked.clone();
    wf.set_principal_check(Arc::new(move |principal: &str| {
        seen.lock().unwrap().push(principal.to_owned());
        if principal == "device:revoked" {
            Asker::MayNot
        } else {
            Asker::May
        }
    }));
    wf.set_shared_flows(not_fetched());
    kept_start(&wf, "person-request", "device:revoked");
    kept_start(&wf, "person-request", "local:test");
    wf.set_shared_flows(provided);
    assert_eq!(*asked.lock().unwrap(), ["device:revoked", "local:test"]);
    assert_eq!(held_lines(&h), [HeldStartEnd::NotAllowed.kind()]);
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
}

/// Review of #1124 (round 3 M2): a kept start whose asker cannot be told yet (remote access
/// still opening, or the device's record could not be read) is never dropped as not allowed:
/// it stays kept, saying nothing, and runs once the host can tell and makes the kept starts.
#[test]
fn a_kept_start_whose_asker_cannot_be_told_yet_stays_kept_until_it_can() {
    use tamma_workflows::prompt_wait::Asker;
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    let known: Arc<Mutex<Asker>> = Arc::new(Mutex::new(Asker::NotKnownYet));
    let now = known.clone();
    wf.set_principal_check(Arc::new(move |_: &str| *now.lock().unwrap()));
    wf.set_shared_flows(not_fetched());
    let kept = kept_start(&wf, "person-request", "device:d-1");
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (0, 1));
    // Asked again while it still cannot be told: still kept.
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 1));

    *known.lock().unwrap() = Asker::May;
    wf.make_kept_starts();
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
    assert_eq!(
        ended_as(&wf, &kept),
        tamma_workflows::prompt_wait::HELD_START_STARTED
    );
}

/// Review of #1124 (round 6): a device's kept start whose remote access never ends opening is
/// never stuck. It ends, saying the device cannot be checked, after its flow's age for kept
/// starts when the flow sets one, else after the client floor
/// (`MAX_REMOTE_OPENING_WAIT_SECS`); not a second sooner. One whose device's record cannot be
/// read ends at its flow's age too, as waited too long.
#[test]
fn a_kept_start_whose_remote_access_never_opens_ends_after_its_age_or_the_floor() {
    use tamma_workflows::prompt_wait::{Asker, HeldStartEnd, MAX_REMOTE_OPENING_WAIT_SECS};
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    let known: Arc<Mutex<Asker>> = Arc::new(Mutex::new(Asker::Opening));
    let now = known.clone();
    wf.set_principal_check(Arc::new(move |_: &str| *now.lock().unwrap()));
    let floor_ms = i64::try_from(MAX_REMOTE_OPENING_WAIT_SECS).unwrap() * 1000;
    assert_eq!(floor_ms, 60 * 60 * 1000);

    // The flow sets no age: the floor.
    wf.set_shared_flows(not_fetched());
    kept_start_in(&wf, "a", "person-request", "device:d-1");
    wf.set_shared_flows(provided.clone());
    assert_eq!(sample_runs_and_kept(&h), (0, 1));
    h.clock.advance(floor_ms);
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 1), "not a second sooner");
    assert!(wf.kept_start_waits_on_its_asker());
    h.clock.advance(1_000);
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
    assert_eq!(held_lines(&h), [HeldStartEnd::AskerUnknown.kind()]);

    // The flow sets 60 s: that wins.
    let mut doc = sample_value();
    doc["requires"]["engine"] = json!(">=3");
    doc["triggers"]["person-request"]["held_start_max_age_secs"] = json!(60);
    let sixty = load(&[(SAMPLE, &doc.to_string())]);
    assert!(sixty.broken.is_empty(), "{:?}", sixty.broken);
    wf.set_shared_flows(not_fetched());
    kept_start_in(&wf, "b", "person-request", "device:d-1");
    wf.set_shared_flows(sixty.clone());
    h.clock.advance(60_000);
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 1));
    h.clock.advance(1_000);
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
    assert_eq!(
        held_lines(&h),
        [
            HeldStartEnd::AskerUnknown.kind(),
            HeldStartEnd::AskerUnknown.kind()
        ]
    );

    // A record that cannot be read: the flow's age ends it as waited too long.
    *known.lock().unwrap() = Asker::NotKnownYet;
    wf.set_shared_flows(not_fetched());
    kept_start_in(&wf, "c", "person-request", "device:d-1");
    wf.set_shared_flows(sixty);
    h.clock.advance(61_000);
    wf.make_kept_starts();
    assert_eq!(sample_runs_and_kept(&h), (0, 0));
    assert_eq!(
        held_lines(&h),
        [
            HeldStartEnd::AskerUnknown.kind(),
            HeldStartEnd::AskerUnknown.kind(),
            HeldStartEnd::Expired.kind()
        ]
    );
}

/// Review of #1124 (round 3 L1): a kept start whose project is gone ends saying nothing,
/// however it would have ended (its flow not offered, a definition that did not load, waited
/// too long, its asker may no longer), also when the project goes between the look for it and
/// the start; no chat of that project is made.
#[test]
fn a_kept_start_whose_project_is_gone_ends_saying_nothing() {
    use tamma_workflows::prompt_wait::Asker;
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    // The projects are there while starts are kept, then gone.
    let there = Arc::new(Mutex::new(true));
    let now = there.clone();
    let folder = root.clone();
    wf.set_registered_project_folder(Arc::new(move |_| {
        Ok(now.lock().unwrap().then(|| folder.clone()))
    }));
    wf.set_principal_check(Arc::new(|principal: &str| {
        if principal == "device:revoked" {
            Asker::MayNot
        } else {
            Asker::May
        }
    }));
    let mut doc = sample_value();
    doc["requires"]["engine"] = json!(">=3");
    doc["triggers"]["person-request"]["held_start_max_age_secs"] = json!(60);
    let sixty = load(&[(SAMPLE, &doc.to_string())]);
    assert!(sixty.broken.is_empty(), "{:?}", sixty.broken);
    let arrivals = [
        ("unavailable", "local:test", Loaded::default(), 0),
        ("off", "local:test", load(&[(SAMPLE, "{")]), 0),
        ("expired", "local:test", sixty, 61_000),
        ("not-allowed", "device:revoked", provided.clone(), 0),
    ];
    for (project, asker, arrival, waited) in arrivals {
        *there.lock().unwrap() = true;
        wf.set_shared_flows(not_fetched());
        kept_start_in(&wf, project, "person-request", asker);
        h.clock.advance(waited);
        *there.lock().unwrap() = false;
        wf.set_shared_flows(arrival);
        assert_eq!(held_lines(&h), Vec::<String>::new(), "{project}");
        assert_eq!(sample_runs_and_kept(&h), (0, 0), "{project}");
    }

    // Gone between the look for it and the start: the start answers `no_project`.
    let looks = Arc::new(Mutex::new(0_u32));
    let counted = looks.clone();
    let folder = root.clone();
    wf.set_registered_project_folder(Arc::new(move |_| {
        let mut n = counted.lock().unwrap();
        *n += 1;
        Ok((*n == 1).then(|| folder.clone()))
    }));
    wf.set_shared_flows(not_fetched());
    kept_start_in(&wf, "raced", "person-request", "local:test");
    *looks.lock().unwrap() = 0;
    wf.set_shared_flows(provided);
    assert!(*looks.lock().unwrap() >= 2);
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (0, 0));

    let db = workflows_db(&h);
    for table in ["orc_state", "orc_messages"] {
        let rows: i64 = db
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM {table} WHERE project_id IN
                       ('unavailable', 'off', 'expired', 'not-allowed', 'raced')"
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
}

/// Review of #1124 (round 3 L3): a paired device and the person on this computer who send the
/// same `command_id` for the same flow, project and trigger are two kept starts, never one:
/// the device revoked meanwhile, only its start ends as not allowed, and the person's runs.
#[test]
fn a_revoked_devices_kept_start_never_takes_the_persons_with_the_same_command_id() {
    use tamma_workflows::prompt_wait::{Asker, HeldStartEnd, HELD_START_GONE, HELD_START_STARTED};
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    let revoked = Arc::new(Mutex::new(false));
    let now = revoked.clone();
    wf.set_principal_check(Arc::new(move |principal: &str| {
        if principal == "device:d-1" && *now.lock().unwrap() {
            Asker::MayNot
        } else {
            Asker::May
        }
    }));
    wf.set_shared_flows(not_fetched());
    let ask = json!({"flow_id": SAMPLE, "project_id": "proj", "trigger": "person-request",
                     "command_id": "ask-1"});
    let held = |principal: &str| {
        let answer = wf.shared_flow_start(ask.clone(), principal).unwrap();
        assert_eq!(answer["held"], true, "reason: {}", answer["reason"]);
        answer["held_id"].as_str().unwrap().to_owned()
    };
    let device = held("device:d-1");
    let person = held("local:test");
    assert_ne!(device, person);
    // Each asker's same ask again is its own one.
    assert_eq!(held("device:d-1"), device);
    assert_eq!(held("local:test"), person);
    assert_eq!(sample_runs_and_kept(&h), (0, 2));

    *revoked.lock().unwrap() = true;
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h), [HeldStartEnd::NotAllowed.kind()]);
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
    assert_eq!(ended_as(&wf, &device), HELD_START_GONE);
    assert_eq!(ended_as(&wf, &person), HELD_START_STARTED);
}

/// Review of #1124 (round 4 H1): asked to make the kept starts before the host provided any
/// flows (remote access opening first after a restart), nothing is made or said: with no flows
/// yet each would read as not offered. The first flows make the start, once.
#[test]
fn kept_starts_are_not_made_before_the_host_provides_flows() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    wf.set_shared_flows(not_fetched());
    let kept = kept_start(&wf, "person-request", "local:test");
    drop(wf);

    let wf = h.open();
    let folder = root.clone();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.make_kept_starts();
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (0, 1));
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (1, 0));
    assert_eq!(
        ended_as(&wf, &kept),
        tamma_workflows::prompt_wait::HELD_START_STARTED
    );
}

/// Review of #1124 (round 5 L2): once the daemon stops, a pass over the kept starts makes no
/// more of them: asked to stop after the first of two, one runs and the other stays kept.
#[test]
fn kept_starts_stop_being_made_once_the_daemon_stops() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let provided = (*wf.shared_flows()).clone();
    let stop = Arc::new(Mutex::new(false));
    let asked = stop.clone();
    wf.set_kept_starts_stopping(Arc::new(move || *asked.lock().unwrap()));
    // The daemon is asked to stop as the first start is made.
    let first = stop.clone();
    wf.on_held_start_for_tests(Arc::new(move |point: &str, _: &str| {
        if point == "before_start" {
            *first.lock().unwrap() = true;
        }
    }));
    wf.set_shared_flows(not_fetched());
    kept_start_in(&wf, "a", "person-request", "local:test");
    kept_start_in(&wf, "b", "person-request", "local:test");
    wf.set_shared_flows(provided);
    assert_eq!(held_lines(&h), Vec::<String>::new());
    assert_eq!(sample_runs_and_kept(&h), (1, 1));
}
