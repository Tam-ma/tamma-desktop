//! Shared local flows: `project.repos.discover` runs from its shipped definition, its steps
//! take the flow's parameters, and its events carry the flow id and version, counts and
//! repository identities only (never a folder or a name taken from one).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::{git, Harness};
use serde_json::json;
use tamma_git::repos::FoundRepo;
use tamma_workflows::engine::StageDef;
use tamma_workflows::shared_flows::{
    load, outcome, primitive, shared_flow, FlowStamp, FlowVersion, OnGone, RecordSummary,
    RepoRegistry, DISABLED_EVENT, FOUND_EVENT, REPOS_DISCOVER, REPOS_EVENT,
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
        json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": trigger, "wait": wait}),
        "local:test",
    )
    .unwrap()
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
    // The flow's depth (3) and skip list (`node_modules`) decided what was found.
    assert_eq!(rels, &["services/api", "web"]);
    assert_eq!(*on_gone, OnGone::MarkMissing);
    // The run pinned the version that loaded, and every event carries it in full.
    let loaded = shared_flow(REPOS_DISCOVER).unwrap().version.to_string();
    assert_eq!(loaded, "1.0.0");
    assert_eq!(stamp.flow_id, REPOS_DISCOVER);
    assert_eq!(stamp.flow_version.as_deref(), Some(loaded.as_str()));
    assert_eq!(stamp.trigger.as_deref(), Some("project-added"));

    let reported = h.events_of(REPOS_EVENT);
    assert_eq!(reported.len(), 1);
    let e = &reported[0];
    assert_eq!(e["flowId"], REPOS_DISCOVER);
    assert_eq!(e["flowVersion"], loaded.as_str());
    let found = h.events_of(FOUND_EVENT);
    assert_eq!(
        (
            found[0]["flowId"].as_str(),
            found[0]["flowVersion"].as_str()
        ),
        (Some(REPOS_DISCOVER), Some(loaded.as_str()))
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
    assert_eq!(out["outputs"]["find"]["found"], 2, "{out}");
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
    let wf = h.open();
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
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    wf.set_repo_registry(Arc::new(Recorded {
        refuse: true,
        ..Recorded::default()
    }));
    // The step's error ends the run (the reply may carry it).
    let _ = wf.shared_flow_run(
        json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": "project-added", "wait": true}),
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
                "definition_id": REPOS_DISCOVER,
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
fn a_version_this_engine_cannot_run_turns_the_flow_off_and_says_which() {
    let h = harness();
    let wf = h.open();
    let shipped = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("flows/project.repos.discover/1.0.0.json"),
    )
    .unwrap();
    let mut newer: serde_json::Value = serde_json::from_str(&shipped).unwrap();
    newer["version"] = json!("2.0.0");
    newer["requires"]["engine"] = json!(">=3");
    let newer = newer.to_string();
    let flows = load(&[(REPOS_DISCOVER, &shipped), (REPOS_DISCOVER, &newer)]);
    let refused = wf
        .shared_flow_run_in(
            &flows,
            json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(refused.stable_code(), Some("WORKFLOW.SHARED_FLOW.DISABLED"));
    let off = h.events_of(DISABLED_EVENT);
    assert_eq!(off.len(), 1);
    assert_eq!(off[0]["flowId"], REPOS_DISCOVER);
    assert_eq!(off[0]["flowVersion"], "2.0.0");
    assert_eq!(
        off[0]["reason"],
        "project.repos.discover 2.0.0 needs engine >=3; this engine is 2"
    );
}

#[test]
fn a_flow_whose_definition_did_not_load_is_off_and_says_why() {
    let h = harness();
    let wf = h.open();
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
fn every_shipped_definition_matches_the_format_schema_and_its_file() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("flows");
    let read = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let schema = read(&dir.join("shared-flow.schema.json"));
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if name == "shared-flow.schema.json" {
            continue;
        }
        // Every version is its own file: `flows/<id>/<major.minor.patch>.json`.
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
        // New runs use the highest version the app ships.
        assert_eq!(
            Some(shared_flow(&name).unwrap().version),
            versions.into_iter().max()
        );
    }
    assert!(checked >= 1);
    // The schema refuses what the loader refuses.
    let mut bad = read(&dir.join("project.repos.discover/1.0.0.json"));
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
            "stages": [{"kind": "action", "stage_id": "report", "action": "repos.report", "params": {}}],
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
    // Each step of the shipped flow, with its primitive.
    let steps: Vec<_> = shared_flow(REPOS_DISCOVER)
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
            let said = out["outputs"][stage_id]["outcome"].as_str().unwrap();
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
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    check(&run(&wf, "person-request"));
    // A search that cannot run: failed, skipped, failed.
    let h = Harness::new();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    check(&run(&wf, "person-request"));
    // Every outcome the primitives list was given, but a limited search: no test project is
    // large or slow enough to reach the shipped flow's limits. The report's branch for it is
    // the same `outcome::LIMITED` the list holds.
    let listed: std::collections::BTreeSet<_> = steps
        .iter()
        .flat_map(|(_, p)| p.outcomes.iter().map(move |o| (p.id, (*o).to_owned())))
        .collect();
    let missing: Vec<_> = listed.difference(&given).collect();
    assert_eq!(missing, [&("repos.report", outcome::LIMITED.to_owned())]);
}

#[test]
fn only_triggers_the_flow_declares_start_it_with_their_rules() {
    let h = harness();
    let root = project(&h);
    let (wf, _) = open(&h, &root, false);
    let refused = wf
        .shared_flow_run(
            json!({"flow_id": REPOS_DISCOVER, "project_id": "proj", "trigger": "schedule"}),
            "local:test",
        )
        .unwrap_err();
    assert!(refused.message.contains("trigger"), "{}", refused.message);
    assert!(wf
        .shared_flow_run(
            json!({"flow_id": "no.such.flow", "project_id": "proj", "trigger": "project-added"}),
            "local:test",
        )
        .is_err());

    let first = run(&wf, "project-added");
    // `project-opened` skips a run that completed in the last 600 s (the flow's rule), and
    // says so with that run's status...
    let again = run(&wf, "project-opened");
    assert_eq!(again["skipped"], true);
    assert_eq!(again["reason"], "recent");
    assert_eq!(again["status"], "completed");
    assert_eq!(again["workflow_id"], first["workflow_id"]);
    // ...and a person's request has no such rule.
    assert_eq!(run(&wf, "person-request")["skipped"], false);
    h.clock.advance(601_000);
    assert_eq!(run(&wf, "project-opened")["skipped"], false);
}

#[test]
fn a_removed_project_starts_nothing() {
    let h = harness();
    let wf = h.open();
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
    let wf = h.open();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(root.clone()))));
    let out = run(&wf, "project-added");
    assert_eq!(out["outputs"]["report"]["reason"], "no_registry", "{out}");
    let report = &h.events_of(REPOS_EVENT)[0];
    assert_eq!(report["outcome"], "failed");
    assert_eq!(report["reason"], "no_registry");
}

/// The reason the report gives when the start finds the project at its folder and every later
/// look finds `later` instead. Checks the step's output and the event say the same.
fn reason_when(h: &Harness, later: Option<PathBuf>) -> serde_json::Value {
    let root = project(h);
    let wf = h.open();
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
    assert_eq!(out["outputs"]["report"]["outcome"], "failed", "{out}");
    assert_eq!(out["outputs"]["report"]["reason"], event["reason"]);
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
