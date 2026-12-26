//! `tamma flow check` and `tamma flow engine` as a CI job runs them: the built binary, with no
//! home folder and no daemon. Every flow here is a made-up sample.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};

/// Runs `tamma <args>` in `dir`, with no home folder.
fn tamma(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_tamma"));
    cmd.args(args)
        .current_dir(dir)
        .env("TAMMA_TEST_NO_OS_KEYCHAIN", "1");
    for var in [
        "HOME",
        "USERPROFILE",
        "TAMMA_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env_remove(var);
    }
    cmd.output().unwrap()
}

/// stdout holds exactly one JSON document.
fn json_out(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

fn write(dir: &Path, id: &str, version: &str, title: &str) {
    let doc = json!({
        "id": id, "version": version, "requires": {"engine": ">=1"},
        "title": title, "description": "A made-up flow for a test.",
        "triggers": {"person-request": {}},
        "stages": [{"kind": "action", "stage_id": "report", "action": "repos.report", "params": {}}],
    });
    std::fs::create_dir_all(dir.join(id)).unwrap();
    std::fs::write(
        dir.join(id).join(format!("{version}.json")),
        doc.to_string(),
    )
    .unwrap();
}

#[test]
fn check_exits_0_and_lists_what_it_checked() {
    let dir = tempfile::tempdir().unwrap();
    for folder in ["new/shared", "new/local", "pub/shared", "pub/local"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    write(
        &dir.path().join("new/shared"),
        "sample.one",
        "1.0.0",
        "Sample",
    );
    write(
        &dir.path().join("pub/local"),
        "sample.one",
        "1.0.0",
        "Sample",
    );
    let args = [
        "flow",
        "check",
        "new/shared",
        "new/local",
        "--against",
        "pub/shared",
        "--against",
        "pub/local",
    ];
    let out = tamma(dir.path(), &[&args[..], &["--json"]].concat());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let body = json_out(&out);
    assert_eq!(body["findings"], json!([]));
    assert_eq!(body["checked"][0]["id"], "sample.one");
    assert_eq!(body["checked"][0]["version"], "1.0.0");
    let sha = body["checked"][0]["sha256"].as_str().unwrap();
    assert!(out.stderr.is_empty(), "{out:?}");

    let human = tamma(dir.path(), &args);
    assert_eq!(human.status.code(), Some(0));
    let text = String::from_utf8(human.stdout).unwrap();
    assert_eq!(
        text,
        format!("checked sample.one@1.0.0 {sha}\n1 checked, 0 findings\n")
    );
    // Nothing was made beside the folders: no state root.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn check_exits_1_on_findings_and_prints_no_value() {
    let dir = tempfile::tempdir().unwrap();
    let secret = format!("sk-{}", "Zq9".repeat(12));
    let (new, old) = (dir.path().join("new"), dir.path().join("old"));
    write(&new, "sample.one", "1.0.0", &secret);
    write(&old, "sample.one", "1.0.0", "Sample");
    write(&old, "sample.two", "1.0.0", "Sample");
    let mut bad: Value =
        serde_json::from_slice(&std::fs::read(new.join("sample.one/1.0.0.json")).unwrap()).unwrap();
    bad["id"] = json!("sample.bad");
    bad["stages"][0]["action"] = json!("repos.unknown");
    bad["stages"][0]["params"] = json!({ "x": secret });
    std::fs::create_dir_all(new.join("sample.bad")).unwrap();
    std::fs::write(new.join("sample.bad/1.0.0.json"), bad.to_string()).unwrap();
    std::fs::write(new.join("loose.json"), "{}").unwrap();

    let args = ["flow", "check", "new", "--against", "old"];
    let out = tamma(dir.path(), &[&args[..], &["--json"]].concat());
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let body = json_out(&out);
    let codes: Vec<&str> = body["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["path", "action", "changed", "removed"]);
    let human = tamma(dir.path(), &args);
    assert_eq!(human.status.code(), Some(1));
    let text = String::from_utf8_lossy(&human.stdout).into_owned();
    assert!(text.contains("path: loose.json\n"), "{text}");
    assert!(
        text.contains("action: sample.bad@1.0.0 at /stages/0/action\n"),
        "{text}"
    );
    for o in [&out, &human] {
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(!all.contains("Zq9Zq9"), "{all}");
        assert!(o.stderr.is_empty(), "{all}");
    }
}

#[test]
fn check_exits_2_on_usage_and_unreadable_input() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("empty")).unwrap();
    std::fs::write(dir.path().join("broken.json"), "not json").unwrap();
    for args in [
        &["flow", "check"][..],
        &["flow", "check", "missing", "--json"],
        &["flow", "check", "empty", "--against", "missing", "--json"],
        &[
            "flow",
            "check",
            "empty",
            "--against",
            "broken.json",
            "--json",
        ],
    ] {
        let out = tamma(dir.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        if args.contains(&"--json") {
            json_out(&out);
        }
    }
    // An empty folder is fine, on both sides.
    let out = tamma(
        dir.path(),
        &["flow", "check", "empty", "--against", "empty", "--json"],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

#[test]
fn engine_prints_the_version_the_schema_and_the_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let out = tamma(dir.path(), &["flow", "engine", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let body = json_out(&out);
    let engine = tamma_workflows::shared_flows::ENGINE_API_VERSION;
    assert_eq!(body["engineApiVersion"], engine);
    // The same files the release attaches.
    let flows = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tamma-workflows/flows");
    let file = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(flows.join(name)).unwrap()).unwrap()
    };
    assert_eq!(body["catalog"], file("flow-catalog.v1.json"));
    assert_eq!(
        body["definitionSchema"]["schema"],
        file("shared-flow.schema.json")
    );
    assert_eq!(body["definitionSchema"]["file"], "shared-flow.schema.json");
    let human = tamma(dir.path(), &["flow", "engine"]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.starts_with(&format!("engine {engine}, ")), "{text}");
    let actions = body["catalog"]["actions"].as_array().unwrap();
    let callable = actions.iter().filter(|a| a["callable"] == true).count();
    let counts = format!("{} actions, {callable} of them callable", actions.len());
    assert!(text.contains(&counts), "{text}");
}

/// Definitions that each give one finding, with a sentinel word at the value the check refused.
#[test]
fn neither_stream_shows_the_value_a_check_refused() {
    let find = |field: &str, v: Value| {
        let mut params = json!({"roots": ["."], "max_depth": 2, "skip": [], "skip_case": "platform",
            "descend_into_repos": false, "max_entries": 100, "deadline_ms": 500});
        params[field] = v;
        json!([{"kind": "action", "stage_id": "find", "action": "repos.find", "params": params}])
    };
    let step = |action: &str, params: Value| json!({"kind": "action", "stage_id": "zqstep", "action": action, "params": params});
    let report = step("repos.report", json!({}));
    let throttle = json!({"project-opened":
        {"skip_if_completed_within_secs": 60, "outcomes": ["zqoutcome"]}});
    let cases = [
        ("schema", "title", json!(["zqschema"]), "zqschema"),
        (
            "action",
            "stages",
            json!([step("zqaction.go", json!({}))]),
            "zqaction",
        ),
        (
            "inputs",
            "stages",
            find("skip_case", json!("zqinputs")),
            "zqinputs",
        ),
        (
            "inputs",
            "stages",
            find("roots", json!(["/zqroot"])),
            "zqroot",
        ),
        (
            "floor",
            "stages",
            find("max_entries", json!(987_654_321)),
            "987654321",
        ),
        ("outcome", "triggers", throttle, "zqoutcome"),
        ("trigger", "triggers", json!({"zqtrigger": {}}), "zqtrigger"),
        ("step_twice", "stages", json!([report, report]), "zqstep"),
        (
            "unreadable",
            "requires",
            json!({"engine": ">=98765432109"}),
            "98765432109",
        ),
        (
            "flow_undeclared",
            "stages",
            json!([step("repos.report", json!({"flow": "sample.zqflow"}))]),
            "zqflow",
        ),
        ("path", "id", json!("sample.zqpath"), "zqpath"),
        ("json", "", json!(null), "zqjson"),
    ];
    // All in one folder, so the binary runs twice, not twice per case.
    let dir = tempfile::tempdir().unwrap();
    let id = |i: usize| format!("sample.case-{i}");
    for (i, (code, field, v, _)) in cases.iter().enumerate() {
        write(dir.path(), &id(i), "1.0.0", "Sample");
        let file = dir.path().join(id(i)).join("1.0.0.json");
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let text = if *code == "json" {
            r#"{"zqjson": "zqjson", "zqjson": 1}"#.to_owned()
        } else {
            doc[*field] = v.clone();
            doc.to_string()
        };
        std::fs::write(&file, text).unwrap();
    }
    let out = tamma(dir.path(), &["flow", "check", ".", "--json"]);
    let human = tamma(dir.path(), &["flow", "check", "."]);
    let findings = json_out(&out)["findings"].clone();
    for (i, (code, _, _, word)) in cases.iter().enumerate() {
        let found = findings.as_array().unwrap().iter();
        assert!(
            found
                .clone()
                .any(|f| f["flow"] == id(i).as_str() && f["code"] == *code),
            "{code}: {findings}"
        );
        for o in [&out, &human] {
            assert_eq!(o.status.code(), Some(1));
            for stream in [&o.stdout, &o.stderr] {
                let text = String::from_utf8_lossy(stream);
                assert!(!text.contains(word), "{code}: {text}");
            }
        }
    }
}

#[test]
fn a_mis_shaped_against_folder_exits_2_and_says_which_entry() {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("new"), "sample.one", "1.0.0", "Sample");
    write(
        &dir.path().join("pub/shared"),
        "sample.one",
        "1.0.0",
        "Sample",
    );
    let out = tamma(
        dir.path(),
        &["flow", "check", "new", "--against", "pub", "--json"],
    );
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(json_out(&out)
        .to_string()
        .contains("shared/sample.one is not"));
}
