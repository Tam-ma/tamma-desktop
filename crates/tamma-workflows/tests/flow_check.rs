//! `tamma flow check`: the checks a folder of flow definitions passes before it is deployed
//! (#962 W0). Every flow here is a made-up sample written for these tests.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};
use tamma_workflows::flow_tooling::{
    self, check, needed_bump, Against, Bump, Finding, Report, MAX_VERSION_BYTES,
};
use tamma_workflows::shared_flows::{load, SharedFlow, ENGINE_API_VERSION};

/// A sample flow: report only, with one trigger.
fn sample(id: &str, version: &str) -> Value {
    json!({
        "id": id,
        "version": version,
        "requires": {"engine": ">=1"},
        "title": "Sample",
        "description": "A made-up flow for a test.",
        "triggers": {"person-request": {}},
        "stages": [{"kind": "action", "stage_id": "report", "action": "repos.report", "params": {}}],
    })
}

fn find_step(params: Value) -> Value {
    json!({"kind": "action", "stage_id": "find", "action": "repos.find", "params": params})
}

fn find_params() -> Value {
    json!({"roots": ["."], "max_depth": 2, "skip": [".*"], "skip_case": "platform",
           "descend_into_repos": false, "max_entries": 100, "deadline_ms": 500})
}

fn write(dir: &Path, id: &str, version: &str, doc: &Value) {
    write_bytes(dir, id, version, &serde_json::to_vec_pretty(doc).unwrap());
}

fn write_bytes(dir: &Path, id: &str, version: &str, bytes: &[u8]) {
    let folder = dir.join(id);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(format!("{version}.json")), bytes).unwrap();
}

fn run(dirs: &[&Path], against: &[Against]) -> Report {
    check(dirs, against).unwrap()
}

fn codes(report: &Report) -> Vec<&'static str> {
    report.findings.iter().map(|f| f.code).collect()
}

fn only(report: &Report) -> &Finding {
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    &report.findings[0]
}

#[test]
fn a_good_folder_has_no_findings_and_names_each_version_with_its_hash() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut two = sample("sample.two", "1.0.0");
    two["stages"] = json!([find_step(find_params())]);
    write(dir.path(), "sample.two", "1.0.0", &two);
    let report = run(&[dir.path()], &[]);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    assert_eq!(report.checked.len(), 2);
    assert_eq!(report.checked[0].id, "sample.one");
    assert_eq!(report.checked[0].version, "1.0.0");
    assert_eq!(report.checked[0].sha256.len(), 64);
}

#[test]
fn a_file_must_sit_at_its_id_and_version() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.other", "1.0.0"),
    );
    write(
        dir.path(),
        "sample.two",
        "1.0.1",
        &sample("sample.two", "1.0.0"),
    );
    write(
        dir.path(),
        "sample.three",
        "v1",
        &sample("sample.three", "1.0.0"),
    );
    std::fs::write(dir.path().join("loose.json"), b"{}").unwrap();
    let report = run(&[dir.path()], &[]);
    assert_eq!(codes(&report), ["path", "path", "path", "path"]);
    // A file that was skipped is never listed as checked.
    assert!(report.checked.is_empty(), "{:?}", report.checked);
}

#[test]
fn json_that_does_not_parse_and_an_oversize_file_are_findings() {
    let dir = tempfile::tempdir().unwrap();
    write_bytes(dir.path(), "sample.one", "1.0.0", b"{ not json");
    let mut big = sample("sample.two", "1.0.0");
    big["description"] = json!("x".repeat(MAX_VERSION_BYTES));
    write(dir.path(), "sample.two", "1.0.0", &big);
    let report = run(&[dir.path()], &[]);
    assert_eq!(codes(&report), ["json", "size"]);
    assert!(report.checked.is_empty());
}

#[test]
fn the_format_schema_is_checked_with_a_pointer_and_never_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let mut bad = sample("sample.one", "1.0.0");
    bad["title"] = json!("");
    bad["secret_words"] = json!("do-not-print-me");
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    assert!(
        codes(&report).iter().all(|c| *c == "schema"),
        "{:?}",
        report.findings
    );
    assert!(report
        .findings
        .iter()
        .any(|f| f.at.as_deref() == Some("/title")));
    let out = serde_json::to_string(&report).unwrap();
    assert!(!out.contains("do-not-print-me"), "{out}");
    assert!(report.checked.is_empty());
}

/// For each finding code that can see a value: a definition, as text, that gives it, with a
/// sentinel word at the value the check looked at.
fn sentinels() -> Vec<(&'static str, String, &'static str)> {
    let edited = |id: &str, edit: &dyn Fn(&mut Value)| {
        let mut d = sample(id, "1.0.0");
        edit(&mut d);
        d.to_string()
    };
    let find_with = |field: &'static str, v: Value| {
        move |d: &mut Value| {
            let mut params = find_params();
            params[field] = v.clone();
            d["stages"] = json!([find_step(params)]);
        }
    };
    vec![
        ("json", r#"{"title": "zqjson" "#.to_owned(), "zqjson"),
        ("json", r#"{"zqkey": 1, "zqkey": 2}"#.to_owned(), "zqkey"),
        ("path", edited("sample.zqpath", &|_| {}), "zqpath"),
        (
            "schema",
            edited("sample.x", &|d| d["title"] = json!(["zqschema"])),
            "zqschema",
        ),
        (
            "action",
            edited("sample.x", &|d| {
                d["stages"][0]["action"] = json!("zqaction.go")
            }),
            "zqaction",
        ),
        (
            "inputs",
            edited("sample.x", &find_with("skip_case", json!("zqinputs"))),
            "zqinputs",
        ),
        (
            "inputs",
            edited("sample.x", &find_with("roots", json!(["/zqroot"]))),
            "zqroot",
        ),
        (
            "inputs",
            edited("sample.x", &find_with("zqparam", json!(1))),
            "zqparam",
        ),
        (
            "floor",
            edited("sample.x", &find_with("max_entries", json!(987_654_321))),
            "987654321",
        ),
        (
            "unreadable",
            edited("sample.x", &|d| {
                d["requires"]["engine"] = json!(">=98765432109")
            }),
            "98765432109",
        ),
        (
            "trigger",
            edited("sample.x", &|d| d["triggers"] = json!({"zqtrigger": {}})),
            "zqtrigger",
        ),
        (
            "outcome",
            edited("sample.x", &|d| {
                d["triggers"]["project-opened"] =
                    json!({"skip_if_completed_within_secs": 60, "outcomes": ["zqoutcome"]});
            }),
            "zqoutcome",
        ),
        (
            "step_twice",
            edited("sample.x", &|d| {
                d["stages"][0]["stage_id"] = json!("zqstep");
                let step = d["stages"][0].clone();
                d["stages"] = json!([step.clone(), step]);
            }),
            "zqstep",
        ),
        (
            "flow_undeclared",
            edited("sample.x", &|d| {
                d["stages"][0]["params"] = json!({"flow": "sample.zqflow"})
            }),
            "zqflow",
        ),
    ]
}

#[test]
fn no_finding_and_no_loader_reason_quotes_the_value_it_refused() {
    for (code, text, word) in sentinels() {
        let dir = tempfile::tempdir().unwrap();
        write_bytes(dir.path(), "sample.x", "1.0.0", text.as_bytes());
        let report = run(&[dir.path()], &[]);
        assert!(
            codes(&report).contains(&code),
            "{code}: {:?}",
            report.findings
        );
        let out = serde_json::to_string(&report).unwrap();
        assert!(!out.contains(word), "{code}: {out}");
        let loaded = load(&[("sample.x", &text)]);
        let off = format!("{:?}", loaded.broken("sample.x").unwrap());
        // A loader reason may name a step by its id (#954's step rules), and quote nothing else.
        let off = off.replace(&format!("step {word}: "), "step <id>: ");
        assert!(!off.contains(word), "{code}: {off}");
    }
}

#[test]
fn a_key_given_twice_is_refused_by_both_at_any_depth() {
    let good = sample("sample.one", "1.0.0").to_string();
    for (one, two) in [
        (r#""title":"Sample""#, r#""title":"Other","title":"Sample""#),
        (r#""engine":">=1""#, r#""engine":">=1","engine":">=1""#),
        (r#""params":{}"#, r#""params":{},"params":{}"#),
    ] {
        let text = good.replace(one, two);
        assert_ne!(text, good);
        let dir = tempfile::tempdir().unwrap();
        write_bytes(dir.path(), "sample.one", "1.0.0", text.as_bytes());
        let report = run(&[dir.path()], &[]);
        assert_eq!(only(&report).code, "json");
        let reason = &load(&[("sample.one", &text)])
            .broken("sample.one")
            .unwrap()
            .reason
            .clone();
        assert!(reason.contains("gives a key twice"), "{reason}");
    }
    // Every kind of value reads as before.
    let text = r#"{"a":[null,true,-1,2,1.5,"x",{"b":{}}]}"#;
    assert_eq!(
        flow_tooling::parse_json(text.as_bytes()).unwrap(),
        serde_json::from_str::<Value>(text).unwrap()
    );
}

#[test]
fn params_every_search_refuses_are_refused_by_both() {
    let catalog = flow_tooling::catalog();
    let find = catalog["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "repos.find")
        .unwrap();
    let schema = jsonschema::validator_for(&find["inputs"]).unwrap();
    let refuse = [
        ("roots", json!(["/etc"]), "/stages/0/params/roots/0"),
        ("roots", json!([".", "../x"]), "/stages/0/params/roots/1"),
        ("roots", json!(["a/../.."]), "/stages/0/params/roots/0"),
        ("roots", json!(["C:/x"]), "/stages/0/params/roots/0"),
        ("roots", json!([""]), "/stages/0/params/roots/0"),
        ("roots", json!([".", "src/"]), "/stages/0/params/roots/1"),
        ("roots", json!(["a\u{0}"]), "/stages/0/params/roots/0"),
        ("roots", json!([]), "/stages/0/params/roots"),
        ("skip", json!(["a/b"]), "/stages/0/params/skip/0"),
        ("skip", json!(["a\\b"]), "/stages/0/params/skip/0"),
        ("skip", json!([""]), "/stages/0/params/skip/0"),
        ("skip", json!(["a\u{0}"]), "/stages/0/params/skip/0"),
    ];
    for (field, v, at) in &refuse {
        let mut params = find_params();
        params[field] = v.clone();
        let asked: tamma_git::repos::FindParams = serde_json::from_value(params.clone()).unwrap();
        assert!(asked.refused().is_some(), "the search takes {v}");
        let mut bad = sample("sample.one", "1.0.0");
        bad["stages"] = json!([find_step(params)]);
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "sample.one", "1.0.0", &bad);
        let report = run(&[dir.path()], &[]);
        let f = only(&report);
        assert_eq!((f.code, f.at.as_deref()), ("inputs", Some(*at)), "{v}");
        let loaded = load(&[("sample.one", &bad.to_string())]);
        assert!(loaded.broken("sample.one").is_some(), "{v}");
    }
    for (field, v) in [
        (
            "roots",
            json!([".", "web", "a/b", ".hidden", "..odd", "./x"]),
        ),
        ("skip", json!([".*", "node_modules", "a b"])),
        ("skip", json!([])),
    ] {
        let mut params = find_params();
        params[field] = v.clone();
        let asked: tamma_git::repos::FindParams = serde_json::from_value(params.clone()).unwrap();
        assert_eq!(asked.refused(), None, "{v}");
        assert!(schema.is_valid(&params), "{v}");
    }
}

#[test]
fn only_so_many_problems_are_listed_and_the_rest_are_said_to_exist() {
    let with = |n: usize| {
        let mut bad = sample("sample.one", "1.0.0");
        bad["stages"] = (0..n).map(|_| json!({"kind": 1})).collect();
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "sample.one", "1.0.0", &bad);
        run(&[dir.path()], &[])
    };
    let many = with(flow_tooling::MAX_PROBLEMS + 5);
    assert_eq!(many.findings.len(), flow_tooling::MAX_PROBLEMS + 1);
    assert_eq!(many.findings.last().unwrap().code, "more");
    assert!(!codes(&with(2)).contains(&"more"));
}

#[test]
fn an_against_folder_of_another_shape_is_an_error_never_nothing_published() {
    let new = tempfile::tempdir().unwrap();
    write(
        new.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let one = sample("sample.one", "1.0.0");
    // A store's channel folder: an index beside `flows/<id>/`.
    let store = tempfile::tempdir().unwrap();
    write(&store.path().join("flows"), "sample.one", "1.0.0", &one);
    std::fs::write(store.path().join("index.json"), b"{}").unwrap();
    // One level too high: `published/` holding `shared/`.
    let high = tempfile::tempdir().unwrap();
    write(&high.path().join("shared"), "sample.one", "1.0.0", &one);
    // The same with nothing in it yet but a `.gitkeep`.
    let high_empty = tempfile::tempdir().unwrap();
    std::fs::create_dir(high_empty.path().join("shared")).unwrap();
    std::fs::write(high_empty.path().join("shared/.gitkeep"), b"").unwrap();
    // One level too deep: the folder of one flow.
    let deep = tempfile::tempdir().unwrap();
    write(deep.path(), "sample.one", "1.0.0", &one);
    // A file name that only looks right.
    let odd = tempfile::tempdir().unwrap();
    write(
        odd.path(),
        "sample.one",
        "1.1.0",
        &sample("sample.one", "1.1.0"),
    );
    std::fs::write(odd.path().join("sample.one/1.0.0.JSON"), one.to_string()).unwrap();
    for (dir, stray) in [
        (store.path().to_owned(), "flows/sample.one"),
        (high.path().to_owned(), "shared/sample.one"),
        (high_empty.path().to_owned(), "shared"),
        (deep.path().join("sample.one"), "1.0.0.json"),
        (odd.path().to_owned(), "sample.one/1.0.0.JSON"),
    ] {
        let err = check(&[new.path()], &[Against::Folder(dir)])
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!(": {stray} is not")), "{stray}: {err}");
        assert!(!err.contains("made-up"), "{err}");
    }
}

#[cfg(unix)]
#[test]
fn a_linked_flow_folder_is_a_finding_as_the_loader_passes_it_over() {
    let real = tempfile::tempdir().unwrap();
    write(
        real.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(
        real.path().join("sample.one"),
        dir.path().join("sample.one"),
    )
    .unwrap();
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!((f.code, f.file.as_deref()), ("path", Some("sample.one")));
    assert!(tamma_workflows::shared_flows::load_dir(dir.path())
        .flows
        .is_empty());
}

#[test]
fn a_made_up_key_is_never_repeated_in_a_pointer() {
    // A secret pasted as a key: the pointer stops at its parent.
    let secret = format!("sk-{}", "Zq9".repeat(12));
    let dir = tempfile::tempdir().unwrap();
    let mut bad = sample("sample.one", "1.0.0");
    bad["triggers"] = json!({ secret.clone(): {"extra": 1} });
    bad["requires"]["flows"] = json!({ secret.clone(): 7 });
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let at: Vec<_> = report
        .findings
        .iter()
        .filter_map(|f| f.at.as_deref())
        .collect();
    assert_eq!(at, ["/requires/flows", "/triggers"]);
    assert!(codes(&report).iter().all(|c| *c == "schema"));
}

#[test]
fn an_unknown_action_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"][0]["action"] = json!("repos.delete_everything");
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "action");
    assert_eq!(f.at.as_deref(), Some("/stages/0/action"));
}

#[test]
fn params_an_action_does_not_take_are_refused_by_its_inputs_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut params = find_params();
    params["follow_symlinks"] = json!(true);
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"] = json!([find_step(params)]);
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    assert_eq!(codes(&report), ["inputs"]);
    assert_eq!(report.findings[0].at.as_deref(), Some("/stages/0/params"));
}

#[test]
fn a_flow_cannot_loosen_a_code_floor() {
    let dir = tempfile::tempdir().unwrap();
    let floors = tamma_git::repos::FLOORS;
    let mut params = find_params();
    params["max_entries"] = json!(u64::from(floors.entries) + 1);
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"] = json!([find_step(params)]);
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "floor");
    assert_eq!(f.at.as_deref(), Some("/stages/0/params/max_entries"));
    assert_eq!(f.needs.as_deref(), Some(&*format!("<={}", floors.entries)));

    // At the floor is fine: a flow may ask for as much as the floor, never more.
    let mut params = find_params();
    params["max_entries"] = json!(floors.entries);
    params["max_depth"] = json!(floors.depth);
    params["deadline_ms"] = json!(floors.deadline_ms);
    let mut ok = sample("sample.one", "1.0.0");
    ok["stages"] = json!([find_step(params)]);
    write(dir.path(), "sample.one", "1.0.0", &ok);
    assert!(run(&[dir.path()], &[]).findings.is_empty());
}

#[test]
fn the_app_loader_refuses_a_loosened_floor_too() {
    let mut params = find_params();
    params["max_depth"] = json!(tamma_git::repos::FLOORS.depth + 1);
    let mut doc = sample("sample.one", "1.0.0");
    doc["stages"] = json!([find_step(params)]);
    let text = doc.to_string();
    let loaded = load(&[("sample.one", &text)]);
    let why = &loaded.broken("sample.one").unwrap().reason;
    assert!(why.contains("max_depth") && why.contains("floor"), "{why}");
}

#[test]
fn a_trigger_counts_only_outcomes_the_last_step_gives() {
    let dir = tempfile::tempdir().unwrap();
    let mut bad = sample("sample.one", "1.0.0");
    bad["triggers"] = json!({"project-opened":
        {"skip_if_completed_within_secs": 60, "outcomes": ["unchanged", "exploded"]}});
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "outcome");
    assert_eq!(f.at.as_deref(), Some("/triggers/project-opened/outcomes/1"));
}

#[test]
fn a_definition_for_a_newer_engine_is_named_with_what_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let mut newer = sample("sample.one", "1.0.0");
    let need = ENGINE_API_VERSION + 1;
    newer["requires"]["engine"] = json!(format!(">={need}"));
    // A newer engine may read what this one cannot: nothing past `requires` is checked.
    newer["stages"] = json!([{"kind": "parallel", "branches": []}]);
    write(dir.path(), "sample.one", "1.0.0", &newer);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "engine_too_new");
    assert_eq!(f.needs.as_deref(), Some(&*format!(">={need}")));
}

#[test]
fn the_declared_engine_must_cover_every_feature_the_flow_uses() {
    let doc = sample("sample.one", "1.0.0");
    let mut features = BTreeMap::new();
    features.insert("kind:action".to_owned(), 1);
    features.insert("action:repos.report".to_owned(), 3);
    assert_eq!(flow_tooling::min_engine_with(&features, &doc), 3);
    features.insert("action:repos.report".to_owned(), 1);
    assert_eq!(flow_tooling::min_engine_with(&features, &doc), 1);
    // Every feature this engine has is at most its own version, and the catalog says so.
    let catalog = flow_tooling::catalog();
    let listed = catalog["engine"]["features"].as_object().unwrap();
    assert!(listed.contains_key("kind:action"));
    for p in tamma_workflows::shared_flows::PRIMITIVES
        .iter()
        .chain(&tamma_workflows::shared_flows::WORKTREE_PRIMITIVES)
    {
        let v = listed[&format!("action:{}", p.id)].as_u64().unwrap();
        assert!(v >= 1 && v <= u64::from(ENGINE_API_VERSION));
    }
    for t in tamma_workflows::shared_flows::TRIGGERS {
        assert_eq!(listed[&format!("trigger:{}", t.id)], json!(t.since));
        assert!(t.since >= 1 && t.since <= ENGINE_API_VERSION);
    }
}

#[test]
fn a_trigger_newer_than_the_declared_engine_is_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut features = flow_tooling::features();
    features.insert("trigger:person-request".to_owned(), 2);
    let report = flow_tooling::check_with_features(&[dir.path()], &[], &features).unwrap();
    let f = only(&report);
    assert_eq!(
        (f.code, f.needs.as_deref()),
        ("engine_too_low", Some(">=2"))
    );
}

#[test]
fn a_built_in_workflows_id_is_a_finding_and_the_loader_refuses_it_too() {
    let dir = tempfile::tempdir().unwrap();
    let taken = sample("adl.plan", "1.0.0");
    write(dir.path(), "adl.plan", "1.0.0", &taken);
    let report = run(&[dir.path()], &[]);
    assert_eq!(only(&report).code, "built_in");
    assert!(report.checked.is_empty());
    assert!(load(&[("adl.plan", &taken.to_string())])
        .broken("adl.plan")
        .is_some());
}

/// Every id the engine lists, it can also look up.
#[test]
fn every_listed_built_in_id_has_a_definition() {
    let ids = tamma_workflows::engine::definition_ids();
    assert!(!ids.is_empty());
    for id in ids {
        // The status answer's other name gives its definition, under its own id.
        assert!(tamma_workflows::engine::definition(&id).is_some(), "{id}");
    }
}

/// The ids the catalog lists as built in are the ones refused, by the check and by the loader.
#[test]
fn every_id_the_catalog_lists_as_built_in_is_refused_by_both() {
    let catalog = flow_tooling::catalog();
    let ids: Vec<&str> = catalog["built_in"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "sorted: {ids:?}");
    // One of each kind: a workflow, and the status answer's two names.
    for id in [
        "adl.plan",
        tamma_workflows::status_answer::DEFINITION_ID,
        tamma_workflows::status_answer::DEFINITION_ALIAS,
    ] {
        assert!(ids.contains(&id), "{id}: {ids:?}");
    }
    let prefixes: Vec<&str> = catalog["built_in_prefixes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        prefixes.contains(&tamma_workflows::engine::CLOUD_PREFIX),
        "{prefixes:?}"
    );
    // Any cloud playbook id under `tamma-ai.` is reserved as built in too.
    for cloud_id in ["tamma-ai.issue-to-pr", "tamma-ai.custom-audit"] {
        let dir = tempfile::tempdir().unwrap();
        let taken = sample(cloud_id, "1.0.0");
        write(dir.path(), cloud_id, "1.0.0", &taken);
        assert_eq!(
            only(&run(&[dir.path()], &[])).code,
            "built_in",
            "{cloud_id}"
        );
        assert_eq!(
            load(&[(cloud_id, &taken.to_string())])
                .broken(cloud_id)
                .unwrap()
                .reason,
            format!("{cloud_id} is the id of a workflow built into Tamma")
        );
    }
    for d in tamma_workflows::engine::catalog() {
        assert!(ids.contains(&d.id.as_str()), "{}", d.id);
    }
    for id in ids {
        let dir = tempfile::tempdir().unwrap();
        let taken = sample(id, "1.0.0");
        write(dir.path(), id, "1.0.0", &taken);
        assert_eq!(only(&run(&[dir.path()], &[])).code, "built_in", "{id}");
        assert_eq!(
            load(&[(id, &taken.to_string())]).broken(id).unwrap().reason,
            format!("{id} is the id of a workflow built into Tamma")
        );
    }
}

#[test]
fn an_unknown_triggers_outcomes_are_not_looked_at_so_its_name_is_never_shown() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["triggers"] = json!({"project-opend":
        {"skip_if_completed_within_secs": 600, "outcomes": ["no-such-outcome"]}});
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!((f.code, f.at.as_deref()), ("trigger", Some("/triggers")));
}

#[test]
fn a_well_formed_trigger_nothing_fires_is_refused_by_both() {
    let known = "one of project-added, project-opened, person-request, workflow-checkout, \
                 thread-checkout, run-ended, chat-request, overview-request, load-leftovers, \
                 heavy-hold, status-request, coding-task";
    for name in ["project-opend", "future-trigger"] {
        let mut bad = sample("sample.one", "1.0.0");
        bad["triggers"] = json!({"person-request": {}, name: {}});
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "sample.one", "1.0.0", &bad);
        let report = run(&[dir.path()], &[]);
        let f = only(&report);
        assert_eq!((f.code, f.at.as_deref()), ("trigger", Some("/triggers")));
        assert_eq!(f.needs.as_deref(), Some(known));
        let loaded = load(&[("sample.one", &bad.to_string())]);
        assert!(loaded.flow("sample.one").is_none());
        assert_eq!(
            loaded.broken("sample.one").unwrap().reason,
            format!("a trigger has a name that nothing fires, at /triggers (needs {known})")
        );
    }
    let catalog = flow_tooling::catalog();
    let listed: Vec<&str> = catalog["triggers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed,
        [
            "project-added",
            "project-opened",
            "person-request",
            "workflow-checkout",
            "thread-checkout",
            "run-ended",
            "chat-request",
            "overview-request",
            "load-leftovers",
            "heavy-hold",
            "status-request",
            "coding-task"
        ]
    );
}

#[test]
fn an_empty_folder_is_valid_to_check_and_to_compare_against() {
    let empty = tempfile::tempdir().unwrap();
    let report = run(&[empty.path()], &[Against::Folder(empty.path().to_owned())]);
    assert!(report.findings.is_empty() && report.checked.is_empty());
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let report = run(&[dir.path()], &[Against::Folder(empty.path().to_owned())]);
    assert!(report.findings.is_empty());
}

#[test]
fn against_folders_are_merged_so_moving_a_flow_between_them_is_no_change() {
    let (shared, local) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        shared.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        local.path(),
        "sample.two",
        "1.0.0",
        &sample("sample.two", "1.0.0"),
    );
    // After: both in shared, local empty.
    let (new_shared, new_local) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        new_shared.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        new_shared.path(),
        "sample.two",
        "1.0.0",
        &sample("sample.two", "1.0.0"),
    );
    let against = [
        Against::Folder(shared.path().to_owned()),
        Against::Folder(local.path().to_owned()),
    ];
    let report = run(&[new_shared.path(), new_local.path()], &against);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    // Dropping one is still `removed`, wherever it was.
    std::fs::remove_dir_all(new_shared.path().join("sample.two")).unwrap();
    let report = run(&[new_shared.path(), new_local.path()], &against);
    assert_eq!(codes(&report), ["removed"]);
}

/// A sample flow whose only step starts another flow (a param the inputs schema of every
/// action today refuses, so `inputs` is found as well).
fn starter(requires_flows: Value) -> Value {
    let mut d = sample("sample.starter", "1.0.0");
    d["requires"]["flows"] = requires_flows;
    d["stages"] = json!([{"kind": "action", "stage_id": "go", "action": "repos.report",
                          "params": {"flow": "sample.one"}}]);
    d
}

#[test]
fn a_flow_started_by_a_step_must_be_declared_in_requires_flows() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(dir.path(), "sample.starter", "1.0.0", &starter(json!({})));
    let report = run(&[dir.path()], &[]);
    assert!(
        codes(&report).contains(&"flow_undeclared"),
        "{:?}",
        report.findings
    );
    let f = report
        .findings
        .iter()
        .find(|f| f.code == "flow_undeclared")
        .unwrap();
    assert_eq!(f.at.as_deref(), Some("/stages/0/params/flow"));

    write(
        dir.path(),
        "sample.starter",
        "1.0.0",
        &starter(json!({"sample.one": "^1.0"})),
    );
    let report = run(&[dir.path()], &[]);
    assert!(
        !codes(&report).contains(&"flow_undeclared"),
        "{:?}",
        report.findings
    );
    assert!(
        !codes(&report).contains(&"flow_range"),
        "{:?}",
        report.findings
    );
}

#[test]
fn a_required_range_must_match_a_version_here_or_in_against() {
    let dir = tempfile::tempdir().unwrap();
    let d = starter(json!({"sample.one": "^1.2.0"}));
    write(dir.path(), "sample.starter", "1.0.0", &d);
    write(
        dir.path(),
        "sample.one",
        "1.1.0",
        &sample("sample.one", "1.1.0"),
    );
    let report = run(&[dir.path()], &[]);
    let f = report
        .findings
        .iter()
        .find(|f| f.code == "flow_range")
        .unwrap();
    assert_eq!(f.at.as_deref(), Some("/requires/flows/sample.one"));
    // A published 1.2.3 in --against meets it.
    let before = tempfile::tempdir().unwrap();
    write(
        before.path(),
        "sample.one",
        "1.2.3",
        &sample("sample.one", "1.2.3"),
    );
    write(
        dir.path(),
        "sample.one",
        "1.2.3",
        &sample("sample.one", "1.2.3"),
    );
    let report = run(&[dir.path()], &[Against::Folder(before.path().to_owned())]);
    assert!(
        !codes(&report).contains(&"flow_range"),
        "{:?}",
        report.findings
    );
    // ^1.2 never takes 2.0.0.
    let dir2 = tempfile::tempdir().unwrap();
    write(dir2.path(), "sample.starter", "1.0.0", &d);
    write(
        dir2.path(),
        "sample.one",
        "2.0.0",
        &sample("sample.one", "2.0.0"),
    );
    assert!(codes(&run(&[dir2.path()], &[])).contains(&"flow_range"));
}

#[test]
fn a_required_flow_no_step_starts_is_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut d = sample("sample.starter", "1.0.0");
    d["requires"]["flows"] = json!({"sample.one": "^1.0.0"});
    write(dir.path(), "sample.starter", "1.0.0", &d);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "flow_unused");
    assert_eq!(f.at.as_deref(), Some("/requires/flows/sample.one"));
}

#[test]
fn requires_flows_is_an_object_of_ranges() {
    let dir = tempfile::tempdir().unwrap();
    for flows in [
        json!([{"id": "sample.one", "range": "^1.0"}]),
        json!({"sample.one": "1.0.0"}),
    ] {
        let mut d = sample("sample.starter", "1.0.0");
        d["requires"]["flows"] = flows.clone();
        write(dir.path(), "sample.starter", "1.0.0", &d);
        let report = run(&[dir.path()], &[]);
        assert_eq!(
            codes(&report)[0],
            "schema",
            "{flows}: {:?}",
            report.findings
        );
    }
}

#[test]
fn caret_ranges() {
    use tamma_workflows::shared_flows::{FlowRange, FlowVersion};
    let v = |s: &str| FlowVersion::try_from(s.to_owned()).unwrap();
    let r = |s: &str| FlowRange::try_from(s.to_owned()).unwrap();
    assert!(r("^1.2").matches(v("1.2.0")));
    assert!(r("^1.2").matches(v("1.9.4")));
    assert!(!r("^1.2").matches(v("1.1.9")));
    assert!(!r("^1.2").matches(v("2.0.0")));
    assert!(r("^1.2.3").matches(v("1.2.3")));
    assert!(!r("^1.2.3").matches(v("1.2.2")));
    assert!(r("^0.2").matches(v("0.2.5")));
    assert!(!r("^0.2").matches(v("0.3.0")));
    for text in ["^1.2", "^1.2.0", "^0.2.5"] {
        assert_eq!(String::from(r(text)), text);
    }
    for bad in ["1.2", "^1", "^01.2", "^1.2.3.4", ">=1.2", "^1.x", ""] {
        assert!(FlowRange::try_from(bad.to_owned()).is_err(), "{bad}");
    }
}

#[test]
fn an_id_in_two_folders_is_a_finding() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(
        a.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        b.path(),
        "sample.one",
        "1.1.0",
        &sample("sample.one", "1.1.0"),
    );
    let report = run(&[a.path(), b.path()], &[]);
    assert_eq!(codes(&report), ["duplicate"]);
    // The same version in both is the same single finding.
    write(
        b.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    std::fs::remove_file(b.path().join("sample.one/1.1.0.json")).unwrap();
    assert_eq!(codes(&run(&[a.path(), b.path()], &[])), ["duplicate"]);
}

fn flow(doc: &Value) -> SharedFlow {
    serde_json::from_value(doc.clone()).unwrap()
}

#[test]
fn the_bump_a_change_needs() {
    let old = {
        let mut d = sample("sample.one", "1.0.0");
        d["stages"] = json!([find_step(find_params()),
            {"kind": "action", "stage_id": "report", "action": "repos.report", "params": {}}]);
        d
    };
    let with = |f: &dyn Fn(&mut Value)| {
        let mut d = old.clone();
        f(&mut d);
        flow(&d)
    };
    let o = flow(&old);
    assert_eq!(
        needed_bump(&o, &with(&|d| d["title"] = json!("Other"))),
        Bump::Patch
    );
    assert_eq!(
        needed_bump(
            &o,
            &with(&|d| d["stages"][0]["params"]["max_depth"] = json!(1))
        ),
        Bump::Patch
    );
    assert_eq!(
        needed_bump(&o, &with(&|d| d["triggers"]["project-added"] = json!({}))),
        Bump::Minor
    );
    assert_eq!(
        needed_bump(
            &o,
            &with(&|d| {
                d["stages"].as_array_mut().unwrap().push(
                json!({"kind": "action", "stage_id": "again", "action": "repos.report", "params": {}})
            )
            })
        ),
        Bump::Minor
    );
    // Contract changes: a step id gone, a step's action changed, steps reordered, a trigger gone.
    assert_eq!(
        needed_bump(&o, &with(&|d| d["stages"][1]["stage_id"] = json!("tell"))),
        Bump::Major
    );
    assert_eq!(
        needed_bump(
            &o,
            &with(&|d| {
                d["stages"][1]["action"] = json!("repos.record");
                d["stages"][1]["params"] = json!({"on_gone": "forget"});
            })
        ),
        Bump::Major
    );
    assert_eq!(
        needed_bump(
            &o,
            &with(&|d| d["stages"].as_array_mut().unwrap().reverse())
        ),
        Bump::Major
    );
    assert_eq!(
        needed_bump(&o, &with(&|d| d["triggers"] = json!({"project-added": {}}))),
        Bump::Major
    );
    // Raising the engine it needs is at least minor; a flow it starts, too.
    assert_eq!(
        needed_bump(&o, &with(&|d| d["requires"]["engine"] = json!(">=2"))),
        Bump::Minor
    );
    assert_eq!(
        needed_bump(
            &o,
            &with(&|d| d["requires"]["flows"] = json!({"sample.two": "^1.0"}))
        ),
        Bump::Minor
    );

    // Engine-2 contract fields: deliverable, needs_project_folder, each_start_runs.
    let with_deliv = with(&|d| {
        d["requires"]["engine"] = json!(">=2");
        d["deliverable"] = json!("report");
    });
    assert_eq!(needed_bump(&o, &with_deliv), Bump::Minor);
    // Changing or removing deliverable alters the run's output shape -> Major.
    let deliv_changed = with(&|d| {
        d["requires"]["engine"] = json!(">=2");
        d["deliverable"] = json!("find");
    });
    assert_eq!(needed_bump(&with_deliv, &deliv_changed), Bump::Major);
    let deliv_removed = with(&|d| {
        d["requires"]["engine"] = json!(">=2");
    });
    assert_eq!(needed_bump(&with_deliv, &deliv_removed), Bump::Major);

    // Relaxing needs_project_folder (true -> false) is Minor; tightening (false -> true) is Major.
    let no_folder = with(&|d| {
        d["requires"]["engine"] = json!(">=2");
        d["needs_project_folder"] = json!(false);
    });
    assert_eq!(needed_bump(&o, &no_folder), Bump::Minor);
    assert_eq!(needed_bump(&no_folder, &deliv_removed), Bump::Major);

    // Changing each_start_runs on a kept trigger alters concurrency semantics -> Major.
    let each_start = with(&|d| {
        d["requires"]["engine"] = json!(">=2");
        d["triggers"]["person-request"] = json!({"each_start_runs": true});
    });
    assert_eq!(needed_bump(&deliv_removed, &each_start), Bump::Major);
    assert_eq!(needed_bump(&each_start, &deliv_removed), Bump::Major);
}

#[test]
fn each_start_runs_false_still_requires_engine_2() {
    let dir = tempfile::tempdir().unwrap();
    let mut doc = sample("sample.one", "1.0.0");
    doc["requires"]["engine"] = json!(">=1");
    doc["triggers"]["person-request"] = json!({"each_start_runs": false});
    write(dir.path(), "sample.one", "1.0.0", &doc);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(
        (f.code, f.needs.as_deref()),
        ("engine_too_low", Some(">=2"))
    );
}

#[test]
fn a_version_that_bumps_too_little_is_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut next = sample("sample.one", "1.0.1");
    next["stages"][0]["stage_id"] = json!("tell");
    write(dir.path(), "sample.one", "1.0.1", &next);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!((f.code, f.version.as_deref()), ("bump", Some("1.0.1")));
    assert_eq!(f.needs.as_deref(), Some("major"));

    // 2.0.0 is enough.
    std::fs::remove_file(dir.path().join("sample.one/1.0.1.json")).unwrap();
    next["version"] = json!("2.0.0");
    write(dir.path(), "sample.one", "2.0.0", &next);
    assert!(run(&[dir.path()], &[]).findings.is_empty());
}

#[test]
fn a_published_version_never_changes_or_goes_away() {
    let before = tempfile::tempdir().unwrap();
    write(
        before.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        before.path(),
        "sample.two",
        "1.0.0",
        &sample("sample.two", "1.0.0"),
    );
    let after = tempfile::tempdir().unwrap();
    let mut changed = sample("sample.one", "1.0.0");
    changed["title"] = json!("Edited in place");
    write(after.path(), "sample.one", "1.0.0", &changed);
    let against = [Against::Folder(before.path().to_owned())];
    let report = run(&[after.path()], &against);
    assert_eq!(codes(&report), ["changed", "removed"]);
    assert_eq!(report.findings[1].flow.as_deref(), Some("sample.two"));

    // Unchanged, the same folder passes against itself.
    assert!(run(&[before.path()], &against).findings.is_empty());
}

#[test]
fn a_new_version_below_the_newest_published_is_a_finding() {
    let before = tempfile::tempdir().unwrap();
    write(
        before.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        before.path(),
        "sample.one",
        "1.1.0",
        &sample("sample.one", "1.1.0"),
    );
    let after = tempfile::tempdir().unwrap();
    for v in ["1.0.0", "1.1.0", "1.0.1"] {
        write(after.path(), "sample.one", v, &sample("sample.one", v));
    }
    let report = run(
        &[after.path()],
        &[Against::Folder(before.path().to_owned())],
    );
    let f = only(&report);
    assert_eq!(
        (f.code, f.version.as_deref()),
        ("below_newest", Some("1.0.1"))
    );
}

#[test]
fn against_an_index_signed_or_bare_compares_hashes() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let good = run(&[dir.path()], &[]).checked[0].sha256.clone();
    let payload = |sha: &str| {
        json!({"schema": "tamma.flow-index.v1", "target": "desktop", "channel": "production",
               "seq": 3, "commit": "0", "flows": {"sample.one": {"source": "shared", "active": "1.0.0",
               "versions": {"1.0.0": {"path": "flows/sample.one/1.0.0.json", "sha256": sha,
               "size": 1, "requires": {"engine": ">=1"}}}}}})
    };
    let files = tempfile::tempdir().unwrap();
    let bare = files.path().join("bare.json");
    std::fs::write(&bare, payload(&"0".repeat(64)).to_string()).unwrap();
    let report = run(&[dir.path()], &[Against::Index(bare)]);
    assert_eq!(codes(&report), ["changed"]);

    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(payload(&good).to_string().as_bytes());
    let signed = files.path().join("index.json");
    std::fs::write(
        &signed,
        json!({"schema": "tamma.signed-flow-index.v1", "payload": encoded, "signatures": []})
            .to_string(),
    )
    .unwrap();
    assert!(run(&[dir.path()], &[Against::Index(signed)])
        .findings
        .is_empty());
}

#[test]
fn an_unreadable_folder_or_index_is_an_error_not_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    assert!(check(&[&dir.path().join("missing")], &[]).is_err());
    let index = dir.path().join("index.json");
    std::fs::write(&index, b"not json").unwrap();
    assert!(check(&[dir.path()], &[Against::Index(index.clone())]).is_err());
    std::fs::write(
        &index,
        json!({"schema": flow_tooling::SIGNED_INDEX_SCHEMA, "payload": "!!"}).to_string(),
    )
    .unwrap();
    assert!(check(&[dir.path()], &[Against::Index(index)]).is_err());
}

#[test]
fn the_checked_in_catalog_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("flows")
        .join(flow_tooling::CATALOG_FILE);
    let want = flow_tooling::catalog_text();
    if std::env::var_os("TAMMA_UPDATE_FLOW_CATALOG").is_some() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "{} is stale: run this test with TAMMA_UPDATE_FLOW_CATALOG=1",
        path.display()
    );
}

#[test]
fn the_catalog_has_the_agreed_shape_and_its_inputs_match_the_actions() {
    let catalog = flow_tooling::catalog();
    for field in [
        "source",
        "version",
        "actions",
        "built_in",
        "levels",
        "triggers",
        "flowFloors",
        "engine",
    ] {
        assert!(catalog.get(field).is_some(), "{field}");
    }
    assert_eq!(catalog["engine"]["baseline"], 1);
    assert_eq!(catalog["engine"]["current"], ENGINE_API_VERSION);
    let actions = callable(&catalog);
    assert_eq!(
        actions.len(),
        tamma_workflows::shared_flows::PRIMITIVES.len()
            + tamma_workflows::shared_flows::WORKTREE_PRIMITIVES.len()
    );
    for a in &actions {
        assert_eq!(
            keys(a),
            [
                "callable",
                "description",
                "floors",
                "group",
                "id",
                "inputs",
                "level",
                "matrix_action",
                "mutating",
                "outcomes",
                "roles",
                "title"
            ]
        );
        for (name, input) in a["inputs"]["properties"].as_object().into_iter().flatten() {
            assert!(input["description"].is_string(), "{name}");
        }
        // Every floor names a parameter the inputs schema has, with that maximum.
        for floor in a["floors"].as_array().unwrap() {
            let p = floor["param"].as_str().unwrap();
            assert_eq!(a["inputs"]["properties"][p]["maximum"], floor["max"], "{p}");
        }
    }
    // The inputs schema and the action's own parameter check agree on a sample.
    let find = actions.iter().find(|a| a["id"] == "repos.find").unwrap();
    let v = jsonschema::validator_for(&find["inputs"]).unwrap();
    assert!(v.is_valid(&find_params()));
    for field in find_params().as_object().unwrap().keys() {
        let mut less = find_params();
        less.as_object_mut().unwrap().remove(field);
        assert!(!v.is_valid(&less), "{field} is required");
    }
}

#[test]
fn a_step_id_used_twice_is_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    let mut bad = sample("sample.one", "1.0.0");
    let step = bad["stages"][0].clone();
    bad["stages"] = json!([step.clone(), step]);
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(f.code, "step_twice");
    assert_eq!(f.at.as_deref(), Some("/stages/1/stage_id"));
    // It was read and every check ran on it.
    assert_eq!(report.checked.len(), 1);
}

/// The app's loader and `check` both refuse `doc`, for the same format mismatch at `at`.
fn both_refuse(id: &str, doc: &Value, at: &str) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), id, "1.0.0", doc);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!((f.code, f.at.as_deref()), ("schema", Some(at)));
    let loaded = load(&[(id, &doc.to_string())]);
    assert!(loaded.flow(id).is_none(), "the loader took it");
    assert_eq!(
        loaded.broken(id).unwrap().reason,
        format!("it does not match the definition format, at {at}")
    );
}

#[test]
fn an_id_without_a_dot_is_refused_by_both() {
    both_refuse("sample", &sample("sample", "1.0.0"), "/id");
}

#[test]
fn an_empty_title_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["title"] = json!("");
    both_refuse("sample.one", &bad, "/title");
}

#[test]
fn an_empty_description_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["description"] = json!("");
    both_refuse("sample.one", &bad, "/description");
}

#[test]
fn an_empty_stage_id_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"][0]["stage_id"] = json!("");
    both_refuse("sample.one", &bad, "/stages/0/stage_id");
}

#[test]
fn a_trigger_name_outside_the_format_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["triggers"] = json!({"Project Opened": {}});
    both_refuse("sample.one", &bad, "/triggers");
}

#[test]
fn a_report_step_without_params_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"][0].as_object_mut().unwrap().remove("params");
    both_refuse("sample.one", &bad, "/stages/0/params");
}

#[test]
fn an_unknown_key_in_a_step_is_refused_by_both() {
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"][0]["parms"] = json!({});
    both_refuse("sample.one", &bad, "/stages/0");
}

#[test]
fn a_loader_reason_never_quotes_the_definition() {
    let secret = format!("sk-{}", "Zq9".repeat(12));
    let edits: [fn(&mut Value, &str); 8] = [
        |d, s| d["version"] = json!(s),
        |d, s| d["id"] = json!(format!("sample.{}", s.to_lowercase().replace("sk-", "x"))),
        |d, s| d["title"] = json!({ s: s }),
        |d, s| d["triggers"] = json!({ s: {} }),
        |d, s| d["requires"]["engine"] = json!(s),
        |d, s| d["stages"][0]["params"] = json!({ s: s }),
        |d, s| d["stages"][0]["action"] = json!(s),
        |d, s| {
            d["requires"]["engine"] = json!(">=99");
            d["version"] = json!(s);
        },
    ];
    for (i, edit) in edits.iter().enumerate() {
        let mut bad = sample("sample.one", "1.0.0");
        edit(&mut bad, &secret);
        let loaded = load(&[("sample.one", &bad.to_string())]);
        let off = loaded.broken("sample.one").unwrap();
        let said = format!("{:?} {}", off.version, off.reason).to_lowercase();
        assert!(!said.contains("zq9zq9"), "{i}: {said}");
    }
}

#[test]
fn a_feature_newer_than_the_declared_engine_is_a_finding() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut features = flow_tooling::features();
    features.insert("action:repos.report".to_owned(), 2);
    let report = flow_tooling::check_with_features(&[dir.path()], &[], &features).unwrap();
    let f = only(&report);
    assert_eq!(f.code, "engine_too_low");
    assert_eq!(f.needs.as_deref(), Some(">=2"));
}

#[test]
fn numbers_too_large_to_read_are_findings() {
    // The schema's patterns allow any number of digits; the app reads 32 bits.
    let dir = tempfile::tempdir().unwrap();
    let mut engine = sample("sample.one", "1.0.0");
    engine["requires"]["engine"] = json!(">=99999999999");
    write(dir.path(), "sample.one", "1.0.0", &engine);
    let report = run(&[dir.path()], &[]);
    assert_eq!(codes(&report), ["unreadable"]);
    // The version rules had no flow to compare, so not every check ran.
    assert!(report.checked.is_empty());

    let dir = tempfile::tempdir().unwrap();
    let d = starter(json!({"sample.one": "^99999999999.0"}));
    write(dir.path(), "sample.starter", "1.0.0", &d);
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    assert!(codes(&run(&[dir.path()], &[])).contains(&"unreadable"));
}

#[test]
fn a_whole_number_written_as_a_decimal_is_refused_by_both() {
    // JSON Schema counts 2.0 as an integer; the action cannot read it.
    let mut params = find_params();
    params["max_depth"] = json!(2.0);
    let mut bad = sample("sample.one", "1.0.0");
    bad["stages"] = json!([find_step(params)]);
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "sample.one", "1.0.0", &bad);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(
        (f.code, f.at.as_deref()),
        ("unreadable", Some("/stages/0/params"))
    );
    assert!(load(&[("sample.one", &bad.to_string())])
        .broken("sample.one")
        .is_some());
}

#[test]
fn hidden_files_and_folders_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    std::fs::write(dir.path().join(".gitkeep"), b"").unwrap();
    std::fs::write(dir.path().join("sample.one/.note"), b"").unwrap();
    let report = run(&[dir.path()], &[]);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
}

#[test]
fn against_sources_that_disagree_are_an_error() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        a.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    write(
        b.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let both = [
        Against::Folder(a.path().to_owned()),
        Against::Folder(b.path().to_owned()),
    ];
    assert!(check(&[a.path()], &both).is_ok());
    let mut other = sample("sample.one", "1.0.0");
    other["title"] = json!("Another");
    write(b.path(), "sample.one", "1.0.0", &other);
    let err = check(&[a.path()], &both).unwrap_err().to_string();
    assert!(
        err.contains("sample.one@1.0.0") && !err.contains("Another"),
        "{err}"
    );
}

#[test]
fn an_index_that_does_not_read_is_an_error_that_quotes_nothing() {
    use base64::Engine as _;
    let secret = format!("sk-{}", "Zq9".repeat(12));
    let dir = tempfile::tempdir().unwrap();
    let index = dir.path().join("index.json");
    let empty = tempfile::tempdir().unwrap();
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&secret);
    let index_of = |flows: Value| json!({"schema": flow_tooling::INDEX_SCHEMA, "flows": flows});
    let version = |v: &str, body: Value| index_of(json!({"sample.one": {"versions": {v: body}}}));
    let sealed = |payload: &str| {
        json!({"schema": flow_tooling::SIGNED_INDEX_SCHEMA, "payload":
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)})
    };
    for (doc, why) in [
        (
            json!({"schema": flow_tooling::SIGNED_INDEX_SCHEMA, "payload": payload}),
            "the payload is not JSON",
        ),
        (
            json!({"schema": flow_tooling::SIGNED_INDEX_SCHEMA, "note": secret}),
            "no payload",
        ),
        // Another schema, or none, on the index or on a signed payload.
        (json!({ "flows": {} }), "its schema is not"),
        (json!({"schema": secret, "flows": {}}), "its schema is not"),
        (
            json!({"payload": payload, "signatures": []}),
            "its schema is not",
        ),
        (sealed(r#"{"flows": {}}"#), "its schema is not"),
        (
            sealed(r#"{"schema": "tamma.flow-index.v2", "flows": {}}"#),
            "its schema is not",
        ),
        (index_of(json!(secret)), "no flows"),
        (index_of(json!({"sample.one": secret})), "no versions"),
        (
            index_of(json!({ secret.clone(): {"versions": {}} })),
            "a flow id is not one",
        ),
        (version("1.0.0", json!({ "sha256": secret })), "no sha256"),
        (
            version(&secret, json!({"sha256": "0".repeat(64)})),
            "not major.minor.patch",
        ),
        (version("1.0.0", json!({ "sha": secret })), "no sha256"),
        (
            json!({ "schema": flow_tooling::INDEX_SCHEMA, "flows": {}, "pad": "x".repeat(flow_tooling::MAX_INDEX_BYTES) }),
            "too large",
        ),
    ] {
        std::fs::write(&index, doc.to_string()).unwrap();
        let err = check(&[empty.path()], &[Against::Index(index.clone())])
            .unwrap_err()
            .to_string();
        assert!(err.contains(why), "{why}: {err}");
        assert!(!err.contains("Zq9Zq9"), "{err}");
    }
}

#[test]
fn every_catalog_action_has_inputs_and_the_level_the_action_matrix_gives() {
    let matrix = tamma_decide::matrix::shipped_matrix();
    let catalog = flow_tooling::catalog();
    for a in callable(&catalog) {
        let p = tamma_workflows::shared_flows::primitive(a["id"].as_str().unwrap()).unwrap();
        // A key the matrix does not know, or an action with no schema, would read as null.
        let id = matrix.canonical_action_id(p.action_key).unwrap();
        let (level, _) = tamma_decide::matrix::effective_level(id).unwrap();
        assert_eq!(a["level"], json!(level), "{}", p.id);
        assert_eq!(a["matrix_action"], json!(id), "{}", p.id);
        assert!(a["inputs"].is_object(), "{}", p.id);
    }
}

/// The catalog's entries a definition can name.
fn callable(catalog: &Value) -> Vec<&Value> {
    let actions = catalog["actions"].as_array().unwrap().iter();
    actions.filter(|a| a["callable"] == true).collect()
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

#[test]
fn the_catalog_lists_every_matrix_action_once() {
    use tamma_decide::matrix::MatrixFlag;
    let matrix = tamma_decide::matrix::shipped_matrix();
    let catalog = flow_tooling::catalog();
    let actions = catalog["actions"].as_array().unwrap();
    let ids: BTreeSet<&str> = actions.iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), actions.len(), "an id is listed twice");
    let steps = callable(&catalog);
    let named: BTreeSet<&str> = steps
        .iter()
        .map(|a| a["matrix_action"].as_str().unwrap())
        .collect();
    for a in &matrix.actions {
        // As its own non-callable entry or as a step's, never both.
        let own = actions
            .iter()
            .find(|e| e["callable"] == false && e["id"] == a.id.as_str());
        assert_ne!(own.is_some(), named.contains(a.id.as_str()), "{}", a.id);
        let Some(own) = own else { continue };
        assert_eq!(
            keys(own),
            [
                "callable",
                "description",
                "group",
                "id",
                "level",
                "mutating",
                "title"
            ]
        );
        assert_eq!(own["callable"], false, "{}", a.id);
        assert_eq!(own["level"], json!(a.level), "{}", a.id);
        let label = tamma_workflows::governance_labels::plain_label(&a.id).unwrap();
        assert_eq!(own["title"], label);
        let reads = a.traits.flags.contains(&MatrixFlag::ReadOnly);
        assert_eq!(own["mutating"], json!(!reads), "{}", a.id);
    }
    let expected = matrix.actions.len() - named.len() + steps.len();
    assert_eq!(actions.len(), expected, "an entry is neither");
    for a in actions {
        // The step's own text, or the matrix's; the group is always the matrix action's.
        let key = a["matrix_action"].as_str().or(a["id"].as_str()).unwrap();
        let action = matrix.action_by_id(key).unwrap();
        assert_eq!(a["group"]["id"], action.traits.group.as_str(), "{key}");
        assert!(a["group"]["title"].is_string(), "{key}");
        let text = a["description"].as_str().unwrap();
        let step = tamma_workflows::shared_flows::PRIMITIVES
            .iter()
            .chain(&tamma_workflows::shared_flows::WORKTREE_PRIMITIVES)
            .find(|p| a["callable"] == true && a["id"] == p.id);
        match step {
            Some(p) => assert_eq!(text, p.description),
            None => {
                let about = action.about.replace("The orchestrator", "Tamma");
                assert_eq!(text, about.replace("the orchestrator", "Tamma"), "{key}");
            }
        }
        for text in [text, a["title"].as_str().unwrap()] {
            assert!(!text.is_empty() && !text.ends_with('?'), "{key}: {text}");
            assert!(!text.contains('`'), "{key}: {text}");
            assert!(
                !text.to_lowercase().contains("orchestrator"),
                "{key}: {text}"
            );
        }
    }
    // Some of each kind, or the file says nothing.
    assert_eq!(
        actions.iter().find(|a| a["id"] == "git.push").unwrap()["mutating"],
        true
    );
    assert_eq!(
        actions.iter().find(|a| a["id"] == "git.read").unwrap()["mutating"],
        false
    );
}

/// What this pins: the entries are exactly 0, the suggested level, 100 and 101, each with a
/// title and a description; the ranges then cover every level once by construction.
#[test]
fn every_action_has_one_explanation_of_its_level() {
    let catalog = flow_tooling::catalog();
    let levels = catalog["levels"].as_array().unwrap();
    let numbers: Vec<_> = levels
        .iter()
        .map(|l| l["level"].as_u64().unwrap())
        .collect();
    let suggested = u64::from(tamma_workflows::governance::DIAL_DEFAULT);
    assert_eq!(numbers, [0, suggested, 100, 101]);
    assert!(numbers.is_sorted_by(|a, b| a < b));
    // An entry covers the levels after the one before it, up to its own.
    let covers = |i: usize, level: u64| {
        level <= numbers[i]
            && i.checked_sub(1)
                .is_none_or(|before| level > numbers[before])
    };
    for a in catalog["actions"].as_array().unwrap() {
        let level = a["level"].as_u64().unwrap();
        let ranges = (0..numbers.len()).filter(|i| covers(*i, level)).count();
        assert_eq!(ranges, 1, "{} at {level}", a["id"]);
    }
    for l in levels {
        for text in [&l["title"], &l["description"]] {
            assert!(text.as_str().is_some_and(|t| !t.is_empty()), "{l}");
        }
    }
}

#[test]
fn an_action_no_step_does_is_refused_by_the_check_and_the_loader() {
    let catalog = flow_tooling::catalog();
    let actions = catalog["actions"].as_array().unwrap();
    let mut refused = 0;
    for a in actions.iter().filter(|a| a["callable"] == false) {
        let mut doc = sample("sample.one", "1.0.0");
        doc["stages"][0]["action"] = a["id"].clone();
        let loaded = load(&[("sample.one", &doc.to_string())]);
        assert!(loaded.flow("sample.one").is_none(), "{}", a["id"]);
        assert_eq!(
            loaded.broken("sample.one").unwrap().reason,
            "a step names an action this engine does not have, at /stages/0/action"
        );
        refused += 1;
    }
    // Every entry but the steps.
    assert_eq!(
        refused,
        actions.len()
            - (tamma_workflows::shared_flows::PRIMITIVES.len()
                + tamma_workflows::shared_flows::WORKTREE_PRIMITIVES.len())
    );
    let dir = tempfile::tempdir().unwrap();
    let mut doc = sample("sample.one", "1.0.0");
    doc["stages"][0]["action"] = json!("git.push");
    write(dir.path(), "sample.one", "1.0.0", &doc);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!(
        (f.code, f.at.as_deref()),
        ("action", Some("/stages/0/action"))
    );
}

#[test]
fn a_range_met_only_by_a_published_version_is_met() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.starter",
        "1.0.0",
        &starter(json!({"sample.one": "^1.2"})),
    );
    let before = tempfile::tempdir().unwrap();
    write(
        before.path(),
        "sample.one",
        "1.2.3",
        &sample("sample.one", "1.2.3"),
    );
    assert!(codes(&run(&[dir.path()], &[])).contains(&"flow_range"));
    let report = run(&[dir.path()], &[Against::Folder(before.path().to_owned())]);
    // Dropping the published version is its own finding.
    assert!(codes(&report).contains(&"removed"));
    assert!(
        !codes(&report).contains(&"flow_range"),
        "{:?}",
        report.findings
    );
}

#[test]
fn an_addition_under_a_patch_number_needs_a_minor_one() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "sample.one",
        "1.0.0",
        &sample("sample.one", "1.0.0"),
    );
    let mut next = sample("sample.one", "1.0.1");
    next["triggers"]["project-added"] = json!({});
    write(dir.path(), "sample.one", "1.0.1", &next);
    let report = run(&[dir.path()], &[]);
    let f = only(&report);
    assert_eq!((f.code, f.needs.as_deref()), ("bump", Some("minor")));
    for enough in ["1.1.0", "2.0.0"] {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "sample.one",
            "1.0.0",
            &sample("sample.one", "1.0.0"),
        );
        next["version"] = json!(enough);
        write(dir.path(), "sample.one", enough, &next);
        assert!(run(&[dir.path()], &[]).findings.is_empty(), "{enough}");
    }
}
