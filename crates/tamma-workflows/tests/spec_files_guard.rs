//! The spec flow's docs step only writes where it may (review of #825): never through a link,
//! never into a tool folder, never over a file Tamma did not write; it asks with the exact
//! files below the commit level and writes nothing until then; and the secret guards see what
//! it commits. Probes 1–5 are the reviewer's.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{git, pending_task, respond, status, Harness, LocalMergeForge};
use serde_json::{json, Value};
use tamma_workflows::documents::examples::valid_example;
use tamma_workflows::documents::DocumentTypeKey as K;
use tamma_workflows::ports::ChatReply;
use tamma_workflows::{WorkflowEvent, Workflows};

const EPIC: &str = "docs/epics/invoice-export.md";

const BRIEF: &str = "Admins export the invoices of a date range as CSV.";

/// The completion check's reply: the brief is met by the committed spec files.
fn done(h: &Harness) {
    h.chat.push(ChatReply {
        text: json!({"landing_goal": "local_merge", "sources": [[{"text": BRIEF, "done": true}]], "tasks": []})
            .to_string(),
        models: Default::default(),
        tool_calls: Vec::new(),
        provider_instance_id: None,
        output_tokens: 8,
    });
}

fn open(h: &Harness, dial: i64) -> Workflows {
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
    wf.governance_dial_set(json!({"value": dial}), "local:test")
        .unwrap();
    wf
}

fn start(wf: &Workflows, repo: &Path) -> Value {
    let s = wf
        .workflow_start(
            json!({
                "definition_id": "adl.spec",
                "issue_id": "ISSUE-7",
                "project_id": "proj",
                "repo_path": repo.to_string_lossy(),
                "title": "Invoice export",
                "brief": BRIEF,
            }),
            "local:test",
        )
        .unwrap();
    status(wf, s["workflow_id"].as_str().unwrap())
}

fn commit_all(repo: &Path) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "--no-verify", "-m", "setup"]);
}

/// The stable code a stopped run carries, wherever the run keeps it.
fn code(run: &Value) -> String {
    let raw = run.to_string();
    for c in [
        "DOCS.PATH_REFUSED",
        "DOCS.FILE_EXISTS",
        tamma_git::hygiene::BLOCKED_SECRET_CODE,
    ] {
        if raw.contains(c) {
            return c.to_owned();
        }
    }
    String::new()
}

/// Every file under `dir` named `name` (the run's worktrees live under the harness folder).
fn find(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(path);
            } else if entry.file_name() == name {
                out.push(path);
            }
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn probe_1_a_linked_docs_folder_is_never_written_through() {
    let (h, repo) = Harness::new().with_git();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), repo.join("docs")).unwrap();
    commit_all(&repo);
    let wf = open(&h, 100);
    let run = start(&wf, &repo);
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "wrote outside the worktree: {run}"
    );
    assert_ne!(run["status"], "completed", "{run}");
    assert_eq!(code(&run), "DOCS.PATH_REFUSED", "{run}");
}

#[cfg(unix)]
#[test]
fn probe_2_a_linked_file_is_never_written_through() {
    let (h, repo) = Harness::new().with_git();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.txt");
    std::fs::write(&victim, "ORIGINAL").unwrap();
    std::fs::create_dir_all(repo.join("docs/epics")).unwrap();
    std::os::unix::fs::symlink(&victim, repo.join(EPIC)).unwrap();
    commit_all(&repo);
    let wf = open(&h, 100);
    let run = start(&wf, &repo);
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "ORIGINAL",
        "{run}"
    );
    assert_ne!(run["status"], "completed", "{run}");
    assert_eq!(code(&run), "DOCS.PATH_REFUSED", "{run}");
}

#[test]
fn probe_3_a_hand_written_file_is_never_overwritten() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir_all(repo.join("docs/epics")).unwrap();
    std::fs::write(repo.join(EPIC), "HUMAN WORK\n").unwrap();
    commit_all(&repo);
    let wf = open(&h, 100);
    let run = start(&wf, &repo);
    assert_eq!(
        std::fs::read_to_string(repo.join(EPIC)).unwrap(),
        "HUMAN WORK\n"
    );
    assert_ne!(run["status"], "completed", "{run}");
    assert_eq!(code(&run), "DOCS.FILE_EXISTS", "{run}");
}

#[test]
fn probe_4_a_config_folder_in_a_tool_folder_is_never_used() {
    let (h, repo) = Harness::new().with_git();
    std::fs::create_dir_all(repo.join(".tamma")).unwrap();
    std::fs::write(
        repo.join(".tamma/config.json"),
        r#"{"docs":{"epics":".github/workflows","stories":".github/workflows"}}"#,
    )
    .unwrap();
    commit_all(&repo);
    let wf = open(&h, 100);
    done(&h);
    let run = start(&wf, &repo);
    assert_eq!(run["status"], "completed", "{run}");
    assert!(!repo.join(".github").exists(), "wrote into .github");
    assert!(repo.join(EPIC).is_file(), "the default folder is used");
}

#[test]
fn probe_5_prose_in_agents_md_is_not_a_folder() {
    let (h, repo) = Harness::new().with_git();
    std::fs::write(
        repo.join("AGENTS.md"),
        "Do not put things in .github/workflows/epics or src/stories.\n",
    )
    .unwrap();
    commit_all(&repo);
    let wf = open(&h, 100);
    done(&h);
    let run = start(&wf, &repo);
    assert_eq!(run["status"], "completed", "{run}");
    assert!(
        !repo.join(".github").exists(),
        "negated prose redirected writes"
    );
    assert!(
        !repo.join("src/stories").exists(),
        "prose redirected writes"
    );
    assert!(repo.join(EPIC).is_file());
}

#[test]
fn a_rerun_replaces_only_the_files_tamma_wrote_and_left_unchanged() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h, 100);
    done(&h);
    assert_eq!(start(&wf, &repo)["status"], "completed");
    // The same spec again, with a new goal: Tamma's own unchanged files are replaced.
    let mut epic = valid_example(K::Epic);
    epic["goal"] = json!("Admins export invoices for their accountant every month.");
    done(&h);
    h.agent.push_body(K::Epic, epic);
    let run = start(&wf, &repo);
    assert_eq!(run["status"], "completed", "{run}");
    let now = std::fs::read_to_string(repo.join(EPIC)).unwrap();
    assert!(now.contains("every month"), "{now}");
    // Once a person edits the file, a further re-run stops and keeps their edit.
    std::fs::write(repo.join(EPIC), format!("{now}\nA note of mine.\n")).unwrap();
    commit_all(&repo);
    let run = start(&wf, &repo);
    assert_ne!(run["status"], "completed", "{run}");
    assert_eq!(code(&run), "DOCS.FILE_EXISTS", "{run}");
    assert!(std::fs::read_to_string(repo.join(EPIC))
        .unwrap()
        .contains("A note of mine."));
}

/// At a dial below the commit level (40), the run answers every question up to the docs
/// step's and returns it: it names the exact files, and nothing is written yet.
fn to_the_docs_question(h: &Harness, wf: &Workflows, repo: &Path) -> (String, Value) {
    let run = start(wf, repo);
    let id = run["workflow_id"].as_str().unwrap().to_owned();
    for _ in 0..20 {
        let task = pending_task(wf, &id);
        assert!(!task.is_null(), "{}", status(wf, &id));
        if task["subject"]["kind"] == "docs" {
            assert!(
                find(&h.base, "invoice-export.md").is_empty(),
                "nothing written yet"
            );
            return (id, task);
        }
        respond(wf, &task, "accept", json!({}));
    }
    panic!("no docs question: {}", status(wf, &id));
}

/// Approve the docs step's question: `accept` is the approving task response.
fn approve(wf: &Workflows, task: &Value) {
    respond(wf, task, "accept", json!({}));
}

#[test]
fn below_the_commit_level_the_docs_step_asks_with_the_exact_files_and_writes_nothing() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h, 39);
    let (id, task) = to_the_docs_question(&h, &wf, &repo);
    let files: Vec<&str> = task["subject"]["files"]
        .as_array()
        .unwrap_or_else(|| panic!("{task}"))
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(
        files,
        [
            EPIC,
            "docs/stories/invoice-export-1-export-csv.md",
            "docs/stories/invoice-export-2-admins-only.md"
        ]
    );
    let card = task.to_string();
    for file in &files {
        assert!(card.contains(&format!("- {file}")), "{file} in {card}");
    }
    let run = status(&wf, &id);
    assert!(run["outputs"]["docs"].is_null(), "{run}");
    assert!(!repo.join("docs").exists());
}

#[test]
fn a_secret_named_file_in_the_worktree_stops_the_docs_commit() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h, 39);
    let (id, task) = to_the_docs_question(&h, &wf, &repo);
    // The run's worktree exists (the question was asked from it): something left a secret
    // file there.
    let worktrees: Vec<PathBuf> = find(&h.base, ".git")
        .into_iter()
        .filter(|p| p.is_file())
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();
    assert_eq!(worktrees.len(), 1, "{worktrees:?}");
    std::fs::write(worktrees[0].join("credentials"), "[default]\n").unwrap();
    approve(&wf, &task);
    let run = status(&wf, &id);
    assert_ne!(run["status"], "completed", "{run}");
    assert_eq!(code(&run), tamma_git::hygiene::BLOCKED_SECRET_CODE, "{run}");
    assert!(run["outputs"]["docs"]["head"].is_null(), "no commit: {run}");
    assert!(!repo.join("docs").exists());
}

#[test]
fn a_held_secret_in_the_spec_files_is_blocked_by_the_push_guard() {
    let (h, repo) = Harness::new().with_git();
    let wf = open(&h, 100);
    const VALUE: &str = "tamma-spec-probe-9c1f4e7a2b6d8e0f";
    let mut epic = valid_example(K::Epic);
    epic["context"] = json!(format!("The export token is {VALUE}."));
    h.agent.push_body(K::Epic, epic);
    let run = start(&wf, &repo);
    let docs = &run["outputs"]["docs"];
    let (base, head) = (
        docs["base_oid"].as_str().unwrap_or_else(|| panic!("{run}")),
        docs["head"].as_str().unwrap(),
    );
    // Once the value is a held secret, the push of that commit (the same check the forge's
    // push runs) is refused, naming no value.
    tamma_secrets::guard::remember(VALUE);
    let g = tamma_git::Git::system().unwrap();
    let err = tamma_git::secret_guard::guard_range(&g, &repo, Some(base), head).unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_git::hygiene::BLOCKED_SECRET_CODE),
        "{err}"
    );
    assert!(!err.to_string().contains(VALUE));
}
