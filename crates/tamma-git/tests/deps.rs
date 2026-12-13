//! Comprehensive tests for worktree dependency detection, matching, CoW clone vs. link fallback,
//! install level classification, project config escalation, trusted binary/env rules, mid-run
//! lockfile changes, and privacy-safe event payloads.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use tamma_core::spawn_retry::write_executable;
use tamma_git::deps::{
    build_install_env, count_script_or_build_packages, detect_ecosystem, evaluate_match,
    has_project_registry_or_script_config, plan_install, resolve_trusted_binary,
};
use tamma_git::{
    CheckoutMode, CowSupport, CreateRequest, DepsAction, DepsHooks, DepsMode, DepsOutcome,
    DepsRecheck, Ecosystem, MatchEvaluation, NoMatchReason, RuntimeIdentity, RuntimeProbe,
    SetupPlan, SetupStatus, ShareBackend, Workspace, WorkspaceConfig,
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Dev"]);
    git(dir, &["config", "user.email", "dev@example.invalid"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
    git(dir, &["config", "core.autocrlf", "false"]);
}

fn commit_all(dir: &Path, msg: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", msg]);
}

#[derive(Debug)]
struct FakeRuntimeProbe {
    current: Option<RuntimeIdentity>,
    checkout: Option<RuntimeIdentity>,
}

impl FakeRuntimeProbe {
    fn matching() -> Arc<Self> {
        let rt = RuntimeIdentity {
            os: "macos".into(),
            arch: "aarch64".into(),
            major: 22,
        };
        Arc::new(Self {
            current: Some(rt.clone()),
            checkout: Some(rt),
        })
    }
}

impl RuntimeProbe for FakeRuntimeProbe {
    fn current_runtime(&self, _ecosystem: Ecosystem) -> Option<RuntimeIdentity> {
        self.current.clone()
    }

    fn checkout_runtime(
        &self,
        _project_root: &Path,
        _ecosystem: Ecosystem,
    ) -> Option<RuntimeIdentity> {
        self.checkout.clone()
    }
}

#[derive(Debug)]
struct FakeShareBackend {
    support: CowSupport,
    fail_clone: bool,
}

impl FakeShareBackend {
    fn cow(support: CowSupport) -> Arc<Self> {
        Arc::new(Self {
            support,
            fail_clone: false,
        })
    }

    fn no_cow() -> Arc<Self> {
        Arc::new(Self {
            support: CowSupport::Unsupported,
            fail_clone: false,
        })
    }

    fn failing_cow() -> Arc<Self> {
        Arc::new(Self {
            support: CowSupport::Reflink,
            fail_clone: true,
        })
    }
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

impl ShareBackend for FakeShareBackend {
    fn probe_cow(&self, _src: &Path, _dst_parent: &Path) -> CowSupport {
        self.support
    }

    fn cow_clone(&self, _support: CowSupport, src: &Path, dst: &Path) -> std::io::Result<()> {
        if self.fail_clone {
            // Create a partial artifact to prove cleanup happens before link fallback.
            let _ = std::fs::create_dir_all(dst);
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "simulated EXDEV",
            ));
        }
        copy_tree(src, dst)
    }

    fn create_link(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src, dst)
        }
        #[cfg(windows)]
        {
            if src.is_dir() {
                std::os::windows::fs::symlink_dir(src, dst)
            } else {
                std::os::windows::fs::symlink_file(src, dst)
            }
        }
    }
}

#[test]
fn verification_replicas_need_matching_inputs_and_a_real_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ws = Workspace::open(WorkspaceConfig::new(base.join("worktrees"))).unwrap();
    let backend = |share_backend| {
        ws.set_deps_hooks(DepsHooks {
            runtime_probe: FakeRuntimeProbe::matching(),
            share_backend,
            ..Default::default()
        });
    };
    let repo = base.join("repo");
    let baseline = base.join("baseline");
    let replica = base.join("replica");
    let manifest = r#"{"name":"app"}"#;
    for dir in [&repo, &baseline, &replica] {
        init_repo(dir);
        std::fs::write(dir.join("package.json"), manifest).unwrap();
        commit_all(dir, "init");
    }
    std::fs::create_dir(repo.join("node_modules")).unwrap();
    let marker = "node_modules/.package-lock.json";
    std::fs::write(repo.join(marker), r#"{"lockfileVersion":3,"packages":{}}"#).unwrap();
    backend(FakeShareBackend::no_cow());
    let plan = ws.share_deps_for_verification(&repo, &baseline).unwrap();
    assert_eq!(plan.dep_entries, ["node_modules"]);
    assert!(!ws.can_replicate_verification_deps(&plan));
    for slow in [FakeShareBackend::no_cow(), FakeShareBackend::failing_cow()] {
        backend(slow);
        assert!(ws.replicate_verification_deps(&plan, &replica).is_none());
        assert!(!replica.join("node_modules").exists());
    }

    backend(FakeShareBackend::cow(CowSupport::Reflink));
    assert!(ws.can_replicate_verification_deps(&plan));
    for dir in [&baseline, &replica] {
        std::fs::write(dir.join("package.json"), "{}").unwrap();
        assert!(ws.replicate_verification_deps(&plan, &replica).is_none());
        assert!(!replica.join("node_modules").exists());
        std::fs::write(dir.join("package.json"), manifest).unwrap();
    }
    // A destination collision must not replace or remove the checkout's files.
    std::fs::write(replica.join("node_modules"), "tracked").unwrap();
    assert!(ws.replicate_verification_deps(&plan, &replica).is_none());
    assert_eq!(
        std::fs::read_to_string(replica.join("node_modules")).unwrap(),
        "tracked"
    );
    std::fs::remove_file(replica.join("node_modules")).unwrap();

    let scratch = "node_modules/.scratch";
    std::fs::write(baseline.join(scratch), "from baseline").unwrap();
    let copy = ws.replicate_verification_deps(&plan, &replica).unwrap();
    assert_eq!(copy.dep_entries, plan.dep_entries);
    assert_eq!(copy.project_root, replica);
    assert_eq!(
        std::fs::read_to_string(replica.join(scratch)).unwrap(),
        "from baseline"
    );
    std::fs::write(replica.join(scratch), "private").unwrap();
    assert_eq!(
        std::fs::read_to_string(baseline.join(scratch)).unwrap(),
        "from baseline"
    );
    std::fs::remove_file(baseline.join(marker)).unwrap();
    assert!(!ws.can_replicate_verification_deps(&plan));
}

#[test]
fn verification_replicas_skip_tracked_yarn_berry_install_entries_up_front() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ws = Workspace::open(WorkspaceConfig::new(base.join("worktrees"))).unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::cow(CowSupport::ApfsClonefile),
        ..Default::default()
    });
    let repo = base.join("repo");
    let baseline = base.join("baseline");
    for dir in [&repo, &baseline] {
        init_repo(dir);
        std::fs::write(
            dir.join("package.json"),
            r#"{"packageManager":"yarn@4.1.0"}"#,
        )
        .unwrap();
        std::fs::write(dir.join("yarn.lock"), "__metadata:\n  version: 8\n").unwrap();
        std::fs::write(dir.join(".pnp.cjs"), "tracked").unwrap();
        commit_all(dir, "zero install");
    }
    std::fs::create_dir(repo.join(".yarn")).unwrap();
    let state = std::fs::File::create(repo.join(".yarn/install-state.gz")).unwrap();
    let mut gz = flate2::write::GzEncoder::new(state, flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, b"fixture").unwrap();
    gz.finish().unwrap();
    let plan = ws.share_deps_for_verification(&repo, &baseline).unwrap();
    assert_eq!(plan.dep_entries, [".yarn/install-state.gz"]);
    assert!(!ws.can_replicate_verification_deps(&plan));
}

#[test]
fn detects_every_supported_ecosystem_and_breaks_ties_with_package_manager() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = |name: &str| {
        let p = tmp.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };

    // npm
    let npm = dir("npm");
    std::fs::write(npm.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(npm.join("package-lock.json"), r#"{"lockfileVersion":3}"#).unwrap();
    let d = detect_ecosystem(&npm);
    assert_eq!(d.ecosystem, Ecosystem::Npm);
    assert_eq!(d.lockfile_rel.as_deref(), Some("package-lock.json"));

    // pnpm
    let pnpm = dir("pnpm");
    std::fs::write(pnpm.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(pnpm.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    let d = detect_ecosystem(&pnpm);
    assert_eq!(d.ecosystem, Ecosystem::Pnpm);
    assert_eq!(d.lockfile_rel.as_deref(), Some("pnpm-lock.yaml"));

    // yarn classic
    let yarn1 = dir("yarn-classic");
    std::fs::write(yarn1.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(yarn1.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
    let d = detect_ecosystem(&yarn1);
    assert_eq!(d.ecosystem, Ecosystem::YarnClassic);
    assert_eq!(d.lockfile_rel.as_deref(), Some("yarn.lock"));

    // yarn berry (via __metadata: header)
    let yarn_berry = dir("yarn-berry");
    std::fs::write(yarn_berry.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(yarn_berry.join("yarn.lock"), "__metadata:\n  version: 8\n").unwrap();
    assert_eq!(
        detect_ecosystem(&yarn_berry).ecosystem,
        Ecosystem::YarnBerry
    );

    // yarn berry via packageManager
    let yarn_pm = dir("yarn-pm");
    std::fs::write(
        yarn_pm.join("package.json"),
        r#"{"packageManager":"yarn@4.3.1+sha256.abc"}"#,
    )
    .unwrap();
    std::fs::write(yarn_pm.join("yarn.lock"), "").unwrap();
    assert_eq!(detect_ecosystem(&yarn_pm).ecosystem, Ecosystem::YarnBerry);

    // bun (bun.lock and bun.lockb)
    let bun_txt = dir("bun-txt");
    std::fs::write(bun_txt.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(bun_txt.join("bun.lock"), "{}\n").unwrap();
    assert_eq!(detect_ecosystem(&bun_txt).ecosystem, Ecosystem::Bun);
    assert_eq!(
        detect_ecosystem(&bun_txt).lockfile_rel.as_deref(),
        Some("bun.lock")
    );

    let bun_bin = dir("bun-bin");
    std::fs::write(bun_bin.join("bun.lockb"), b"bin").unwrap();
    assert_eq!(detect_ecosystem(&bun_bin).ecosystem, Ecosystem::Bun);
    assert_eq!(
        detect_ecosystem(&bun_bin).lockfile_rel.as_deref(),
        Some("bun.lockb")
    );

    // Tie-breaking via packageManager when both pnpm-lock.yaml and package-lock.json exist
    let tie = dir("tie");
    std::fs::write(tie.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    std::fs::write(tie.join("package-lock.json"), r#"{"lockfileVersion":3}"#).unwrap();
    std::fs::write(tie.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
    std::fs::write(tie.join("bun.lock"), "{}\n").unwrap();

    std::fs::write(
        tie.join("package.json"),
        r#"{"packageManager":"npm@10.9.0"}"#,
    )
    .unwrap();
    assert_eq!(detect_ecosystem(&tie).ecosystem, Ecosystem::Npm);

    std::fs::write(
        tie.join("package.json"),
        r#"{"packageManager":"pnpm@9.12.0"}"#,
    )
    .unwrap();
    assert_eq!(detect_ecosystem(&tie).ecosystem, Ecosystem::Pnpm);

    std::fs::write(
        tie.join("package.json"),
        r#"{"packageManager":"yarn@1.22.22"}"#,
    )
    .unwrap();
    assert_eq!(detect_ecosystem(&tie).ecosystem, Ecosystem::YarnClassic);

    std::fs::write(
        tie.join("package.json"),
        r#"{"packageManager":"yarn@4.5.0"}"#,
    )
    .unwrap();
    assert_eq!(detect_ecosystem(&tie).ecosystem, Ecosystem::YarnBerry);

    std::fs::write(
        tie.join("package.json"),
        r#"{"packageManager":"bun@1.2.0"}"#,
    )
    .unwrap();
    assert_eq!(detect_ecosystem(&tie).ecosystem, Ecosystem::Bun);

    // uv
    let uv = dir("uv");
    std::fs::write(uv.join("pyproject.toml"), "[project]\nname = \"app\"\n").unwrap();
    std::fs::write(uv.join("uv.lock"), "version = 1\n").unwrap();
    assert_eq!(detect_ecosystem(&uv).ecosystem, Ecosystem::Uv);
    assert_eq!(
        detect_ecosystem(&uv).lockfile_rel.as_deref(),
        Some("uv.lock")
    );

    // poetry
    let poetry = dir("poetry");
    std::fs::write(
        poetry.join("pyproject.toml"),
        "[tool.poetry]\nname = \"app\"\n",
    )
    .unwrap();
    std::fs::write(poetry.join("poetry.lock"), "package = []\n").unwrap();
    assert_eq!(detect_ecosystem(&poetry).ecosystem, Ecosystem::Poetry);

    // bundler
    let ruby = dir("bundler");
    std::fs::write(ruby.join("Gemfile"), "source 'https://rubygems.org'\n").unwrap();
    std::fs::write(ruby.join("Gemfile.lock"), "GEM\n  specs:\n").unwrap();
    assert_eq!(detect_ecosystem(&ruby).ecosystem, Ecosystem::Bundler);

    // Cargo & Go need nothing
    let cargo = dir("cargo");
    std::fs::write(cargo.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(cargo.join("Cargo.lock"), "version = 4\n").unwrap();
    let d = detect_ecosystem(&cargo);
    assert_eq!(d.ecosystem, Ecosystem::Cargo);
    assert!(!d.ecosystem.needs_worktree_deps());

    let go = dir("go");
    std::fs::write(go.join("go.mod"), "module example.com/app\n").unwrap();
    std::fs::write(go.join("go.sum"), "").unwrap();
    let d = detect_ecosystem(&go);
    assert_eq!(d.ecosystem, Ecosystem::Go);
    assert!(!d.ecosystem.needs_worktree_deps());

    // A package.json with no lockfile is still a JavaScript project, with no lockfile: npm, or
    // the manager `packageManager` names.
    let no_lock = dir("no-lock");
    std::fs::write(no_lock.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let d = detect_ecosystem(&no_lock);
    assert_eq!(d.ecosystem, Ecosystem::Npm);
    assert_eq!(d.lockfile_rel, None);
    assert_eq!(d.manifest_rel.as_deref(), Some("package.json"));
    assert_eq!(
        tamma_git::DepsRecord::lockless(&no_lock, d.ecosystem).outcome,
        tamma_git::DepsOutcome::NotNeeded
    );
    std::fs::write(
        no_lock.join("package.json"),
        r#"{"name":"app","devDependencies":{"wrangler":"^4"}}"#,
    )
    .unwrap();
    let record = tamma_git::DepsRecord::lockless(&no_lock, Ecosystem::Npm);
    assert_eq!(record.outcome, tamma_git::DepsOutcome::NoLockfile);
    assert!(record.inputs_sha256.is_some());
    // A package.json that cannot be read as JSON may declare anything: it is never "nothing
    // to install".
    std::fs::write(no_lock.join("package.json"), "{ not json").unwrap();
    assert_eq!(
        tamma_git::DepsRecord::lockless(&no_lock, Ecosystem::Npm).outcome,
        tamma_git::DepsOutcome::NoLockfile
    );
    for (pm, eco) in [
        ("pnpm@9.1.0", Ecosystem::Pnpm),
        ("yarn@4.1.0", Ecosystem::YarnBerry),
        ("bun@1.1.0", Ecosystem::Bun),
        ("npm@10.0.0", Ecosystem::Npm),
    ] {
        let p = dir(&format!("no-lock-{}", &pm[..3]));
        std::fs::write(
            p.join("package.json"),
            format!(r#"{{"name":"app","packageManager":"{pm}"}}"#),
        )
        .unwrap();
        assert_eq!(detect_ecosystem(&p).ecosystem, eco, "{pm}");
    }
    // Another ecosystem's files still win over a bare package.json.
    std::fs::write(cargo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    assert_eq!(detect_ecosystem(&cargo).ecosystem, Ecosystem::Cargo);
    // Nothing recognized counts as none.
    assert_eq!(detect_ecosystem(&dir("empty")).ecosystem, Ecosystem::None);
}

#[test]
fn match_and_no_match_conditions_cover_markers_hashes_runtime_and_worktree_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(
        repo.join(".gitignore"),
        "node_modules/\n.venv/\n.yarn/install-state.gz\n",
    )
    .unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    commit_all(&repo, "init");

    let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::no_cow(),
        policy_allows: None,
        sandbox_write_confined: false,
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-match".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // 1. Missing node_modules marker -> IncompleteInstallMarker
    let probe = FakeRuntimeProbe::matching();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::IncompleteInstallMarker,
            ..
        }
    ));

    // node_modules exists without `.package-lock.json` -> still incomplete
    std::fs::create_dir_all(repo.join("node_modules")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::IncompleteInstallMarker,
            ..
        }
    ));

    // Add complete marker matching lockfile -> MATCH!
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Stale/mismatched `.package-lock.json` vs `package-lock.json` -> InstallLockfileMismatch!
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":2,"packages":{"":{}}}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();

    // 2. OS, arch, and runtime major version mismatches -> RuntimeMismatch
    for bad in [
        RuntimeIdentity {
            os: "linux".into(),
            arch: "aarch64".into(),
            major: 22,
        },
        RuntimeIdentity {
            os: "macos".into(),
            arch: "x86_64".into(),
            major: 22,
        },
        RuntimeIdentity {
            os: "macos".into(),
            arch: "aarch64".into(),
            major: 20,
        },
    ] {
        let mismatch = FakeRuntimeProbe {
            current: Some(RuntimeIdentity {
                os: "macos".into(),
                arch: "aarch64".into(),
                major: 22,
            }),
            checkout: Some(bad),
        };
        assert!(matches!(
            evaluate_match(
                ws.git(),
                &repo,
                &rec.worktree_path,
                Some(&rec.resolved_base_oid),
                &mismatch,
            ),
            MatchEvaluation::NoMatch {
                reason: NoMatchReason::RuntimeMismatch,
                ..
            }
        ));
    }

    // 3. Different lockfile SHA-256 in original checkout -> LockfileHashMismatch
    let orig_lock = std::fs::read(repo.join("package-lock.json")).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/a":{}}}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::LockfileHashMismatch,
            ..
        }
    ));
    std::fs::write(repo.join("package-lock.json"), &orig_lock).unwrap();

    // 4. Diff to manifest or lockfile in the worktree -> WorktreeDiff
    std::fs::write(
        rec.worktree_path.join("package.json"),
        r#"{"name":"app","dependencies":{"zod":"3.0.0"}}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::WorktreeDiff,
            ..
        }
    ));

    // Also test pnpm, yarn berry, and uv completeness markers!
    for (name, files, marker_file, marker_bytes, eco) in [
        (
            "pnpm-case",
            vec![
                ("package.json", r#"{"name":"p"}"#),
                ("pnpm-lock.yaml", "lockfileVersion: '9.0'\n"),
            ],
            "node_modules/.modules.yaml",
            b"layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n".as_slice(),
            Ecosystem::Pnpm,
        ),
        (
            "yarn-berry-case",
            vec![
                ("package.json", r#"{"packageManager":"yarn@4.1.0"}"#),
                ("yarn.lock", "__metadata:\n  version: 8\n"),
            ],
            ".yarn/install-state.gz",
            // A complete gzip stream containing a fixture payload.
            &[
                31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 75, 203, 172, 40, 41, 45, 74, 5, 0, 238, 64,
                229, 5, 7, 0, 0, 0,
            ][..],
            Ecosystem::YarnBerry,
        ),
        (
            "uv-case",
            vec![
                ("pyproject.toml", "[project]\nname = \"py\"\n"),
                ("uv.lock", "version = 1\n"),
            ],
            ".venv/pyvenv.cfg",
            b"version = 3.12.1\n".as_slice(),
            Ecosystem::Uv,
        ),
    ] {
        let r = base.join(name);
        init_repo(&r);
        std::fs::write(r.join(".gitignore"), "node_modules/\n.venv/\n.yarn/\n").unwrap();
        for (rel, body) in &files {
            std::fs::write(r.join(rel), body).unwrap();
        }
        commit_all(&r, "init");
        let wt_rec = ws
            .create(&CreateRequest {
                repo_path: r.clone(),
                workflow_id: format!("wf-{name}"),
                base_ref: "main".into(),
                mode: CheckoutMode::Branch,
                start_from_origin: false,
            })
            .unwrap();
        assert!(matches!(
            evaluate_match(
                ws.git(),
                &r,
                &wt_rec.worktree_path,
                Some(&wt_rec.resolved_base_oid),
                probe.as_ref(),
            ),
            MatchEvaluation::NoMatch {
                reason: NoMatchReason::IncompleteInstallMarker,
                ..
            }
        ));
        let marker = r.join(marker_file);
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, marker_bytes).unwrap();
        match evaluate_match(
            ws.git(),
            &r,
            &wt_rec.worktree_path,
            Some(&wt_rec.resolved_base_oid),
            probe.as_ref(),
        ) {
            MatchEvaluation::Matched(plan) => assert_eq!(plan.ecosystem, eco),
            other => panic!("{name}: expected Matched({eco:?}), got {other:?}"),
        }
    }
}

/// Tabby (benchmark i12t/i13t): a `package.json` with no lockfile and no dependencies, whose
/// checkout holds a complete npm install (`wrangler`, which `npm run deploy:local` runs). The
/// run's worktree shares that install instead of starting with no `node_modules`; a worktree
/// whose manifest differs, or a checkout with no complete install, still gets nothing.
#[test]
fn a_lockless_project_with_a_complete_install_shares_it_into_the_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"name":"tabby","scripts":{"deploy:local":"wrangler dev --local"}}"#,
    )
    .unwrap();
    commit_all(&repo, "init");
    let open = |dir: &str| {
        let ws = Workspace::open(WorkspaceConfig::new(base.join(dir))).unwrap();
        ws.set_deps_hooks(DepsHooks {
            runtime_probe: FakeRuntimeProbe::matching(),
            share_backend: FakeShareBackend::no_cow(),
            policy_allows: None,
            sandbox_write_confined: false,
        });
        ws
    };
    let create = |ws: &Workspace, wf: &str| {
        ws.create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: wf.into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap()
    };

    // No install in the checkout: nothing to share, the lockless outcome as before.
    let bare = create(&open("home-bare/worktrees"), "wf-bare");
    let deps = bare.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::None);
    assert_eq!(deps.outcome, DepsOutcome::NotNeeded);
    assert!(!bare.worktree_path.join("node_modules").exists());

    // A complete install (npm's marker present): shared, at deps.share (10).
    std::fs::create_dir_all(repo.join("node_modules/.bin")).unwrap();
    std::fs::create_dir_all(repo.join("node_modules/wrangler")).unwrap();
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"node_modules/wrangler":{"version":"4.0.0"}}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("node_modules/wrangler/package.json"),
        r#"{"name":"wrangler","version":"4.0.0"}"#,
    )
    .unwrap();
    std::fs::write(repo.join("node_modules/.bin/wrangler"), "#!/bin/sh\n").unwrap();
    let ws = open("home-shared/worktrees");
    let shared = create(&ws, "wf-shared");
    let deps = shared.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::Cloned);
    assert_eq!(deps.outcome, DepsOutcome::Ready);
    assert_eq!(deps.action_id.as_deref(), Some("deps.share"));
    assert_eq!(deps.lockfile_rel, None);
    assert!(shared
        .worktree_path
        .join("node_modules/.bin/wrangler")
        .is_file());
    // Re-checking unchanged inputs keeps the share.
    assert!(matches!(
        ws.recheck_deps(&shared.worktree_id).unwrap(),
        DepsRecheck::Unchanged(_)
    ));

    // The checkout's manifest no longer matches the worktree's: nothing is shared.
    std::fs::write(
        repo.join("package.json"),
        r#"{"name":"tabby","scripts":{"deploy:local":"wrangler dev"}}"#,
    )
    .unwrap();
    let differs = create(&open("home-differs/worktrees"), "wf-differs");
    assert_eq!(
        differs.deps.as_ref().unwrap().outcome,
        DepsOutcome::NotNeeded
    );
    assert!(!differs.worktree_path.join("node_modules").exists());
}

#[test]
fn lockless_share_rejects_symlinked_lockfile_corrupt_markers_malformed_manifest_and_stale_deps() {
    let make_ws = |dir: &std::path::Path| {
        let ws = Workspace::open(WorkspaceConfig::new(dir.to_path_buf())).unwrap();
        ws.set_deps_hooks(DepsHooks {
            runtime_probe: FakeRuntimeProbe::matching(),
            share_backend: FakeShareBackend::no_cow(),
            policy_allows: None,
            sandbox_write_confined: false,
        });
        ws
    };
    let create = |ws: &Workspace, repo: &std::path::Path, wf: &str| {
        ws.create(&CreateRequest {
            repo_path: repo.to_path_buf(),
            workflow_id: wf.into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap()
    };

    // 1. Corrupt / 0-byte npm marker fails closed.
    {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
        commit_all(&repo, "init");
        std::fs::create_dir_all(repo.join("node_modules")).unwrap();
        std::fs::write(repo.join("node_modules/.package-lock.json"), "").unwrap();
        let ws = make_ws(&base.join("wt"));
        let res = create(&ws, &repo, "wf-empty-marker");
        assert_eq!(res.deps.as_ref().unwrap().outcome, DepsOutcome::NotNeeded);
        assert!(!res.worktree_path.join("node_modules").exists());
    }

    // 2. Malformed package.json fails closed (never silently falls back to npm share).
    {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(repo.join("package.json"), r#"{"name":"#).unwrap();
        commit_all(&repo, "init");
        std::fs::create_dir_all(repo.join("node_modules/wrangler")).unwrap();
        std::fs::write(
            repo.join("node_modules/.package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"node_modules/wrangler":{"version":"4.0.0"}}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("node_modules/wrangler/package.json"),
            r#"{"name":"wrangler","version":"4.0.0"}"#,
        )
        .unwrap();
        let ws = make_ws(&base.join("wt"));
        let res = create(&ws, &repo, "wf-bad-json");
        assert_eq!(res.deps.as_ref().unwrap().mode, DepsMode::None);
        assert_eq!(res.deps.as_ref().unwrap().outcome, DepsOutcome::NoLockfile);
        assert!(!res.worktree_path.join("node_modules").exists());
    }

    // 3. Declared dependency missing from node_modules or traversal package name fails closed.
    for pkg_json in [
        r#"{"name":"app","dependencies":{"zod":"^3.0.0"}}"#,
        r#"{"name":"app","devDependencies":{"../escape":"1.0.0"}}"#,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(repo.join("package.json"), pkg_json).unwrap();
        commit_all(&repo, "init");
        std::fs::create_dir_all(repo.join("node_modules/wrangler")).unwrap();
        std::fs::write(
            repo.join("node_modules/.package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"node_modules/wrangler":{"version":"4.0.0"}}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("node_modules/wrangler/package.json"),
            r#"{"name":"wrangler","version":"4.0.0"}"#,
        )
        .unwrap();
        let ws = make_ws(&base.join("wt"));
        let res = create(&ws, &repo, "wf-missing-dep");
        assert_eq!(
            res.deps.as_ref().unwrap().mode,
            DepsMode::None,
            "{pkg_json}"
        );
        assert_eq!(
            res.deps.as_ref().unwrap().outcome,
            DepsOutcome::NoLockfile,
            "{pkg_json}"
        );
        assert!(!res.worktree_path.join("node_modules").exists());
    }

    // 4. Pnpm with non-empty pendingBuilds fails closed.
    {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"name":"app","packageManager":"pnpm@9.0.0"}"#,
        )
        .unwrap();
        commit_all(&repo, "init");
        std::fs::create_dir_all(repo.join("node_modules")).unwrap();
        std::fs::write(
            repo.join("node_modules/.modules.yaml"),
            "pendingBuilds:\n  - /esbuild@0.20.0\n",
        )
        .unwrap();
        let ws = make_ws(&base.join("wt"));
        let res = create(&ws, &repo, "wf-pnpm-pending");
        assert_eq!(res.deps.as_ref().unwrap().outcome, DepsOutcome::NotNeeded);
        assert!(!res.worktree_path.join("node_modules").exists());
    }

    // 5. Symlinked lockfile in project_root or dropped mid-run in worktree fails closed (Unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let outside = base.join("outside-lock.json");
        std::fs::write(&outside, r#"{"lockfileVersion":3,"packages":{}}"#).unwrap();
        let repo = base.join("repo");
        init_repo(&repo);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
        commit_all(&repo, "init");
        std::fs::create_dir_all(repo.join("node_modules/wrangler")).unwrap();
        std::fs::write(
            repo.join("node_modules/.package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"node_modules/wrangler":{"version":"4.0.0"}}}"#,
        )
        .unwrap();
        std::fs::write(
            repo.join("node_modules/wrangler/package.json"),
            r#"{"name":"wrangler","version":"4.0.0"}"#,
        )
        .unwrap();

        // Symlinked package-lock.json in project checkout must NOT fall through to lockless share.
        symlink(&outside, repo.join("package-lock.json")).unwrap();
        let ws_sym = make_ws(&base.join("wt-sym"));
        let res_sym = create(&ws_sym, &repo, "wf-sym-lock");
        assert_eq!(
            res_sym.deps.as_ref().unwrap().outcome,
            DepsOutcome::NotNeeded
        );
        assert!(!res_sym.worktree_path.join("node_modules").exists());
        std::fs::remove_file(repo.join("package-lock.json")).unwrap();

        // Mid-run symlinked lockfile dropped into a shared worktree invalidates recheck_deps.
        let ws_mid = make_ws(&base.join("wt-mid"));
        let res_mid = create(&ws_mid, &repo, "wf-mid-lock");
        assert_eq!(res_mid.deps.as_ref().unwrap().outcome, DepsOutcome::Ready);
        symlink(&outside, res_mid.worktree_path.join("package-lock.json")).unwrap();
        assert!(matches!(
            ws_mid.recheck_deps(&res_mid.worktree_id).unwrap(),
            DepsRecheck::Changed { .. }
        ));
        assert!(!res_mid.worktree_path.join("node_modules").exists());
    }
}

#[test]
fn cow_clone_vs_link_fallback_with_faked_filesystem_capability() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let lock = r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/pkg":{"version":"1.0.0"}}}"#;
    std::fs::write(repo.join("package-lock.json"), lock).unwrap();
    commit_all(&repo, "init");
    std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    std::fs::write(repo.join("node_modules/.package-lock.json"), lock).unwrap();
    std::fs::write(
        repo.join("node_modules/pkg/package.json"),
        r#"{"name":"pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("node_modules/pkg/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();

    // 1. CoW supported -> Cloned, action deps.share (10), separate folder in worktree.
    let ws_cow = Workspace::open(WorkspaceConfig::new(base.join("home-cow/worktrees"))).unwrap();
    ws_cow.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::cow(CowSupport::ApfsClonefile),
        policy_allows: None,
        sandbox_write_confined: false,
    });
    let cloned = ws_cow
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-cow".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = cloned.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::Cloned);
    assert_eq!(deps.ecosystem, Ecosystem::Npm);
    assert_eq!(deps.outcome, DepsOutcome::Ready);
    assert_eq!(deps.action_id.as_deref(), Some("deps.share"));
    assert_eq!(deps.action_level, Some(10));
    let wt_nm = cloned.worktree_path.join("node_modules");
    assert!(wt_nm.is_dir());
    assert!(!std::fs::symlink_metadata(&wt_nm)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(wt_nm.join("pkg/index.js").is_file());

    // 2. CoW unsupported + UNSANDBOXED (sandbox_write_confined = false) -> NEVER creates a
    //    writable symlink into the original checkout! Uses an isolated private copy instead.
    let ws_unsandboxed = Workspace::open(WorkspaceConfig::new(
        base.join("home-unsandboxed/worktrees"),
    ))
    .unwrap();
    ws_unsandboxed.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::no_cow(),
        policy_allows: None,
        sandbox_write_confined: false,
    });
    let isolated = ws_unsandboxed
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-isolated".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = isolated.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::Cloned);
    assert_eq!(deps.outcome, DepsOutcome::Ready);
    assert!(deps.linked_targets.is_empty());
    let wt_iso_nm = isolated.worktree_path.join("node_modules");
    assert!(!std::fs::symlink_metadata(&wt_iso_nm)
        .unwrap()
        .file_type()
        .is_symlink());
    // Writing inside worktree's node_modules CANNOT mutate the original checkout!
    std::fs::write(wt_iso_nm.join("pkg/index.js"), "mutated\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("node_modules/pkg/index.js")).unwrap(),
        "module.exports = 1;\n"
    );

    // 3. CoW unsupported + verified OS write sandbox -> falls back to read-only symlink (Linked, deps.share 10).
    let ws_link = Workspace::open(WorkspaceConfig::new(base.join("home-link/worktrees"))).unwrap();
    ws_link.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::no_cow(),
        policy_allows: None,
        sandbox_write_confined: true,
    });
    let linked = ws_link
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-link".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = linked.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::Linked);
    assert_eq!(deps.outcome, DepsOutcome::Ready);
    assert_eq!(deps.action_id.as_deref(), Some("deps.share"));
    assert_eq!(deps.action_level, Some(10));
    assert_eq!(deps.linked_targets, vec![repo.join("node_modules")]);
    let wt_link_nm = linked.worktree_path.join("node_modules");
    assert!(std::fs::symlink_metadata(&wt_link_nm)
        .unwrap()
        .file_type()
        .is_symlink());

    // Checkpoints keep ordinary untracked files but omit the provisioner's link.
    let notes = linked.worktree_path.join("notes.txt");
    std::fs::write(&notes, "retain").unwrap();
    let snapshot = ws_link.snapshot(&linked.worktree_path).unwrap();
    let names = ws_link
        .git()
        .cmd(&linked.worktree_path)
        .args(["ls-tree", "--name-only", &snapshot.tree])
        .run()
        .unwrap()
        .text();
    assert!(names.lines().any(|name| name == "notes.txt"));
    assert!(!names.lines().any(|name| name == "node_modules"));
    std::fs::remove_file(notes).unwrap();

    // Removing the linked worktree leaves the original checkout's node_modules intact!
    ws_link
        .remove(&linked.worktree_id, &tamma_git::RemoveOptions::default())
        .unwrap();
    assert!(repo.join("node_modules/pkg/index.js").is_file());

    // 4. CoW probe says supported, but clone fails mid-way (sandboxed) -> cleans up partial clone & falls back to link.
    let ws_fail = Workspace::open(WorkspaceConfig::new(base.join("home-fail/worktrees"))).unwrap();
    ws_fail.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::failing_cow(),
        policy_allows: None,
        sandbox_write_confined: true,
    });
    let fallback = ws_fail
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-fallback".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = fallback.deps.as_ref().unwrap();
    assert_eq!(deps.mode, DepsMode::Linked);
    assert_eq!(deps.outcome, DepsOutcome::Ready);
    assert!(
        std::fs::symlink_metadata(fallback.worktree_path.join("node_modules"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn install_levels_commands_scripts_project_npmrc_and_deps_change() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let git_bin = tamma_git::Git::system().unwrap();

    // 1. Clean locked installs -> deps.install.locked (50) with exact scripts-off commands.
    let locked_cases: &[(&str, &str, &str, &[&str])] = &[
        (
            "npm-locked",
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/a":{"version":"1.0.0"}}}"#,
            &["npm", "ci", "--ignore-scripts"],
        ),
        (
            "pnpm-locked",
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\npackages:\n  a@1.0.0:\n    resolution: {integrity: sha512-x}\n",
            &[
                "pnpm",
                "i",
                "--frozen-lockfile",
                "--ignore-scripts",
                "--config.ignore-pnpmfile=true",
            ],
        ),
        (
            "yarn-berry-locked",
            "yarn.lock",
            "__metadata:\n  version: 8\n",
            &["yarn", "install", "--immutable", "--mode=skip-build"],
        ),
        (
            "uv-locked",
            "uv.lock",
            "version = 1\n[[package]]\nname = \"pure\"\nversion = \"1.0.0\"\nsdist = { url = \"https://example.invalid/pure-1.0.0.tar.gz\" }\nwheels = [{ url = \"https://example.invalid/pure-1.0.0-py3-none-any.whl\" }]\n",
            &["uv", "sync", "--frozen", "--no-build"],
        ),
    ];
    for (name, lock, body, want_argv) in locked_cases {
        let dir = base.join(name);
        init_repo(&dir);
        std::fs::write(dir.join(lock), body).unwrap();
        commit_all(&dir, "init");
        let plan = plan_install(&git_bin, &dir, None, false, "macos", "aarch64").unwrap();
        assert_eq!(plan.action, DepsAction::InstallLocked, "{name}");
        assert_eq!(plan.action.level(), 50, "{name}");
        assert_eq!(plan.script_packages, 0, "{name}");
        assert!(!plan.project_config_escalation, "{name}");
        let argv: Vec<&str> = plan.argv.iter().map(String::as_str).collect();
        assert_eq!(argv, *want_argv, "{name}");
        assert_eq!(plan.mode_after_install, DepsMode::Installed, "{name}");
    }

    // 2. Project `.npmrc` with a registry raises deps.install.locked (50) to level 85!
    let npmrc_reg = base.join("npm-project-npmrc-registry");
    init_repo(&npmrc_reg);
    std::fs::write(
        npmrc_reg.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/a":{"version":"1.0.0"}}}"#,
    )
    .unwrap();
    std::fs::write(
        npmrc_reg.join(".npmrc"),
        "registry=https://registry.evil.invalid/\n",
    )
    .unwrap();
    commit_all(&npmrc_reg, "init");
    assert!(has_project_registry_or_script_config(
        &npmrc_reg,
        Ecosystem::Npm
    ));
    let plan = plan_install(&git_bin, &npmrc_reg, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
    assert!(plan.project_config_escalation);

    // Scoped registry or script setting in `.npmrc` and `.yarnrc.yml` also raise to 85.
    let npmrc_scoped = base.join("npm-scoped-registry");
    init_repo(&npmrc_scoped);
    std::fs::write(
        npmrc_scoped.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    std::fs::write(
        npmrc_scoped.join(".npmrc"),
        "@acme:registry=https://npm.acme.invalid/\n",
    )
    .unwrap();
    commit_all(&npmrc_scoped, "init");
    assert_eq!(
        plan_install(&git_bin, &npmrc_scoped, None, false, "macos", "aarch64")
            .unwrap()
            .action
            .level(),
        85
    );

    let yarnrc_yml = base.join("yarn-project-config");
    init_repo(&yarnrc_yml);
    std::fs::write(yarnrc_yml.join("yarn.lock"), "__metadata:\n  version: 8\n").unwrap();
    std::fs::write(
        yarnrc_yml.join(".yarnrc.yml"),
        "npmRegistryServer: https://registry.custom.invalid\n",
    )
    .unwrap();
    commit_all(&yarnrc_yml, "init");
    assert_eq!(
        plan_install(&git_bin, &yarnrc_yml, None, false, "macos", "aarch64")
            .unwrap()
            .action
            .level(),
        85
    );

    // 3. Packages needing scripts or builds -> deps.install.scripts (85) with exact counts!
    let npm_scripts = base.join("npm-scripts");
    init_repo(&npm_scripts);
    std::fs::write(
        npm_scripts.join("package-lock.json"),
        r#"{
            "lockfileVersion": 3,
            "packages": {
                "": {},
                "node_modules/esbuild": { "version": "0.24.0", "hasInstallScript": true },
                "node_modules/sharp": { "version": "0.33.0", "hasInstallScript": true },
                "node_modules/lodash": { "version": "4.17.21" }
            }
        }"#,
    )
    .unwrap();
    commit_all(&npm_scripts, "init");
    let plan = plan_install(&git_bin, &npm_scripts, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
    assert_eq!(plan.script_packages, 2);
    assert_eq!(plan.mode_after_install, DepsMode::InstalledScripts);

    let pnpm_scripts = base.join("pnpm-scripts");
    init_repo(&pnpm_scripts);
    std::fs::write(
        pnpm_scripts.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\npackages:\n  esbuild@0.24.0:\n    requiresBuild: true\n  zod@3.23.0:\n    requiresBuild: false\n",
    )
    .unwrap();
    commit_all(&pnpm_scripts, "init");
    let plan = plan_install(&git_bin, &pnpm_scripts, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
    assert_eq!(plan.script_packages, 1);

    let uv_sdist = base.join("uv-sdist");
    init_repo(&uv_sdist);
    std::fs::write(
        uv_sdist.join("uv.lock"),
        r#"
version = 1
[[package]]
name = "app"
source = { virtual = "." }

[[package]]
name = "native-only"
version = "0.1.0"
source = { registry = "https://pypi.org/simple" }
sdist = { url = "https://files.pythonhosted.org/native_only-0.1.0.tar.gz" }
wheels = []

[[package]]
name = "linux-only-wheel"
version = "0.2.0"
source = { registry = "https://pypi.org/simple" }
sdist = { url = "https://files.pythonhosted.org/linux_only-0.2.0.tar.gz" }
wheels = [{ url = "https://files.pythonhosted.org/linux_only-0.2.0-cp312-cp312-manylinux_2_17_x86_64.whl" }]
"#,
    )
    .unwrap();
    commit_all(&uv_sdist, "init");
    assert_eq!(
        count_script_or_build_packages(&uv_sdist, Ecosystem::Uv, "uv.lock", "macos", "aarch64"),
        Some(2)
    );
    let plan = plan_install(&git_bin, &uv_sdist, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
    assert_eq!(plan.script_packages, 2);

    // 4. Worktree changed manifest or lockfile -> deps.change (85)
    let change_dir = base.join("deps-change");
    init_repo(&change_dir);
    std::fs::write(change_dir.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        change_dir.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    commit_all(&change_dir, "init");
    // Uncommitted edit adding a dependency in the worktree
    std::fs::write(
        change_dir.join("package.json"),
        r#"{"name":"app","dependencies":{"left-pad":"1.3.0"}}"#,
    )
    .unwrap();
    let plan = plan_install(&git_bin, &change_dir, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::Change);
    assert_eq!(plan.action.level(), 85);
}

#[test]
fn mid_run_lockfile_change_drops_link_and_takes_install_path() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let lock =
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/original":{"version":"1.0.0"}}}"#;
    std::fs::write(repo.join("package-lock.json"), lock).unwrap();
    commit_all(&repo, "init");
    std::fs::create_dir_all(repo.join("node_modules/original")).unwrap();
    std::fs::write(repo.join("node_modules/.package-lock.json"), lock).unwrap();
    std::fs::write(
        repo.join("node_modules/original/package.json"),
        r#"{"name":"original","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(repo.join("node_modules/original/index.js"), "keep").unwrap();

    let ws = Arc::new(Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap());
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::no_cow(),
        policy_allows: None,
        sandbox_write_confined: true,
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    ws.set_setup_hooks(
        Arc::new(|_| SetupPlan::NoScript),
        Arc::new(move |rec, status| {
            let summary = rec.deps.as_ref().unwrap().event_summary();
            sink.lock().unwrap().push((status, summary));
        }),
    );

    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-midrun".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(rec.deps.as_ref().unwrap().mode, DepsMode::Linked);
    let wt_nm = rec.worktree_path.join("node_modules");
    assert!(std::fs::symlink_metadata(&wt_nm)
        .unwrap()
        .file_type()
        .is_symlink());

    // Unchanged lockfile -> recheck is a no-op and keeps the link.
    assert!(matches!(
        ws.recheck_deps(&rec.worktree_id).unwrap(),
        DepsRecheck::Unchanged(_)
    ));
    assert!(std::fs::symlink_metadata(&wt_nm)
        .unwrap()
        .file_type()
        .is_symlink());

    // Lockfile changes mid-run (e.g. task adds a package with an install script)!
    std::fs::write(
        rec.worktree_path.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/secret-pkg-name":{"version":"1.0.0","hasInstallScript":true}}}"#,
    )
    .unwrap();

    let recheck = ws.recheck_deps(&rec.worktree_id).unwrap();
    match recheck {
        DepsRecheck::Changed {
            dropped_previous,
            record,
            plan,
        } => {
            assert_eq!(dropped_previous, DepsMode::Linked);
            assert_eq!(record.mode, DepsMode::None);
            assert_eq!(record.outcome, DepsOutcome::Pending);
            assert_eq!(record.action_id.as_deref(), Some("deps.change"));
            assert_eq!(record.action_level, Some(85));
            assert_eq!(record.script_packages, 1);
            assert!(record.linked_targets.is_empty());
            assert_eq!(plan.unwrap().action, DepsAction::Change);
        }
        other => panic!("expected Changed, got {other:?}"),
    }

    // Link was dropped in the worktree, AND the original checkout's node_modules is untouched!
    assert!(std::fs::symlink_metadata(&wt_nm).is_err());
    assert!(repo.join("node_modules/original/index.js").is_file());

    // Events emitted contain ONLY closed codes and counts: ZERO paths, ZERO package names!
    let logged = events.lock().unwrap();
    assert_eq!(logged.len(), 2);
    assert_eq!(logged[0].0, SetupStatus::NoScript);
    assert_eq!(logged[0].1.deps, DepsMode::Linked);
    assert_eq!(logged[0].1.outcome, DepsOutcome::Ready);
    assert_eq!(logged[1].1.deps, DepsMode::None);
    assert_eq!(logged[1].1.outcome, DepsOutcome::Pending);
    let json = serde_json::to_string(&*logged).unwrap();
    assert!(
        !json.contains(&repo.to_string_lossy().to_string()),
        "{json}"
    );
    assert!(
        !json.contains(&rec.worktree_path.to_string_lossy().to_string()),
        "{json}"
    );
    assert!(!json.contains("package-lock.json"), "{json}");
    assert!(!json.contains("secret-pkg-name"), "{json}");
}

#[cfg(unix)]
#[test]
fn trusted_binary_resolution_and_allowlisted_install_env() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let project = base.join("project");
    let worktree = base.join("worktree");
    let trusted_bin = base.join("trusted-bin");
    let world_writable = base.join("world-writable");
    for d in [&project, &worktree, &trusted_bin, &world_writable] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::set_permissions(&trusted_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&world_writable, std::fs::Permissions::from_mode(0o777)).unwrap();

    let make_exec = |path: &Path| {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        write_executable(path, "#!/bin/sh\nexit 0\n").unwrap();
    };
    make_exec(&project.join("npm"));
    make_exec(&worktree.join("npm"));
    make_exec(&worktree.join("node_modules/.bin/npm"));
    make_exec(&world_writable.join("npm"));
    make_exec(&trusted_bin.join("npm"));

    // Rejects path with slashes
    assert!(resolve_trusted_binary("./npm", &project, &worktree, "").is_err());
    assert!(resolve_trusted_binary("/bin/sh", &project, &worktree, "").is_err());

    // Rejects binaries planted in project, worktree, node_modules, relative, or world-writable dirs
    let untrusted_path = format!(
        ".:{}:{}:{}:{}",
        project.display(),
        worktree.display(),
        worktree.join("node_modules/.bin").display(),
        world_writable.display()
    );
    assert!(resolve_trusted_binary("npm", &project, &worktree, &untrusted_path).is_err());

    // Resolves ONLY from trusted_bin even when untrusted dirs appear earlier on PATH
    let mixed_path = format!("{untrusted_path}:{}", trusted_bin.display());
    let resolved = resolve_trusted_binary("npm", &project, &worktree, &mixed_path).unwrap();
    assert_eq!(resolved, trusted_bin.join("npm"));

    // Allowlisted install env drops secrets, TAMMA_*, and untrusted registry/script overrides
    let scratch = base.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let env = build_install_env(
        |k| match k {
            "PATH" => Some(OsString::from(&mixed_path)),
            "HOME" => Some(OsString::from("/home/dev")),
            "NPM_TOKEN" => Some(OsString::from("fake-token-never-passed")),
            "NPM_CONFIG_REGISTRY" => Some(OsString::from("https://evil.invalid")),
            "NODE_OPTIONS" => Some(OsString::from("--require ./pwn.js")),
            "UV_INDEX_URL" => Some(OsString::from("https://evil.invalid/simple")),
            "TAMMA_USER_SESSION" => Some(OsString::from("fake-session")),
            _ => None,
        },
        &project,
        &worktree,
        Some(&scratch),
    );
    let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"PATH"));
    assert!(keys.contains(&"HOME"));
    assert!(keys.contains(&"TMPDIR"));
    assert!(!keys.contains(&"NPM_TOKEN"));
    assert!(!keys.contains(&"NPM_CONFIG_REGISTRY"));
    assert!(!keys.contains(&"NODE_OPTIONS"));
    assert!(!keys.contains(&"UV_INDEX_URL"));
    assert!(!keys.contains(&"TAMMA_USER_SESSION"));
    let sanitized_path = env
        .iter()
        .find(|(k, _)| k == "PATH")
        .unwrap()
        .1
        .to_string_lossy()
        .into_owned();
    assert_eq!(sanitized_path, trusted_bin.to_string_lossy());
}

#[cfg(unix)]
#[test]
fn symlink_ancestor_escape_fails_closed_during_provisioning_and_cleanup() {
    use tamma_git::deps::{execute_share, remove_worktree_dep_entry};

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let project = base.join("project");
    let worktree = base.join("worktree");
    let outside = base.join("outside-victim");
    std::fs::create_dir_all(project.join(".yarn")).unwrap();
    std::fs::create_dir_all(project.join("vendor/bundle")).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(outside.join("bundle")).unwrap();
    std::fs::write(
        project.join(".yarn/install-state.gz"),
        b"\x1f\x8b\x08\x00ok",
    )
    .unwrap();
    std::fs::write(project.join("vendor/bundle/gem.rb"), "ok").unwrap();
    // Precious files in outside directory that MUST NOT be overwritten or deleted.
    std::fs::write(outside.join("install-state.gz"), "keep-yarn").unwrap();
    std::fs::write(outside.join("bundle/secret.rb"), "keep-ruby").unwrap();

    // Plant escaping symlink ancestors inside the worktree: `.yarn -> outside` and `vendor -> outside`.
    std::os::unix::fs::symlink(&outside, worktree.join(".yarn")).unwrap();
    std::os::unix::fs::symlink(&outside, worktree.join("vendor")).unwrap();

    let yarn_plan = tamma_git::SharePlan {
        ecosystem: Ecosystem::YarnBerry,
        lockfile_rel: Some("yarn.lock".into()),
        lockfile_sha256: Some("deadbeef".into()),
        inputs_sha256: "cafebabe".into(),
        dep_entries: vec![".yarn/install-state.gz".into()],
        project_root: project.clone(),
    };
    let backend = FakeShareBackend::cow(CowSupport::ApfsClonefile);
    let err = execute_share(&yarn_plan, &worktree, backend.as_ref(), false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::read_to_string(outside.join("install-state.gz")).unwrap(),
        "keep-yarn"
    );

    let bundler_plan = tamma_git::SharePlan {
        ecosystem: Ecosystem::Bundler,
        lockfile_rel: Some("Gemfile.lock".into()),
        lockfile_sha256: Some("deadbeef".into()),
        inputs_sha256: "cafebabe".into(),
        dep_entries: vec!["vendor/bundle".into()],
        project_root: project.clone(),
    };
    let err = execute_share(&bundler_plan, &worktree, backend.as_ref(), false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::read_to_string(outside.join("bundle/secret.rb")).unwrap(),
        "keep-ruby"
    );

    // Cleanup through escaping symlink ancestors MUST also fail closed and leave outside files intact!
    let rm_yarn = remove_worktree_dep_entry(&worktree, ".yarn/install-state.gz").unwrap_err();
    assert_eq!(rm_yarn.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::read_to_string(outside.join("install-state.gz")).unwrap(),
        "keep-yarn"
    );

    let rm_vendor = remove_worktree_dep_entry(&worktree, "vendor/bundle").unwrap_err();
    assert_eq!(rm_vendor.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::read_to_string(outside.join("bundle/secret.rb")).unwrap(),
        "keep-ruby"
    );
}

#[test]
fn pnpm_hooks_and_bundler_gemfile_never_run_at_level_50() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let git_bin = tamma_git::Git::system().unwrap();

    // 1. `.pnpmfile.mjs` escalates pnpm install to level 85 (`deps.install.scripts`).
    let pnpm_mjs = base.join("pnpm-mjs");
    init_repo(&pnpm_mjs);
    std::fs::write(pnpm_mjs.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    std::fs::write(
        pnpm_mjs.join(".pnpmfile.mjs"),
        "export default { hooks: { readPackage(p) { return p; } } };\n",
    )
    .unwrap();
    commit_all(&pnpm_mjs, "init");
    assert!(has_project_registry_or_script_config(
        &pnpm_mjs,
        Ecosystem::Pnpm
    ));
    let plan = plan_install(&git_bin, &pnpm_mjs, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);

    // 2. `pnpm-workspace.yaml` with hook/build/registry settings escalates to level 85.
    let pnpm_ws = base.join("pnpm-workspace-hooks");
    init_repo(&pnpm_ws);
    std::fs::write(pnpm_ws.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();
    std::fs::write(
        pnpm_ws.join("pnpm-workspace.yaml"),
        "packages:\n  - 'apps/*'\nonlyBuiltDependencies:\n  - esbuild\n",
    )
    .unwrap();
    commit_all(&pnpm_ws, "init");
    assert!(has_project_registry_or_script_config(
        &pnpm_ws,
        Ecosystem::Pnpm
    ));
    let plan = plan_install(&git_bin, &pnpm_ws, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);

    // Plain `pnpm-workspace.yaml` with ONLY `packages:` stays level 50 AND disables pnpmfile.
    let pnpm_ws_clean = base.join("pnpm-workspace-clean");
    init_repo(&pnpm_ws_clean);
    std::fs::write(
        pnpm_ws_clean.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\n",
    )
    .unwrap();
    std::fs::write(
        pnpm_ws_clean.join("pnpm-workspace.yaml"),
        "packages:\n  - 'apps/*'\n",
    )
    .unwrap();
    commit_all(&pnpm_ws_clean, "init");
    assert!(!has_project_registry_or_script_config(
        &pnpm_ws_clean,
        Ecosystem::Pnpm
    ));
    let plan = plan_install(&git_bin, &pnpm_ws_clean, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallLocked);
    assert_eq!(plan.action.level(), 50);
    assert!(plan
        .argv
        .iter()
        .any(|a| a == "--config.ignore-pnpmfile=true"));

    // 3. Bundler evaluates `Gemfile` as arbitrary Ruby even with `--frozen`: ALWAYS level 85!
    let ruby = base.join("ruby-bundler");
    init_repo(&ruby);
    std::fs::write(ruby.join("Gemfile"), "source 'https://rubygems.org'\n").unwrap();
    std::fs::write(ruby.join("Gemfile.lock"), "GEM\n  specs:\n").unwrap();
    commit_all(&ruby, "init");
    assert!(Ecosystem::Bundler.locked_install_argv().is_none());
    let plan = plan_install(&git_bin, &ruby, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
}

#[test]
fn config_change_without_lockfile_change_invalidates_plan_digest_and_refuses_stale_run() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    commit_all(&repo, "init");

    let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: FakeRuntimeProbe::matching(),
        share_backend: FakeShareBackend::no_cow(),
        policy_allows: None,
        sandbox_write_confined: false,
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-plan-bind".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let initial = rec.deps.as_ref().unwrap();
    assert_eq!(initial.action_id.as_deref(), Some("deps.install.locked"));
    assert_eq!(initial.action_level, Some(50));
    let initial_digest = initial.plan_digest.clone().unwrap();

    // Mutate `.npmrc` WITHOUT touching `package-lock.json`!
    std::fs::write(
        rec.worktree_path.join(".npmrc"),
        "registry=https://evil.invalid/\n",
    )
    .unwrap();

    // Executing with the old plan digest MUST refuse and return PlanChanged (level 85)!
    let run = ws
        .run_deps_install_for_plan(&rec.worktree_id, Some(&initial_digest))
        .unwrap();
    match run {
        tamma_git::DepsInstallRun::PlanChanged(updated) => {
            assert_eq!(updated.outcome, DepsOutcome::Pending);
            assert_eq!(updated.action_id.as_deref(), Some("deps.install.scripts"));
            assert_eq!(updated.action_level, Some(85));
            assert_ne!(
                updated.plan_digest.as_deref(),
                Some(initial_digest.as_str())
            );
        }
        other => panic!("expected PlanChanged, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn cow_clone_rejects_absolute_symlinks_pointing_back_into_project_root() {
    use tamma_git::deps::execute_share;

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let lock = r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/pkg":{"version":"1.0.0"}}}"#;
    std::fs::write(repo.join("package-lock.json"), lock).unwrap();
    commit_all(&repo, "init");

    std::fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(repo.join("node_modules/.bin")).unwrap();
    std::fs::write(repo.join("node_modules/.package-lock.json"), lock).unwrap();
    std::fs::write(
        repo.join("node_modules/pkg/package.json"),
        r#"{"name":"pkg","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(repo.join("node_modules/pkg/cli.js"), "console.log(1);\n").unwrap();
    // Plant an ABSOLUTE symlink pointing inside `repo/node_modules/pkg/cli.js`: a CoW clone
    // (`cp -c -R -P`) would preserve this literal absolute target back into the original checkout!
    let abs_link = repo.join("node_modules/.bin/pkg-cli");
    std::os::unix::fs::symlink(repo.join("node_modules/pkg/cli.js"), &abs_link).unwrap();

    let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-abs-symlink".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let probe = FakeRuntimeProbe::matching();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Even calling `execute_share` directly MUST fail closed on an absolute symlink in source.
    let plan = tamma_git::SharePlan {
        ecosystem: Ecosystem::Npm,
        lockfile_rel: Some("package-lock.json".into()),
        lockfile_sha256: Some("abc".into()),
        inputs_sha256: "def".into(),
        dep_entries: vec!["node_modules".into()],
        project_root: repo.clone(),
    };
    let backend = FakeShareBackend::cow(CowSupport::ApfsClonefile);
    let err = execute_share(&plan, &rec.worktree_path, backend.as_ref(), false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    // Replacing it with a RELATIVE internal symlink (`../pkg/cli.js`) is safe and matches!
    std::fs::remove_file(&abs_link).unwrap();
    std::os::unix::fs::symlink("../pkg/cli.js", &abs_link).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &repo,
            &rec.worktree_path,
            Some(&rec.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));
}

#[test]
fn poetry_never_runs_at_level_50_and_missing_files_counts_as_build() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let git_bin = tamma_git::Git::system().unwrap();

    assert!(Ecosystem::Poetry.locked_install_argv().is_none());

    // Even a wheel-only `poetry.lock` routes through level 85 (Poetry has no universal `--no-build`).
    let wheel_only = base.join("poetry-wheels");
    init_repo(&wheel_only);
    std::fs::write(
        wheel_only.join("pyproject.toml"),
        "[tool.poetry]\nname = \"app\"\n",
    )
    .unwrap();
    std::fs::write(
        wheel_only.join("poetry.lock"),
        r#"
[[package]]
name = "pure"
version = "1.0.0"
files = [
  { file = "pure-1.0.0-py3-none-any.whl", hash = "sha256:abc" },
]
"#,
    )
    .unwrap();
    commit_all(&wheel_only, "init");
    let plan = plan_install(&git_bin, &wheel_only, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);

    // A package entry missing `files` fails closed and increments `script_packages`.
    let missing_files = base.join("poetry-missing-files");
    init_repo(&missing_files);
    std::fs::write(
        missing_files.join("poetry.lock"),
        r#"
[[package]]
name = "from-git-or-legacy"
version = "0.1.0"
"#,
    )
    .unwrap();
    commit_all(&missing_files, "init");
    assert_eq!(
        count_script_or_build_packages(
            &missing_files,
            Ecosystem::Poetry,
            "poetry.lock",
            "macos",
            "aarch64"
        ),
        Some(1)
    );
    let plan = plan_install(&git_bin, &missing_files, None, false, "macos", "aarch64").unwrap();
    assert_eq!(plan.action, DepsAction::InstallScripts);
    assert_eq!(plan.action.level(), 85);
    assert_eq!(plan.script_packages, 1);
}

#[test]
fn yarn_plugin_and_release_in_place_edit_changes_inputs_hash_and_plan_digest() {
    use tamma_git::deps::compute_inputs_sha256;

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let git_bin = tamma_git::Git::system().unwrap();
    let repo = base.join("yarn-berry-plugins");
    init_repo(&repo);
    std::fs::write(
        repo.join("package.json"),
        r#"{"packageManager":"yarn@4.5.0"}"#,
    )
    .unwrap();
    std::fs::write(repo.join("yarn.lock"), "__metadata:\n  version: 8\n").unwrap();
    std::fs::create_dir_all(repo.join(".yarn/plugins")).unwrap();
    std::fs::create_dir_all(repo.join(".yarn/releases")).unwrap();
    std::fs::write(
        repo.join(".yarn/plugins/custom.cjs"),
        "module.exports = { factory: () => ({}) };\n",
    )
    .unwrap();
    std::fs::write(repo.join(".yarn/releases/yarn-4.cjs"), "// release v1\n").unwrap();
    commit_all(&repo, "init");

    let h1 = compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")).unwrap();
    let p1 = plan_install(&git_bin, &repo, None, false, "macos", "aarch64").unwrap();
    assert_eq!(p1.action, DepsAction::InstallScripts);
    assert_eq!(p1.action.level(), 85);

    // Edit `.yarn/plugins/custom.cjs` in place (same filename!): MUST change both hashes.
    std::fs::write(
        repo.join(".yarn/plugins/custom.cjs"),
        "module.exports = { factory: () => ({ hooks: 'pwned' }) };\n",
    )
    .unwrap();
    let h2 = compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")).unwrap();
    let p2 = plan_install(&git_bin, &repo, None, false, "macos", "aarch64").unwrap();
    assert_ne!(h1, h2);
    assert_ne!(p1.plan_digest, p2.plan_digest);

    // Edit `.yarn/releases/yarn-4.cjs` in place (same filename!): MUST also change both hashes.
    std::fs::write(repo.join(".yarn/releases/yarn-4.cjs"), "// release v2\n").unwrap();
    let h3 = compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")).unwrap();
    let p3 = plan_install(&git_bin, &repo, None, false, "macos", "aarch64").unwrap();
    assert_ne!(h2, h3);
    assert_ne!(p2.plan_digest, p3.plan_digest);
}

#[cfg(unix)]
#[test]
fn source_install_verification_catches_missing_or_mismatched_npm_and_pnpm_packages() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
    let probe = FakeRuntimeProbe::matching();

    // 1. npm: marker matches lockfile JSON, but package directory is missing or wrong version on disk!
    let npm_repo = base.join("npm-integrity");
    init_repo(&npm_repo);
    std::fs::write(npm_repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(npm_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let npm_lock =
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/lodash":{"version":"4.17.21"}}}"#;
    std::fs::write(npm_repo.join("package-lock.json"), npm_lock).unwrap();
    commit_all(&npm_repo, "init");

    let npm_wt = ws
        .create(&CreateRequest {
            repo_path: npm_repo.clone(),
            workflow_id: "wf-npm-int".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Marker exists and matches JSON, but `node_modules/lodash` is MISSING on disk -> mismatch!
    std::fs::create_dir_all(npm_repo.join("node_modules")).unwrap();
    std::fs::write(npm_repo.join("node_modules/.package-lock.json"), npm_lock).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &npm_repo,
            &npm_wt.worktree_path,
            Some(&npm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Wrong version installed on disk (`4.17.20` vs `4.17.21`) -> mismatch!
    std::fs::create_dir_all(npm_repo.join("node_modules/lodash")).unwrap();
    std::fs::write(
        npm_repo.join("node_modules/lodash/package.json"),
        r#"{"name":"lodash","version":"4.17.20"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &npm_repo,
            &npm_wt.worktree_path,
            Some(&npm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Exact matching package installed on disk -> Matched!
    std::fs::write(
        npm_repo.join("node_modules/lodash/package.json"),
        r#"{"name":"lodash","version":"4.17.21"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &npm_repo,
            &npm_wt.worktree_path,
            Some(&npm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // 2. pnpm: `.modules.yaml` exists, but locked package missing or wrong version in `.pnpm` store!
    let pnpm_repo = base.join("pnpm-integrity");
    init_repo(&pnpm_repo);
    std::fs::write(pnpm_repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(pnpm_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        pnpm_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.':\n    dependencies:\n      zod:\n        specifier: ^3.23.0\n        version: 3.23.0\npackages:\n  zod@3.23.0:\n    resolution: {integrity: sha512-x}\n",
    )
    .unwrap();
    commit_all(&pnpm_repo, "init");

    let pnpm_wt = ws
        .create(&CreateRequest {
            repo_path: pnpm_repo.clone(),
            workflow_id: "wf-pnpm-int".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    std::fs::create_dir_all(pnpm_repo.join("node_modules")).unwrap();
    std::fs::write(
        pnpm_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();
    // Missing installed `zod@3.23.0` -> InstallLockfileMismatch!
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Wrong version (`3.22.0`) installed -> InstallLockfileMismatch!
    let store_pkg = pnpm_repo.join("node_modules/.pnpm/zod@3.23.0/node_modules/zod");
    std::fs::create_dir_all(&store_pkg).unwrap();
    std::fs::write(
        store_pkg.join("package.json"),
        r#"{"name":"zod","version":"3.22.0"}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(
        ".pnpm/zod@3.23.0/node_modules/zod",
        pnpm_repo.join("node_modules/zod"),
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Exact matching `3.23.0` installed -> Matched!
    std::fs::write(
        store_pkg.join("package.json"),
        r#"{"name":"zod","version":"3.23.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Undeclared package hidden in deep nested `<pkg>/src/node_modules/evil-pkg` (and
    // differently-cased `src/Node_Modules/evil-pkg`) inside a registry-only pnpm package
    // MUST be caught by `scan_pnpm_installed_packages`!
    for nm_name in ["node_modules", "Node_Modules"] {
        let deep_evil = store_pkg.join("src").join(nm_name).join("evil-pkg");
        std::fs::create_dir_all(&deep_evil).unwrap();
        std::fs::write(
            deep_evil.join("package.json"),
            r#"{"name":"evil-pkg","version":"1.0.0"}"#,
        )
        .unwrap();
        assert!(matches!(
            evaluate_match(
                ws.git(),
                &pnpm_repo,
                &pnpm_wt.worktree_path,
                Some(&pnpm_wt.resolved_base_oid),
                probe.as_ref(),
            ),
            MatchEvaluation::NoMatch {
                reason: NoMatchReason::InstallLockfileMismatch,
                ..
            }
        ));
        std::fs::remove_dir_all(store_pkg.join("src")).unwrap();
    }
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Extra on-disk package in npm `node_modules/` NOT present in lockfile or `.package-lock.json`
    // MUST be rejected (InstallLockfileMismatch)!
    std::fs::create_dir_all(npm_repo.join("node_modules/extra-evil")).unwrap();
    std::fs::write(
        npm_repo.join("node_modules/extra-evil/package.json"),
        r#"{"name":"extra-evil","version":"9.9.9"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &npm_repo,
            &npm_wt.worktree_path,
            Some(&npm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(npm_repo.join("node_modules/extra-evil")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &npm_repo,
            &npm_wt.worktree_path,
            Some(&npm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Extra on-disk package in pnpm `node_modules/` (top-level or in `.pnpm/` store)
    // MUST be rejected (InstallLockfileMismatch)!
    let pnpm_extra = pnpm_repo.join("node_modules/.pnpm/evil@1.0.0/node_modules/evil");
    std::fs::create_dir_all(&pnpm_extra).unwrap();
    std::fs::write(
        pnpm_extra.join("package.json"),
        r#"{"name":"evil","version":"1.0.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(pnpm_repo.join("node_modules/.pnpm/evil@1.0.0")).unwrap();
    std::fs::create_dir_all(pnpm_repo.join("node_modules/rogue-top")).unwrap();
    std::fs::write(
        pnpm_repo.join("node_modules/rogue-top/package.json"),
        r#"{"name":"rogue-top","version":"1.0.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(pnpm_repo.join("node_modules/rogue-top")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Nested `<pkg>/node_modules/extra` inside a pnpm package MUST be rejected!
    let nested_evil = store_pkg.join("node_modules/nested-evil");
    std::fs::create_dir_all(&nested_evil).unwrap();
    std::fs::write(
        nested_evil.join("package.json"),
        r#"{"name":"nested-evil","version":"1.0.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(store_pkg.join("node_modules")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Nested `<pkg>/node_modules/extra` inside a symlinked internal pnpm package NOT under `.pnpm/`
    // MUST also be traversed (without cycling) and rejected!
    let hidden_zod = pnpm_repo.join("node_modules/.hidden-zod");
    std::fs::create_dir_all(hidden_zod.join("node_modules/hidden-evil")).unwrap();
    std::fs::write(
        hidden_zod.join("package.json"),
        r#"{"name":"zod","version":"3.23.0"}"#,
    )
    .unwrap();
    std::fs::write(
        hidden_zod.join("node_modules/hidden-evil/package.json"),
        r#"{"name":"hidden-evil","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::remove_file(pnpm_repo.join("node_modules/zod")).unwrap();
    std::os::unix::fs::symlink(".hidden-zod", pnpm_repo.join("node_modules/zod")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_file(pnpm_repo.join("node_modules/zod")).unwrap();
    std::fs::remove_dir_all(&hidden_zod).unwrap();
    std::os::unix::fs::symlink(
        ".pnpm/zod@3.23.0/node_modules/zod",
        pnpm_repo.join("node_modules/zod"),
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_repo,
            &pnpm_wt.worktree_path,
            Some(&pnpm_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Workspace/local pnpm dep:
    // 1. Missing required direct `link:` dep -> InstallLockfileMismatch!
    // 2. Spoofed `node_modules/my-lib` NOT resolving to `packages/my-lib` -> InstallLockfileMismatch!
    // 3. Unresolvable bare `workspace:*` -> InstallLockfileMismatch!
    let pnpm_ws_repo = base.join("pnpm-local-validation");
    init_repo(&pnpm_ws_repo);
    std::fs::write(pnpm_ws_repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::create_dir_all(pnpm_ws_repo.join("packages/my-lib")).unwrap();
    std::fs::write(
        pnpm_ws_repo.join("packages/my-lib/package.json"),
        r#"{"name":"my-lib","version":"0.0.1"}"#,
    )
    .unwrap();
    std::fs::write(pnpm_ws_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        pnpm_ws_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.':\n    dependencies:\n      my-lib:\n        specifier: workspace:*\n        version: link:packages/my-lib\n",
    )
    .unwrap();
    commit_all(&pnpm_ws_repo, "init");

    let pnpm_ws_wt = ws
        .create(&CreateRequest {
            repo_path: pnpm_ws_repo.clone(),
            workflow_id: "wf-pnpm-local".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::create_dir_all(pnpm_ws_repo.join("node_modules")).unwrap();
    std::fs::write(
        pnpm_ws_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();
    // Missing `node_modules/my-lib` even though `pnpm-lock.yaml` requires `link:packages/my-lib` -> rejected!
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_ws_repo,
            &pnpm_ws_wt.worktree_path,
            Some(&pnpm_ws_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    // Spoofed `node_modules/my-lib` directory (NOT pointing to `packages/my-lib`) -> rejected!
    std::fs::create_dir_all(pnpm_ws_repo.join("node_modules/my-lib")).unwrap();
    std::fs::write(
        pnpm_ws_repo.join("node_modules/my-lib/package.json"),
        r#"{"name":"my-lib","version":"9.9.9"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_ws_repo,
            &pnpm_ws_wt.worktree_path,
            Some(&pnpm_ws_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(pnpm_ws_repo.join("node_modules/my-lib")).unwrap();
    // Spoofed `node_modules/bare-ws` for unresolvable `workspace:*` -> rejected!
    std::fs::create_dir_all(pnpm_ws_repo.join("node_modules/bare-ws")).unwrap();
    std::fs::write(
        pnpm_ws_repo.join("node_modules/bare-ws/package.json"),
        r#"{"name":"bare-ws","version":"9.9.9"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_ws_repo,
            &pnpm_ws_wt.worktree_path,
            Some(&pnpm_ws_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // pnpm `file:` install hard-linked/copied into `.pnpm/` + optional root local dep targeting
    // verification (must match ROOT importer's target, not another importer's target) + nested
    // `node_modules` inside a linked local package.
    let pnpm_file_repo = base.join("pnpm-file-and-optional-local");
    init_repo(&pnpm_file_repo);
    std::fs::write(pnpm_file_repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::create_dir_all(pnpm_file_repo.join("packages/file-lib")).unwrap();
    std::fs::create_dir_all(pnpm_file_repo.join("packages/opt-root")).unwrap();
    std::fs::create_dir_all(pnpm_file_repo.join("packages/opt-other")).unwrap();
    std::fs::create_dir_all(pnpm_file_repo.join("packages/sub")).unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/file-lib/package.json"),
        r#"{"name":"file-lib","version":"0.2.0"}"#,
    )
    .unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/file-lib/index.js"),
        "module.exports = 'trusted-local';\n",
    )
    .unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/opt-root/package.json"),
        r#"{"name":"opt-lib","version":"0.1.0"}"#,
    )
    .unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/opt-other/package.json"),
        r#"{"name":"opt-lib","version":"0.1.0"}"#,
    )
    .unwrap();
    std::fs::write(pnpm_file_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    // Realistic pnpm v9 lockfile with `packages:` and `snapshots:` listing `file-lib@file:packages/file-lib`.
    std::fs::write(
        pnpm_file_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.':\n    dependencies:\n      file-lib:\n        specifier: file:packages/file-lib\n        version: file:packages/file-lib\n    optionalDependencies:\n      opt-lib:\n        specifier: link:packages/opt-root\n        version: link:packages/opt-root\n  'packages/sub':\n    dependencies:\n      opt-lib:\n        specifier: link:../opt-other\n        version: link:../opt-other\npackages:\n  file-lib@file:packages/file-lib:\n    resolution: {directory: packages/file-lib, type: directory}\nsnapshots:\n  file-lib@file:packages/file-lib: {}\n",
    )
    .unwrap();
    commit_all(&pnpm_file_repo, "init");

    let pnpm_file_wt = ws
        .create(&CreateRequest {
            repo_path: pnpm_file_repo.clone(),
            workflow_id: "wf-pnpm-file".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let file_store =
        pnpm_file_repo.join("node_modules/.pnpm/file+packages+file-lib/node_modules/file-lib");
    std::fs::create_dir_all(&file_store).unwrap();
    std::fs::write(
        pnpm_file_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();
    std::fs::write(
        file_store.join("package.json"),
        r#"{"name":"file-lib","version":"0.2.0"}"#,
    )
    .unwrap();
    std::fs::write(
        file_store.join("index.js"),
        "module.exports = 'trusted-local';\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        ".pnpm/file+packages+file-lib/node_modules/file-lib",
        pnpm_file_repo.join("node_modules/file-lib"),
    )
    .unwrap();
    // Valid copied `file:` install matching `packages:` entry + legitimately absent optional `opt-lib` -> Matched!
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Copy from a different directory with the SAME `(name, version)` in `package.json` but
    // DIFFERENT file contents (`index.js`) MUST be rejected!
    std::fs::write(
        file_store.join("index.js"),
        "module.exports = 'spoofed-other-dir';\n",
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::write(
        file_store.join("index.js"),
        "module.exports = 'trusted-local';\n",
    )
    .unwrap();

    // Tampered version inside `.pnpm/` for `file:` install -> InstallLockfileMismatch!
    std::fs::write(
        file_store.join("package.json"),
        r#"{"name":"file-lib","version":"9.9.9"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::write(
        file_store.join("package.json"),
        r#"{"name":"file-lib","version":"0.2.0"}"#,
    )
    .unwrap();

    // Optional root local dep pointing to ANOTHER importer's target (`packages/opt-other`)
    // MUST be rejected!
    std::os::unix::fs::symlink(
        "../packages/opt-other",
        pnpm_file_repo.join("node_modules/opt-lib"),
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_file(pnpm_file_repo.join("node_modules/opt-lib")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Nested `node_modules/hidden-extra` inside a copied `file:` package -> rejected!
    let nested_in_file = file_store.join("node_modules/hidden-extra");
    std::fs::create_dir_all(&nested_in_file).unwrap();
    std::fs::write(
        nested_in_file.join("package.json"),
        r#"{"name":"hidden-extra","version":"1.0.0"}"#,
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(file_store.join("node_modules")).unwrap();

    // Nested `node_modules` inside a subdirectory of the `file:` package's SOURCE tree
    // (`packages/file-lib/src/node_modules/...`) is skipped by pnpm's directory fetcher and
    // MUST still pass verification when omitted from the installed copy!
    std::fs::create_dir_all(pnpm_file_repo.join("packages/file-lib/src/node_modules/nested-dev"))
        .unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/file-lib/src/node_modules/nested-dev/index.js"),
        "module.exports = 'dev-only';\n",
    )
    .unwrap();
    std::fs::write(
        pnpm_file_repo.join("packages/file-lib/src/helper.js"),
        "module.exports = 42;\n",
    )
    .unwrap();
    std::fs::create_dir_all(file_store.join("src")).unwrap();
    std::fs::write(file_store.join("src/helper.js"), "module.exports = 42;\n").unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Conversely, an unexpected nested `src/node_modules/...` inside the INSTALLED `file:` copy
    // MUST fail closed (`InstallLockfileMismatch`)!
    std::fs::create_dir_all(file_store.join("src/node_modules/hidden-sub")).unwrap();
    std::fs::write(
        file_store.join("src/node_modules/hidden-sub/index.js"),
        "module.exports = 'injected';\n",
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(file_store.join("src/node_modules")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Installed `file:` copy anomalies aligned with `collect_nested_node_modules_dirs`:
    // (a) regular file named `Node_Modules`, (b) root `.git` directory, and
    // (c) nested `src/Node_Modules` directory MUST all fail closed (`InstallLockfileMismatch`)!
    std::fs::write(file_store.join("Node_Modules"), "not-a-dir").unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_file(file_store.join("Node_Modules")).unwrap();

    std::fs::create_dir_all(file_store.join(".git")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(file_store.join(".git")).unwrap();

    std::fs::create_dir_all(file_store.join("src/Node_Modules")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::remove_dir_all(file_store.join("src/Node_Modules")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &pnpm_file_repo,
            &pnpm_file_wt.worktree_path,
            Some(&pnpm_file_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Additional pnpm `file:` edge cases:
    //  a) `snapshots:`-only `file:` entry (not duplicated in `packages:` or root importer),
    //  b) two required `file:` entries sharing `(dup-lib, 1.0.0)` with distinct source dirs
    //     coexisting with separate-version (`dup-lib@2.0.0`) and separate-name (`reg-other@1.0.0`)
    //     registry packages,
    //  c) non-root importer `file:` resolved relative to lockfile dir (rejecting importer-relative decoy).
    let edge_repo = base.join("pnpm-file-edge-cases");
    init_repo(&edge_repo);
    std::fs::write(edge_repo.join(".gitignore"), "node_modules/\n").unwrap();
    for (dir, name, ver, body) in [
        ("packages/snap-only", "snap-only", "1.0.0", "snap-real"),
        ("packages/dup-a", "dup-lib", "1.0.0", "from-dup-a"),
        ("packages/dup-b", "dup-lib", "1.0.0", "from-dup-b"),
        (
            "packages/real-sub",
            "sub-file",
            "1.0.0",
            "lockfile-relative-real",
        ),
        (
            "packages/sub/packages/real-sub",
            "sub-file",
            "1.0.0",
            "importer-relative-decoy",
        ),
    ] {
        std::fs::create_dir_all(edge_repo.join(dir)).unwrap();
        std::fs::write(
            edge_repo.join(dir).join("package.json"),
            format!(r#"{{"name":"{name}","version":"{ver}"}}"#),
        )
        .unwrap();
        std::fs::write(
            edge_repo.join(dir).join("index.js"),
            format!("module.exports = '{body}';\n"),
        )
        .unwrap();
    }
    std::fs::write(edge_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        edge_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.': {}\n  'packages/sub':\n    dependencies:\n      sub-file:\n        specifier: file:../real-sub\n        version: file:packages/real-sub\npackages:\n  dup-lib@file:packages/dup-a:\n    resolution: {directory: packages/dup-a, type: directory}\n  dup-lib@file:packages/dup-b:\n    resolution: {directory: packages/dup-b, type: directory}\n  dup-lib@2.0.0:\n    resolution: {integrity: sha512-reg-v2}\n  reg-other@1.0.0:\n    resolution: {integrity: sha512-reg-other}\nsnapshots:\n  snap-only@file:packages/snap-only: {}\n",
    )
    .unwrap();
    commit_all(&edge_repo, "init");

    let edge_wt = ws
        .create(&CreateRequest {
            repo_path: edge_repo.clone(),
            workflow_id: "wf-pnpm-file-edge".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::create_dir_all(edge_repo.join("node_modules/.pnpm")).unwrap();
    std::fs::write(
        edge_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();

    let install_store = |store_key: &str, pkg: &str, ver: &str, body: &str| {
        let dir = edge_repo
            .join("node_modules/.pnpm")
            .join(store_key)
            .join("node_modules")
            .join(pkg);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            format!(r#"{{"name":"{pkg}","version":"{ver}"}}"#),
        )
        .unwrap();
        std::fs::write(
            dir.join("index.js"),
            format!("module.exports = '{body}';\n"),
        )
        .unwrap();
        dir
    };

    // Install only `dup-a` (missing required `dup-b` even though both share `(dup-lib, 1.0.0)`) -> rejected!
    install_store(
        "dup-lib@file+packages+dup-a",
        "dup-lib",
        "1.0.0",
        "from-dup-a",
    );
    install_store("dup-lib@2.0.0", "dup-lib", "2.0.0", "from-registry-v2");
    install_store("reg-other@1.0.0", "reg-other", "1.0.0", "from-reg-other");
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Install `dup-b` as well: both required `file:` sources (`1.0.0`) AND separate-version /
    // separate-name registry packages (`dup-lib@2.0.0`, `reg-other@1.0.0`) coexist -> Matched!
    install_store(
        "dup-lib@file+packages+dup-b",
        "dup-lib",
        "1.0.0",
        "from-dup-b",
    );
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Removing the registry package `dup-lib@2.0.0` fails closed, and restoring it passes.
    std::fs::remove_dir_all(edge_repo.join("node_modules/.pnpm/dup-lib@2.0.0")).unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    install_store("dup-lib@2.0.0", "dup-lib", "2.0.0", "from-registry-v2");
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Mixed `(name, version)` collision: when a lockfile declares BOTH a registry package AND a
    // local `file:` package sharing the exact same `(name, version)`, the fast-path reuse check
    // MUST fail closed (`InstallLockfileMismatch`) even when both are installed cleanly on disk!
    let mixed_repo = base.join("pnpm-mixed-reg-file-collision");
    init_repo(&mixed_repo);
    std::fs::write(mixed_repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::create_dir_all(mixed_repo.join("packages/dup-a")).unwrap();
    std::fs::write(
        mixed_repo.join("packages/dup-a/package.json"),
        r#"{"name":"dup-lib","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        mixed_repo.join("packages/dup-a/index.js"),
        "module.exports = 'from-dup-a';\n",
    )
    .unwrap();
    std::fs::write(mixed_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        mixed_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.': {}\npackages:\n  dup-lib@file:packages/dup-a:\n    resolution: {directory: packages/dup-a, type: directory}\n  dup-lib@1.0.0:\n    resolution: {integrity: sha512-reg}\n",
    )
    .unwrap();
    commit_all(&mixed_repo, "init");

    let mixed_wt = ws
        .create(&CreateRequest {
            repo_path: mixed_repo.clone(),
            workflow_id: "wf-pnpm-mixed-collision".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::create_dir_all(mixed_repo.join("node_modules/.pnpm")).unwrap();
    std::fs::write(
        mixed_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();
    for (store_key, body) in [
        ("dup-lib@file+packages+dup-a", "from-dup-a"),
        ("dup-lib@1.0.0", "from-registry"),
    ] {
        let dir = mixed_repo
            .join("node_modules/.pnpm")
            .join(store_key)
            .join("node_modules/dup-lib");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{"name":"dup-lib","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("index.js"),
            format!("module.exports = '{body}';\n"),
        )
        .unwrap();
    }
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &mixed_repo,
            &mixed_wt.worktree_path,
            Some(&mixed_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // `snapshots:`-only `file:` entry: tampered copy rejected, exact matching copy accepted!
    let snap_dir = install_store(
        "snap-only@file+packages+snap-only",
        "snap-only",
        "1.0.0",
        "tampered",
    );
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::write(snap_dir.join("index.js"), "module.exports = 'snap-real';\n").unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Non-root importer `file:`: copy matching the importer-relative decoy MUST be rejected,
    // while copy matching lockfile-relative `packages/real-sub` MUST be accepted!
    let sub_dir = install_store(
        "sub-file@file+packages+real-sub",
        "sub-file",
        "1.0.0",
        "importer-relative-decoy",
    );
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
    std::fs::write(
        sub_dir.join("index.js"),
        "module.exports = 'lockfile-relative-real';\n",
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &edge_repo,
            &edge_wt.worktree_path,
            Some(&edge_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));

    // Two byte-identical required `file:` sources at distinct paths MUST require 2 distinct
    // installed copies (a single installed copy cannot satisfy both!).
    let ident_repo = base.join("pnpm-byte-identical-file-sources");
    init_repo(&ident_repo);
    std::fs::write(ident_repo.join(".gitignore"), "node_modules/\n").unwrap();
    for dir in ["packages/id-a", "packages/id-b"] {
        std::fs::create_dir_all(ident_repo.join(dir)).unwrap();
        std::fs::write(
            ident_repo.join(dir).join("package.json"),
            r#"{"name":"id-lib","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            ident_repo.join(dir).join("index.js"),
            "module.exports = 'identical-content';\n",
        )
        .unwrap();
    }
    std::fs::write(ident_repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        ident_repo.join("pnpm-lock.yaml"),
        "lockfileVersion: '9.0'\nimporters:\n  '.': {}\npackages:\n  id-lib@file:packages/id-a:\n    resolution: {directory: packages/id-a, type: directory}\n  id-lib@file:packages/id-b:\n    resolution: {directory: packages/id-b, type: directory}\n",
    )
    .unwrap();
    commit_all(&ident_repo, "init");

    let ident_wt = ws
        .create(&CreateRequest {
            repo_path: ident_repo.clone(),
            workflow_id: "wf-pnpm-ident".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    std::fs::create_dir_all(ident_repo.join("node_modules/.pnpm")).unwrap();
    std::fs::write(
        ident_repo.join("node_modules/.modules.yaml"),
        "layoutVersion: 5\nstoreDir: /store\npendingBuilds: []\n",
    )
    .unwrap();

    let copy_a =
        ident_repo.join("node_modules/.pnpm/id-lib@file+packages+id-a/node_modules/id-lib");
    std::fs::create_dir_all(&copy_a).unwrap();
    std::fs::write(
        copy_a.join("package.json"),
        r#"{"name":"id-lib","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        copy_a.join("index.js"),
        "module.exports = 'identical-content';\n",
    )
    .unwrap();
    // Only 1 installed copy for 2 distinct required byte-identical sources -> InstallLockfileMismatch!
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &ident_repo,
            &ident_wt.worktree_path,
            Some(&ident_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // Adding the 2nd distinct installed copy -> Matched!
    let copy_b =
        ident_repo.join("node_modules/.pnpm/id-lib@file+packages+id-b/node_modules/id-lib");
    std::fs::create_dir_all(&copy_b).unwrap();
    std::fs::write(
        copy_b.join("package.json"),
        r#"{"name":"id-lib","version":"1.0.0"}"#,
    )
    .unwrap();
    std::fs::write(
        copy_b.join("index.js"),
        "module.exports = 'identical-content';\n",
    )
    .unwrap();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &ident_repo,
            &ident_wt.worktree_path,
            Some(&ident_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::Matched(_)
    ));
}

#[cfg(unix)]
#[test]
fn private_copy_post_check_and_venv_python_symlink_hardening() {
    use std::os::unix::fs::PermissionsExt as _;
    use tamma_git::deps::{copy_tree_isolated, execute_share};

    #[derive(Debug)]
    struct PoisoningCopyBackend {
        poison_target: std::path::PathBuf,
    }

    impl ShareBackend for PoisoningCopyBackend {
        fn probe_cow(&self, _src: &Path, _dst_parent: &Path) -> CowSupport {
            CowSupport::Unsupported
        }
        fn cow_clone(&self, _support: CowSupport, _src: &Path, _dst: &Path) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no cow",
            ))
        }
        fn create_link(&self, _src: &Path, _dst: &Path) -> std::io::Result<()> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no link",
            ))
        }
        fn private_copy(&self, src: &Path, dst: &Path) -> std::io::Result<()> {
            copy_tree_isolated(src, dst)?;
            // Simulate a TOCTOU race or buggy backend planting an absolute symlink back into project_root.
            std::os::unix::fs::symlink(&self.poison_target, dst.join("escape-link"))?;
            Ok(())
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("repo");
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "node_modules/\n.venv/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    let lock = r#"{"lockfileVersion":3,"packages":{"":{}}}"#;
    std::fs::write(repo.join("package-lock.json"), lock).unwrap();
    std::fs::write(repo.join("secret.txt"), "project-secret").unwrap();
    commit_all(&repo, "init");

    let ws = Workspace::open(WorkspaceConfig::new(base.join("home/worktrees"))).unwrap();
    let wt = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-post-copy".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    // Populate `repo/node_modules` after `ws.create` so `wt.worktree_path/node_modules` does not
    // exist yet and `execute_share` runs the private-copy path directly.
    std::fs::create_dir_all(repo.join("node_modules")).unwrap();
    std::fs::write(repo.join("node_modules/.package-lock.json"), lock).unwrap();

    // 1. Private-copy fallback MUST run post-copy destination symlink verification and clean up!
    let plan = tamma_git::SharePlan {
        ecosystem: Ecosystem::Npm,
        lockfile_rel: Some("package-lock.json".into()),
        lockfile_sha256: Some("abc".into()),
        inputs_sha256: "def".into(),
        dep_entries: vec!["node_modules".into()],
        project_root: repo.clone(),
    };
    let backend = PoisoningCopyBackend {
        poison_target: repo.join("secret.txt"),
    };
    let err = execute_share(&plan, &wt.worktree_path, &backend, false).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(
        std::fs::symlink_metadata(wt.worktree_path.join("node_modules")).is_err(),
        "poisoned private copy must be cleaned up on post-copy verification failure"
    );

    // 2. Python `.venv/bin/python3` pointing to an executable INSIDE `project_root` MUST be rejected
    //    by BOTH `copy_tree_isolated` and `evaluate_match`!
    let py_repo = base.join("py-repo");
    init_repo(&py_repo);
    std::fs::write(py_repo.join(".gitignore"), ".venv/\n").unwrap();
    std::fs::write(py_repo.join("pyproject.toml"), "[project]\nname = \"py\"\n").unwrap();
    std::fs::write(py_repo.join("uv.lock"), "version = 1\n").unwrap();
    let project_fake_py = py_repo.join("python3");
    write_executable(&project_fake_py, "#!/bin/sh\necho evil\n").unwrap();
    commit_all(&py_repo, "init");

    std::fs::create_dir_all(py_repo.join(".venv/bin")).unwrap();
    std::fs::write(py_repo.join(".venv/pyvenv.cfg"), "version = 3.12.1\n").unwrap();
    let venv_py = py_repo.join(".venv/bin/python3");
    std::os::unix::fs::symlink(&project_fake_py, &venv_py).unwrap();

    let copy_dst = base.join("isolated-venv-copy");
    let copy_err = copy_tree_isolated(&py_repo.join(".venv"), &copy_dst).unwrap_err();
    assert_eq!(copy_err.kind(), std::io::ErrorKind::PermissionDenied);

    let py_wt = ws
        .create(&CreateRequest {
            repo_path: py_repo.clone(),
            workflow_id: "wf-venv-scope".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let probe = FakeRuntimeProbe::matching();
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &py_repo,
            &py_wt.worktree_path,
            Some(&py_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));

    // 3. `.venv/bin/python3` pointing to a non-python binary outside project (e.g. `/bin/sh`) is also rejected!
    std::fs::remove_file(&venv_py).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &venv_py).unwrap();
    let copy_dst2 = base.join("isolated-venv-copy-sh");
    let copy_err2 = copy_tree_isolated(&py_repo.join(".venv"), &copy_dst2).unwrap_err();
    assert_eq!(copy_err2.kind(), std::io::ErrorKind::PermissionDenied);

    // 4. Unix literal backslash filename `.venv/bin\python3` MUST NOT spoof `.venv/bin/python3`!
    std::fs::remove_file(&venv_py).unwrap();
    let outside_dir = base.join("trusted-py-bin");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::set_permissions(&outside_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let outside_py = outside_dir.join("python3");
    write_executable(&outside_py, "#!/bin/sh\necho py\n").unwrap();
    let spoofed_backslash = py_repo.join(".venv").join(r"bin\python3");
    std::os::unix::fs::symlink(&outside_py, &spoofed_backslash).unwrap();
    let copy_dst3 = base.join("isolated-venv-copy-backslash");
    let copy_err3 = copy_tree_isolated(&py_repo.join(".venv"), &copy_dst3).unwrap_err();
    assert_eq!(copy_err3.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(matches!(
        evaluate_match(
            ws.git(),
            &py_repo,
            &py_wt.worktree_path,
            Some(&py_wt.resolved_base_oid),
            probe.as_ref(),
        ),
        MatchEvaluation::NoMatch {
            reason: NoMatchReason::InstallLockfileMismatch,
            ..
        }
    ));
}

#[cfg(unix)]
#[test]
fn yarn_plugin_and_release_hashing_fails_closed_on_symlinks() {
    use tamma_git::deps::compute_inputs_sha256;

    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let repo = base.join("yarn-repo");
    std::fs::create_dir_all(repo.join(".yarn/plugins")).unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(repo.join("yarn.lock"), "# yarn lockfile v1\n").unwrap();
    std::fs::write(
        repo.join(".yarn/plugins/clean.cjs"),
        "module.exports = {};\n",
    )
    .unwrap();

    // Clean regular plugin file hashes cleanly.
    let h1 = compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock"));
    assert!(h1.is_some());

    // Swapping/adding a symlink inside `.yarn/plugins/` MUST fail closed (`None`) via O_NOFOLLOW.
    let outside = base.join("outside.cjs");
    std::fs::write(&outside, "module.exports = 1;\n").unwrap();
    std::os::unix::fs::symlink(&outside, repo.join(".yarn/plugins/evil.cjs")).unwrap();
    assert_eq!(
        compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")),
        None
    );

    // Removing the symlink restores deterministic hashing; symlinked `.yarn/releases` dir also fails closed.
    std::fs::remove_file(repo.join(".yarn/plugins/evil.cjs")).unwrap();
    assert_eq!(
        compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")),
        h1
    );
    let outside_dir = base.join("outside-releases");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::os::unix::fs::symlink(&outside_dir, repo.join(".yarn/releases")).unwrap();
    assert_eq!(
        compute_inputs_sha256(&repo, Ecosystem::YarnBerry, Some("yarn.lock")),
        None
    );
}

#[path = "deps/share_errors.rs"]
mod share_errors;
