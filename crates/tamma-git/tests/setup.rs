//! Per-project worktree setup: runs once on create, in the background, with a clean env.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tamma_git::{
    port_base, CheckoutMode, CreateRequest, Ownership, SetupPlan, SetupStatus, Workspace,
    WorkspaceConfig,
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

struct Fx {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    ws: Arc<Workspace>,
    seen: Arc<Mutex<Vec<SetupStatus>>>,
}

fn fx(plan: SetupPlan) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
    git(&repo, &["config", "core.autocrlf", "false"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "hello\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let expected_root = repo.clone();
    ws.set_setup_hooks(
        Arc::new(move |root| {
            assert_eq!(root, expected_root);
            plan.clone()
        }),
        // A failed assertion elsewhere never poisons this for the setup thread.
        Arc::new(move |_, status| sink.lock().unwrap_or_else(|p| p.into_inner()).push(status)),
    );
    Fx {
        _tmp: tmp,
        repo,
        ws,
        seen,
    }
}

impl Fx {
    /// The statuses the hook was told so far (a copy, so no lock is held while asserting).
    fn seen(&self) -> Vec<SetupStatus> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn create(&self, wf: &str) -> tamma_git::WorktreeRecord {
        self.ws
            .create(&CreateRequest {
                repo_path: self.repo.clone(),
                workflow_id: wf.into(),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap()
    }
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn setup_runs_on_create_with_tamma_env_and_without_parent_secrets() {
    std::env::set_var("FAKE_SECRET_FOR_TEST", "fake-value-for-test");
    std::env::set_var("FAKE_PASSED_FOR_TEST", "passed-by-name");
    let fx = fx(SetupPlan::Run {
        command: "env > .setup-env.tmp && mv .setup-env.tmp setup-env.txt".into(),
        env: vec!["FAKE_PASSED_FOR_TEST".into()],
    });
    let rec = fx.create("wf-env");
    assert_eq!(rec.setup, Some(SetupStatus::Started));
    assert_eq!(rec.ownership_state, Ownership::Active);

    let dump = rec.worktree_path.join("setup-env.txt");
    wait_for("setup output", || dump.is_file());
    let env = std::fs::read_to_string(&dump).unwrap();
    let has = |line: String| env.lines().any(|l| l == line);
    assert!(has(format!("TAMMA_PROJECT_ROOT={}", fx.repo.display())));
    assert!(has(format!(
        "TAMMA_WORKTREE_PATH={}",
        rec.worktree_path.display()
    )));
    assert!(has(format!(
        "TAMMA_PORT_BASE={}",
        port_base(&rec.worktree_id)
    )));
    assert!(has("FAKE_PASSED_FOR_TEST=passed-by-name".into()));
    assert!(!env.contains("FAKE_SECRET_FOR_TEST"));

    let log = fx.ws.setup_log_path(&rec.worktree_id);
    wait_for("setup exit", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("[tamma] setup exited"))
    });
    // The passed value is never written to the log.
    assert!(!std::fs::read_to_string(&log)
        .unwrap()
        .contains("passed-by-name"));
    assert_eq!(
        fx.ws.get(&rec.worktree_id).unwrap().setup,
        Some(SetupStatus::Started)
    );
    assert_eq!(fx.seen(), [SetupStatus::Started]);
}

#[test]
fn no_script_is_recorded() {
    let fx = fx(SetupPlan::NoScript);
    let rec = fx.create("wf-none");
    assert_eq!(rec.setup, Some(SetupStatus::NoScript));
    assert_eq!(
        fx.ws.get(&rec.worktree_id).unwrap().setup,
        Some(SetupStatus::NoScript)
    );
    assert_eq!(fx.seen(), [SetupStatus::NoScript]);
}

#[test]
fn skipped_is_recorded() {
    let fx = fx(SetupPlan::Skip);
    let rec = fx.create("wf-skip");
    assert_eq!(rec.setup, Some(SetupStatus::Skipped));
}

#[test]
fn failing_script_is_failed_and_the_worktree_is_kept() {
    // `create` returns the record as it is once the setup started, and a script that exits at
    // once may already be recorded as failed by then. On Unix the script waits for the test's
    // go-ahead (about 10 s at most, so it never outlives the test), so the record returned is
    // always the one from before it fails.
    let command = if cfg!(unix) {
        "i=0; while [ ! -e .go-ahead ] && [ $i -lt 200 ]; do i=$((i+1)); sleep 0.05 2>/dev/null || sleep 1; done; exit 3"
    } else {
        "exit 3"
    };
    let fx = fx(SetupPlan::Run {
        command: command.into(),
        env: vec![],
    });
    let rec = fx.create("wf-fail");
    {
        // Written however this block ends, a failed assertion included.
        struct GoAhead(std::path::PathBuf);
        impl Drop for GoAhead {
            fn drop(&mut self) {
                let _ = std::fs::write(&self.0, "");
            }
        }
        let _go = GoAhead(rec.worktree_path.join(".go-ahead"));
        if cfg!(unix) {
            assert_eq!(rec.setup, Some(SetupStatus::Started));
        } else {
            assert!(matches!(
                rec.setup,
                Some(SetupStatus::Started | SetupStatus::Failed)
            ));
        }
    }
    // The record is saved first and the hook told after, so wait for the hook's report.
    wait_for("failed status reported", || {
        fx.seen().contains(&SetupStatus::Failed)
    });
    let after = fx.ws.get(&rec.worktree_id).unwrap();
    assert_eq!(after.setup, Some(SetupStatus::Failed));
    assert_eq!(after.ownership_state, Ownership::Active);
    assert!(after.worktree_path.join("README.md").is_file());
    assert_eq!(fx.seen(), [SetupStatus::Started, SetupStatus::Failed]);
}

#[test]
fn port_base_is_stable_per_worktree_and_differs_between_worktrees() {
    let fx = fx(SetupPlan::NoScript);
    let a = fx.create("wf-a");
    let b = fx.create("wf-b");
    assert_eq!(port_base(&a.worktree_id), port_base(&a.worktree_id));
    // Fixed ids so the check is not subject to a 1-in-2000 hash collision.
    assert_ne!(port_base("worktree-a"), port_base("worktree-b"));
    assert_ne!(a.worktree_id, b.worktree_id);
}

#[cfg(unix)]
#[test]
fn removing_a_worktree_stops_its_running_setup() {
    let fx = fx(SetupPlan::Run {
        command: "echo $$ > .setup.pid.tmp && mv .setup.pid.tmp setup.pid && sleep 60".into(),
        env: vec![],
    });
    let rec = fx.create("wf-remove");
    let pid_file = rec.worktree_path.join("setup.pid");
    wait_for("setup start", || pid_file.is_file());
    let pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .to_owned();
    let alive = |pid: &str| {
        Command::new("kill")
            .args(["-0", pid])
            .status()
            .unwrap()
            .success()
    };
    assert!(alive(&pid));

    fx.ws
        .remove(
            &rec.worktree_id,
            &tamma_git::RemoveOptions {
                force: true,
                expected_generation: None,
            },
        )
        .unwrap();
    assert!(!alive(&pid), "setup survived its worktree");
    // The watcher neither recreates the log nor reports on a removed worktree.
    std::thread::sleep(Duration::from_millis(600));
    assert!(!fx.ws.setup_log_path(&rec.worktree_id).exists());
    assert_eq!(fx.seen(), [SetupStatus::Started]);
}

#[test]
fn stacked_worktree_resolves_setup_in_the_original_project() {
    let fx = fx(SetupPlan::Skip);
    let parent = fx.create("parent");
    let req = CreateRequest {
        repo_path: parent.worktree_path,
        workflow_id: "child".into(),
        base_ref: "HEAD".into(),
        mode: CheckoutMode::Branch,
        start_from_origin: false,
    };
    let child = fx.ws.create_with_setup_root(&req, &fx.repo).unwrap();
    assert_eq!(
        fx.ws.get(&child.worktree_id).unwrap().setup,
        Some(SetupStatus::Skipped)
    );
}
