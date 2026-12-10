use super::*;
use std::{fs, io};
use tamma_git::deps::{execute_share, SharePlan};

#[derive(Debug)]
struct InterruptedShare<'a> {
    fail_at: &'a str,
}

impl InterruptedShare<'_> {
    fn fails(&self, dst: &Path) -> bool {
        dst.file_name().is_some_and(|n| n == self.fail_at)
    }
}

impl ShareBackend for InterruptedShare<'_> {
    fn probe_cow(&self, _: &Path, _: &Path) -> CowSupport {
        CowSupport::Reflink
    }

    fn cow_clone(&self, _: CowSupport, src: &Path, dst: &Path) -> io::Result<()> {
        self.private_copy(src, dst)
    }

    fn private_copy(&self, src: &Path, dst: &Path) -> io::Result<()> {
        if self.fails(dst) {
            fs::create_dir(dst)?;
            fs::write(dst.join("partial"), b"incomplete")?;
            return Err(io::Error::other("interrupted copy"));
        }
        copy_tree(src, dst)
    }

    fn create_link(&self, src: &Path, dst: &Path) -> io::Result<()> {
        if self.fails(dst) {
            return Err(io::Error::other("interrupted link"));
        }
        FakeShareBackend::no_cow().create_link(src, dst)
    }
}

#[test]
fn a_failed_share_removes_earlier_entries_and_preserves_existing_data() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let wt = root.join("worktree");
    fs::create_dir(&wt).unwrap();
    fs::write(wt.join("existing"), "keep").unwrap();
    let project = root.join("project");
    for name in ["first", "second"] {
        fs::create_dir_all(project.join(name)).unwrap();
        fs::write(project.join(name).join("data"), name).unwrap();
    }
    let plan = SharePlan {
        ecosystem: Ecosystem::Npm,
        lockfile_rel: Some("package-lock.json".into()),
        lockfile_sha256: Some(String::new()),
        inputs_sha256: String::new(),
        dep_entries: ["existing", "first", "second"].map(str::to_owned).to_vec(),
        project_root: project.clone(),
    };
    for (confined, message) in [(false, "interrupted copy"), (true, "interrupted link")] {
        let err = execute_share(
            &plan,
            &wt,
            &InterruptedShare { fail_at: "second" },
            confined,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), message);
        assert_eq!(fs::read_dir(&wt).unwrap().count(), 1);
        assert_eq!(fs::read(wt.join("existing")).unwrap(), b"keep");
        for name in ["first", "second"] {
            assert_eq!(
                fs::read(project.join(name).join("data")).unwrap(),
                name.as_bytes()
            );
        }
    }
}

#[test]
fn failed_dependency_provision_persists_the_share_inputs_and_cleans_partial_files() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    init_repo(&project);
    let lock = r#"{"lockfileVersion":3,"packages":{}}"#;
    for (name, data) in [
        ("package.json", "{}"),
        ("package-lock.json", lock),
        (".gitignore", "node_modules/\n"),
    ] {
        fs::write(project.join(name), data).unwrap();
    }
    commit_all(&project, "fixture");
    fs::create_dir(project.join("node_modules")).unwrap();
    fs::write(project.join("node_modules/.package-lock.json"), lock).unwrap();
    let config = WorkspaceConfig::new(tmp.path().join("state"));
    let ws = Workspace::open(config.clone()).unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: Arc::new(InterruptedShare {
            fail_at: "node_modules",
        }),
        ..Default::default()
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: project,
            workflow_id: "interrupted".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let stored = Workspace::open(config)
        .unwrap()
        .get(&rec.worktree_id)
        .unwrap()
        .deps
        .unwrap();
    assert_eq!(Some(&stored), rec.deps.as_ref());
    assert_eq!(
        (stored.outcome, stored.mode),
        (DepsOutcome::Failed, DepsMode::None)
    );
    assert_eq!(
        stored.action_id.as_deref(),
        Some(DepsAction::Share.action_id())
    );
    assert!(stored.lockfile_sha256.is_some() && stored.inputs_sha256.is_some());
    assert!(fs::read_to_string(ws.setup_log_path(&rec.worktree_id))
        .unwrap()
        .contains("dependency share failed"));
    assert!(!rec.worktree_path.join("node_modules").exists());
}
