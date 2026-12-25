//! `worktree.remove` asks before it removes a working copy with unsaved work, and leaves the
//! working copy of a run that is not finished alone.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{git, Harness};
use serde_json::{json, Value};
use tamma_git::WorktreeRecord;
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

struct Fx {
    h: Harness,
    repo: PathBuf,
    wf: Workflows,
}

fn fixture() -> Fx {
    opened(Harness::new().with_git())
}

fn opened((h, repo): (Harness, PathBuf)) -> Fx {
    // Local settings and build output are ignored in this project.
    std::fs::write(repo.join(".gitignore"), ".env\ncopies/\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "ignore"]);
    let wf = h.open();
    let folder = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.governance_dial_set(json!({"value": 75}), "local:test")
        .unwrap();
    Fx { h, repo, wf }
}

impl Fx {
    /// A run's working copy; the run is stored with `status` (`None`: not stored).
    fn copy(&self, run: &str, status: Option<&str>) -> WorktreeRecord {
        self.copy_of("proj", run, status)
    }

    fn copy_of(&self, project: &str, run: &str, status: Option<&str>) -> WorktreeRecord {
        if let Some(status) = status {
            let db =
                rusqlite::Connection::open(self.h.config().dir.join("workflows.sqlite")).unwrap();
            db.execute(
                "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                    project_id, correlation_id, status, stage_index, generation, dry_run, params,
                    graph, accepted, outputs, created_at, updated_at)
                 VALUES (?1, 'adl.plan', 1, 'I-1', ?3, ?1, ?2, 0, 0, 0, '{}', '[]', '{}',
                    '{}', '2026-12-18T00:00:00Z', '2026-12-18T00:00:00Z')",
                [run, status, project],
            )
            .unwrap();
        }
        self.h
            .workspace
            .as_ref()
            .unwrap()
            .create(&tamma_git::CreateRequest {
                repo_path: self.repo.clone(),
                workflow_id: run.into(),
                base_ref: "main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap()
    }

    /// A working copy in the project folder that Tamma did not make.
    fn own_copy(&self) -> PathBuf {
        git(
            &self.repo,
            &["worktree", "add", "-q", "-b", "mine", "copies/mine"],
        );
        self.repo.join("copies/mine")
    }

    fn call(&self, caller: &ToolCaller, args: Value) -> Value {
        self.wf
            .orch_tool_call(caller, "worktree.remove", args)
            .unwrap()
    }

    fn tamma(&self, args: Value) -> Value {
        let caller = ToolCaller::Tamma {
            project_id: "proj".into(),
            orc_id: "orc-1".into(),
        };
        self.call(&caller, args)
    }

    fn person_agrees(&self, args: Value) -> Value {
        let caller = ToolCaller::Person {
            project_id: "proj".into(),
            principal: "local-uid:501".into(),
            confirmed: true,
        };
        self.call(&caller, args)
    }

    fn forced(&self, rec: &WorktreeRecord) -> Value {
        self.tamma(json!({"worktree_id": rec.worktree_id, "force": true}))
    }
}

fn commit(at: &Path) {
    std::fs::write(at.join("work.txt"), "work\n").unwrap();
    git(at, &["add", "-A"]);
    git(at, &["commit", "-q", "--no-verify", "-m", "work"]);
}

/// The answer says `named` and where the person removes it, asks for no yes, and nothing went.
fn assert_stays(answer: &Value, at: &Path, named: &str) {
    assert_eq!(answer["status"], "needs_you", "{answer}");
    assert_eq!(answer["action_id"], "worktree.remove.dirty", "{answer}");
    let text = answer["message"].as_str().unwrap();
    assert!(text.contains(named), "{text}");
    assert!(text.contains("This working copy stays."), "{text}");
    assert!(!text.contains("your OK") && !text.contains('?'), "{text}");
    assert!(at.exists(), "nothing was removed");
}

fn assert_branch_stays(fx: &Fx, rec: &WorktreeRecord) {
    let branch = rec.branch.as_deref().unwrap();
    assert!(!git(&fx.repo, &["rev-parse", "--verify", branch]).is_empty());
}

#[test]
fn a_finished_runs_copy_with_nothing_unsaved_goes_and_its_branch_stays() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    let answer = fx.tamma(json!({"worktree_id": rec.worktree_id}));
    assert_eq!(answer["status"], "completed", "{answer}");
    assert_eq!(answer["action_id"], "worktree.remove.clean");
    assert!(!rec.worktree_path.exists());
    assert_branch_stays(&fx, &rec);
}

#[test]
fn changed_files_keep_the_copy() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    std::fs::write(rec.worktree_path.join("README.md"), "changed\n").unwrap();
    assert_stays(
        &fx.forced(&rec),
        &rec.worktree_path,
        "1 file with unsaved changes",
    );
}

#[test]
fn new_files_keep_the_copy() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    for name in ["a.txt", "b.txt"] {
        std::fs::write(rec.worktree_path.join(name), "new\n").unwrap();
    }
    assert_stays(
        &fx.forced(&rec),
        &rec.worktree_path,
        "2 files with unsaved changes",
    );
}

#[test]
fn commits_on_no_other_branch_keep_the_copy() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    commit(&rec.worktree_path);
    for force in [false, true] {
        assert_stays(
            &fx.tamma(json!({"worktree_id": rec.worktree_id, "force": force})),
            &rec.worktree_path,
            "1 commit is only on its own branch",
        );
    }
}

#[test]
fn a_local_settings_file_is_named_in_the_answer() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    std::fs::write(rec.worktree_path.join(".env"), "KEY=\n").unwrap();
    let answer = fx.tamma(json!({"worktree_id": rec.worktree_id}));
    assert_stays(&answer, &rec.worktree_path, "\".env\"");
    // The part an event may carry names no file.
    assert!(!answer["event_message"].as_str().unwrap().contains(".env"));
}

#[test]
fn a_run_that_is_not_finished_keeps_its_copy_at_every_level() {
    let fx = fixture();
    // A failed run can go on from where it stopped.
    for status in ["running", "waiting", "escalated", "failed"] {
        let rec = fx.copy(&format!("wf-{status}"), Some(status));
        for dial in [0, 75, 100] {
            fx.wf
                .governance_dial_set(json!({"value": dial}), "local:test")
                .unwrap();
            for force in [false, true] {
                let args = json!({"worktree_id": rec.worktree_id, "force": force});
                for answer in [fx.tamma(args.clone()), fx.person_agrees(args)] {
                    assert_eq!(answer["status"], "denied", "{status} at {dial}: {answer}");
                    assert_eq!(answer["code"], "POLICY_DENIED", "{answer}");
                }
            }
        }
        assert!(rec.worktree_path.exists());
    }
}

/// A run stored as completed whose last check found it not done, or ready for the person to
/// merge, can go on.
#[test]
fn a_run_its_last_check_left_open_keeps_its_copy() {
    let fx = fixture();
    for verdict in ["not_finished", "ready_to_merge"] {
        let run = format!("wf-{}", verdict.replace('_', "-"));
        let rec = fx.copy(&run, Some("completed"));
        rusqlite::Connection::open(fx.h.config().dir.join("workflows.sqlite"))
            .unwrap()
            .execute(
                "UPDATE workflows SET outputs = ?2 WHERE workflow_id = ?1",
                [
                    run,
                    json!({"completion_check": {"verdict": verdict}}).to_string(),
                ],
            )
            .unwrap();
        let answer = fx.forced(&rec);
        assert_eq!(answer["status"], "denied", "{verdict}: {answer}");
        assert!(rec.worktree_path.exists());
    }
}

/// Quitting Tamma could store a run as cancelled although nobody cancelled it.
#[test]
fn a_run_ended_by_quitting_asks_for_its_unsaved_work() {
    let fx = fixture();
    let rec = fx.copy("wf-quit", Some("cancelled"));
    std::fs::write(rec.worktree_path.join("half.txt"), "half\n").unwrap();
    commit(&rec.worktree_path);
    std::fs::write(rec.worktree_path.join("half.txt"), "more\n").unwrap();
    let answer = fx.forced(&rec);
    assert_stays(&answer, &rec.worktree_path, "1 file with unsaved changes");
}

#[test]
fn a_copy_that_cannot_be_read_stays() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    std::fs::write(rec.worktree_path.join(".git"), "gitdir: /nowhere\n").unwrap();
    assert_stays(&fx.forced(&rec), &rec.worktree_path, "can't read it");
}

#[test]
fn a_copy_of_a_run_tamma_does_not_know_asks() {
    let fx = fixture();
    let rec = fx.copy("wf-unknown", None);
    assert_stays(&fx.forced(&rec), &rec.worktree_path, "can't tell");
}

/// Storage removes a working copy once no changed file is left; it doesn't list others.
#[test]
fn the_answer_says_where_the_person_removes_it() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    let says = |answer: &Value, what: &str| {
        let text = answer["message"].as_str().unwrap();
        assert!(text.contains(what), "{text}");
    };
    commit(&rec.worktree_path);
    says(
        &fx.forced(&rec),
        " You can remove it in Settings → Storage → Worktrees.",
    );
    std::fs::write(rec.worktree_path.join("draft.txt"), "draft\n").unwrap();
    says(
        &fx.forced(&rec),
        "Save or delete that first; then you can remove it in Settings → Storage → Worktrees.",
    );
    fx.own_copy();
    says(
        &fx.tamma(json!({"path": "copies/mine"})),
        "with `git worktree remove`",
    );
}

#[test]
fn a_copy_of_another_project_is_refused_at_every_level() {
    let fx = fixture();
    let of_run = fx.copy_of("other", "wf-other", Some("completed"));
    // A run nobody stored, in a repository this project does not track.
    let elsewhere = fx.h.base.join("elsewhere");
    git(&fx.h.base, &["clone", "-q", "repo", "elsewhere"]);
    let unknown =
        fx.h.workspace
            .as_ref()
            .unwrap()
            .create(&tamma_git::CreateRequest {
                repo_path: elsewhere,
                workflow_id: "wf-elsewhere".into(),
                base_ref: "main".into(),
                mode: tamma_git::CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
    fx.wf
        .governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    for rec in [of_run, unknown] {
        let args = json!({"worktree_id": rec.worktree_id, "force": true});
        for answer in [fx.tamma(args.clone()), fx.person_agrees(args)] {
            assert_eq!(answer["status"], "denied", "{answer}");
            assert!(answer["reason"]
                .as_str()
                .unwrap()
                .starts_with("outside-project"));
        }
        assert!(rec.worktree_path.exists());
    }
}

#[test]
fn by_path_it_is_rated_the_same_way() {
    let fx = fixture();
    let at = fx.own_copy();
    std::fs::write(at.join("draft.txt"), "draft\n").unwrap();
    std::fs::write(at.join(".env"), "KEY=\n").unwrap();
    let args = json!({"path": "copies/mine", "force": true});
    let answer = fx.tamma(args.clone());
    assert_stays(&answer, &at, "1 file with unsaved changes");
    assert_stays(&answer, &at, "\".env\"");

    let answer = fx.person_agrees(args);
    assert_eq!(answer["status"], "completed", "{answer}");
    assert!(!at.exists());
    assert!(!git(&fx.repo, &["rev-parse", "--verify", "mine"]).is_empty());
}

#[test]
fn after_a_yes_the_branch_and_the_checkpoints_are_still_there() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    let ws = fx.h.workspace.clone().unwrap();
    let cp = ws
        .checkpoint_begin(&rec.worktree_id, "wf-done", "turn-1")
        .unwrap();
    commit(&rec.worktree_path);
    let tip = git(&rec.worktree_path, &["rev-parse", "HEAD"]);
    ws.checkpoint_end(&cp.checkpoint_id).unwrap();
    std::fs::write(rec.worktree_path.join("draft.txt"), "draft\n").unwrap();

    let answer = fx.person_agrees(json!({"worktree_id": rec.worktree_id, "force": true}));
    assert_eq!(answer["status"], "completed", "{answer}");
    assert!(!rec.worktree_path.exists());
    let branch = rec.branch.as_deref().unwrap();
    assert_eq!(git(&fx.repo, &["rev-parse", "--verify", branch]), tip);
    assert_eq!(ws.checkpoints(&rec.worktree_id).len(), 1);
}

#[test]
fn a_missing_copy_is_no_question() {
    let fx = fixture();
    let answer = fx.tamma(json!({"worktree_id": "wt-none", "force": true}));
    assert_eq!(answer["status"], "refused", "{answer}");
}

/// The answer reaches the chat with its names; the event keeps to the fixed sentence.
#[test]
fn the_answer_names_files_in_the_chat_but_not_in_the_event() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    std::fs::write(rec.worktree_path.join(".env"), "KEY=\n").unwrap();
    fx.h.chat.push(ChatReply {
        models: Default::default(),
        text: "Cleaning up.".into(),
        tool_calls: vec![ToolCall {
            tool: "worktree.remove".into(),
            args: json!({"worktree_id": rec.worktree_id, "force": true}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    });
    let turn = fx
        .wf
        .orc_chat(
            json!({"text": "Clean up", "project_id": "proj"}),
            "local:test",
        )
        .unwrap();
    let result = &turn["tool_results"][0];
    assert_eq!(result["status"], "approval_required", "{turn}");
    assert!(result["reason"].as_str().unwrap().contains("\".env\""));
    let events = fx.h.events_of("ORC.TOOL.APPROVAL_REQUIRED");
    assert_eq!(events.len(), 1);
    assert!(!events[0].to_string().contains(".env"), "{}", events[0]);
    assert!(rec.worktree_path.exists());
}

/// Nothing was unsaved when it was rated; a file appears before the removal.
#[test]
fn a_change_between_rating_and_removal_is_rated_again() {
    let (mut h, repo) = Harness::new().with_git();
    let at = Arc::new(std::sync::Mutex::new(None::<PathBuf>));
    let there = at.clone();
    let mut config = tamma_git::WorkspaceConfig::new(h.base.join("state").join("hooked-worktrees"));
    config.before_seen_check = Some(tamma_git::TestHook(Arc::new(move || {
        if let Some(at) = there.lock().unwrap().take() {
            std::fs::write(at.join("late.txt"), "late\n").unwrap();
        }
    })));
    h.workspace = Some(Arc::new(tamma_git::Workspace::open(config).unwrap()));
    let fx = opened((h, repo));
    let args = |rec: &WorktreeRecord| json!({"worktree_id": rec.worktree_id, "force": true});

    let rec = fx.copy("wf-one", Some("completed"));
    *at.lock().unwrap() = Some(rec.worktree_path.clone());
    let answer = fx.tamma(args(&rec));
    assert_stays(&answer, &rec.worktree_path, "1 file with unsaved changes");

    // The person's yes was to a working copy without that file.
    let rec = fx.copy("wf-two", Some("completed"));
    *at.lock().unwrap() = Some(rec.worktree_path.clone());
    let answer = fx.person_agrees(args(&rec));
    assert_stays(&answer, &rec.worktree_path, "1 file with unsaved changes");
    assert!(rec.worktree_path.join("late.txt").exists());
}

impl Fx {
    fn dial(&self, value: u8) {
        self.wf
            .governance_dial_set(json!({"value": value}), "local:test")
            .unwrap();
    }

    fn unforced(&self, rec: &WorktreeRecord) -> Value {
        self.tamma(json!({"worktree_id": rec.worktree_id}))
    }
}

fn assert_refused(answer: &Value, at: &Path, says: &str) {
    assert_eq!(answer["status"], "refused", "{answer}");
    assert!(answer.to_string().contains(says), "{answer}");
    assert!(at.exists(), "nothing was removed");
}

/// At 80 and above Tamma may remove one with unsaved work, but only when the call says so.
#[test]
fn at_a_high_level_unsaved_work_goes_only_with_force() {
    type Change = fn(&Path);
    let changes: [(&str, Change); 4] = [
        ("changed", |at| {
            std::fs::write(at.join("README.md"), "changed\n").unwrap()
        }),
        ("new", |at| std::fs::write(at.join("a.txt"), "a\n").unwrap()),
        ("ignored", |at| {
            std::fs::write(at.join(".env"), "KEY=\n").unwrap()
        }),
        ("detached", |at| {
            git(at, &["switch", "-q", "--detach"]);
            commit(at);
        }),
    ];
    for dial in [80, 100] {
        let fx = fixture();
        fx.dial(dial);
        for (name, change) in changes {
            let rec = fx.copy(&format!("wf-{name}"), Some("completed"));
            change(&rec.worktree_path);
            assert_refused(&fx.unforced(&rec), &rec.worktree_path, "unsaved work");
            let answer = fx.forced(&rec);
            assert_eq!(answer["status"], "completed", "{name} at {dial}: {answer}");
            assert_eq!(answer["action_id"], "worktree.remove.dirty");
            assert!(!rec.worktree_path.exists());
            assert_branch_stays(&fx, &rec);
        }
    }
}

#[test]
fn a_copy_that_cannot_be_read_stays_at_every_level() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    std::fs::write(rec.worktree_path.join("draft.txt"), "draft\n").unwrap();
    let own = git(&rec.worktree_path, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(Path::new(&own).join("index"), "broken").unwrap();
    for dial in [80, 100] {
        fx.dial(dial);
        for answer in [
            fx.unforced(&rec),
            fx.forced(&rec),
            fx.person_agrees(json!({"worktree_id": rec.worktree_id, "force": true})),
        ] {
            assert_refused(&answer, &rec.worktree_path, "can't read");
        }
    }
}

#[test]
fn a_commit_on_no_branch_is_named_and_stays() {
    let fx = fixture();
    let rec = fx.copy("wf-done", Some("completed"));
    git(&rec.worktree_path, &["switch", "-q", "--detach"]);
    commit(&rec.worktree_path);
    for answer in [fx.unforced(&rec), fx.forced(&rec)] {
        assert_stays(&answer, &rec.worktree_path, "1 commit");
    }
}

/// The project folder can be a working copy of another repository folder, or one Tamma made.
#[test]
fn the_project_folder_itself_stays() {
    let fx = fixture();
    let own = fx.h.base.join("own");
    git(
        &fx.repo,
        &["worktree", "add", "-q", "-b", "own", own.to_str().unwrap()],
    );
    let rec = fx.copy("wf-done", Some("completed"));
    fx.dial(100);
    for (folder, args) in [
        (own.clone(), json!({"path": ".", "force": true})),
        (
            rec.worktree_path.clone(),
            json!({"path": ".", "force": true}),
        ),
        (
            rec.worktree_path.clone(),
            json!({"worktree_id": rec.worktree_id, "force": true}),
        ),
    ] {
        let is = folder.clone();
        fx.wf
            .set_project_folder(Arc::new(move |_| Ok(Some(is.clone()))));
        for answer in [fx.tamma(args.clone()), fx.person_agrees(args.clone())] {
            assert_refused(&answer, &folder, "project folder itself");
        }
    }
}
