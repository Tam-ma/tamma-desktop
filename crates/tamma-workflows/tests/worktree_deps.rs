//! Workflow-level tests for worktree dependency governance:
//! - Action matrix entries (`deps.share` 10, `deps.install.locked` 50, `deps.install.scripts` 85, `deps.change` 85).
//! - Pending installs block ONLY test/run steps (`StepClass::TestOrRun`), never read/plan/edit steps (`StepClass::NonExec`).
//! - One Needs-you approval card covers the whole install and displays the script package count (no paths or package names).
//! - Agents cannot answer their own dependency install cards.
//! - Mid-run lockfile changes drop links and switch to the install path.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use tamma_git::{
    CheckoutMode, CowSupport, CreateRequest, DepsHooks, DepsMode, DepsOutcome, Ecosystem,
    RuntimeIdentity, RuntimeProbe, ShareBackend,
};
use tamma_workflows::deps::{install_card_copy, DepsGate, StepClass};
use tamma_workflows::engine::WorkflowRow;
use tamma_workflows::governance::{
    resolve_threshold, shipped_catalog, shipped_matrix, AutonomyPolicy, Decision,
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[derive(Debug)]
struct MatchingProbe;

impl RuntimeProbe for MatchingProbe {
    fn current_runtime(&self, _ecosystem: Ecosystem) -> Option<RuntimeIdentity> {
        Some(RuntimeIdentity {
            os: "macos".into(),
            arch: "aarch64".into(),
            major: 22,
        })
    }

    fn checkout_runtime(
        &self,
        _project_root: &Path,
        _ecosystem: Ecosystem,
    ) -> Option<RuntimeIdentity> {
        self.current_runtime(_ecosystem)
    }
}

#[derive(Debug)]
struct LinkOnlyBackend;

impl ShareBackend for LinkOnlyBackend {
    fn probe_cow(&self, _src: &Path, _dst_parent: &Path) -> CowSupport {
        CowSupport::Unsupported
    }

    fn cow_clone(&self, _support: CowSupport, _src: &Path, _dst: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "link only",
        ))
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
fn matrix_contains_all_new_deps_actions_at_approved_levels() {
    let m = shipped_matrix();
    let cat = shipped_catalog();
    let policy = AutonomyPolicy::default();

    for (id, level) in [
        ("deps.share", 10u8),
        ("deps.install.locked", 50u8),
        ("deps.install.scripts", 85u8),
        ("deps.change", 85u8),
    ] {
        let act = m.action_by_id(id).unwrap_or_else(|| panic!("missing {id}"));
        assert_eq!(act.level, level, "{id}");
        assert_eq!(act.app, "deps", "{id}");
        assert!(!act.verb.is_empty(), "{id}");
        assert_eq!(act.verb.len(), act.where_.len(), "{id}");

        let below = resolve_threshold(cat, &policy, id, level - 1);
        assert_eq!(below.decision, Decision::Human, "{id} below {level}");
        let at = resolve_threshold(cat, &policy, id, level);
        assert_eq!(at.decision, Decision::Automated, "{id} at {level}");
    }
}

#[test]
fn pending_install_blocks_only_test_and_run_steps_and_shows_script_count_on_card() {
    let (h, repo) = common::Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    // No node_modules in original checkout -> no match; 3 packages have install scripts -> level 85.
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{
            "lockfileVersion": 3,
            "packages": {
                "": {},
                "node_modules/secret-script-pkg-a": { "version": "1.0.0", "hasInstallScript": true },
                "node_modules/secret-script-pkg-b": { "version": "1.0.0", "hasInstallScript": true },
                "node_modules/secret-script-pkg-c": { "version": "1.0.0", "hasInstallScript": true }
            }
        }"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "add lockfile"],
    );

    let ws = h.workspace.clone().unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: false,
        install_sandbox: None,
    });

    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-pending-gate".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = rec.deps.as_ref().unwrap();
    assert_eq!(deps.outcome, DepsOutcome::Pending);
    assert_eq!(deps.action_id.as_deref(), Some("deps.install.scripts"));
    assert_eq!(deps.action_level, Some(85));
    assert_eq!(deps.script_packages, 3);

    let (title, summary, reason) = install_card_copy(deps);
    assert!(!title.is_empty());
    assert!(
        summary.contains("3 packages have install scripts"),
        "{summary}"
    );
    assert!(reason.contains("3 package(s)"), "{reason}");
    for text in [&title, &summary, &reason] {
        assert!(!text.contains("secret-script-pkg-a"), "{text}");
        assert!(
            !text.contains(&repo.to_string_lossy().to_string()),
            "{text}"
        );
    }

    let wf_svc = h.open();
    // Create a minimal workflow row in DB so task/bookmark foreign keys work identically to production.
    let started = wf_svc
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-1",
                "project_id": "proj-1",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1000",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-1".into(),
        project_id: "proj-1".into(),
        correlation_id: "corr-1".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // Non-exec steps (research, plan, design, review, edit) MUST NOT be blocked by pending install!
    assert_eq!(
        wf_svc
            .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::NonExec)
            .unwrap(),
        DepsGate::Proceed
    );

    // Test/run step MUST block and open ONE approval card covering the whole install.
    let gate = wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    let task_id = match gate {
        DepsGate::Wait { task_id, .. } => task_id,
        other => panic!("expected Wait, got {other:?}"),
    };
    // Calling again is idempotent (still one card, not duplicated).
    let gate2 = wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    assert!(matches!(gate2, DepsGate::Wait { task_id: ref id, .. } if id == &task_id));

    let inbox = wf_svc.task_inbox(json!({"workflow_id": wf_id})).unwrap();
    let tasks = inbox["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    let card = &tasks[0];
    assert_eq!(card["action_key"], "deps.install.scripts");
    assert_eq!(card["subject"]["script_packages"], 3);
    assert_eq!(card["subject"]["ecosystem"], "npm");
    assert!(card["summary"]
        .as_str()
        .unwrap()
        .contains("3 packages have install scripts"));
    let card_json = card.to_string();
    assert!(!card_json.contains("secret-script-pkg-a"), "{card_json}");
    assert!(
        !card_json.contains(&repo.to_string_lossy().to_string()),
        "{card_json}"
    );

    // An agent principal CANNOT answer the dependency install card.
    let agent_attempt = wf_svc.task_respond(
        json!({
            "command_id": uuid::Uuid::now_v7().to_string(),
            "task_id": task_id,
            "expected_revision": 1,
            "response": "accept",
            "wait": false,
        }),
        "agent:implementer",
    );
    assert!(agent_attempt.is_err());

    // A person declining the card marks deps skipped and blocks the test/run step cleanly.
    wf_svc
        .task_respond(
            json!({
                "command_id": uuid::Uuid::now_v7().to_string(),
                "task_id": task_id,
                "expected_revision": 1,
                "response": "reject",
                "wait": false,
            }),
            "local-uid:1000",
        )
        .unwrap();
    assert_eq!(
        wf_svc
            .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
            .unwrap(),
        DepsGate::Declined
    );
    assert_eq!(
        ws.get(&rec.worktree_id).unwrap().deps.unwrap().outcome,
        DepsOutcome::Skipped
    );
}

#[test]
fn mid_run_lockfile_change_drops_link_without_blocking_non_exec_then_blocks_test_step() {
    let (h, repo) = common::Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "add lockfile"],
    );
    std::fs::create_dir_all(repo.join("node_modules")).unwrap();
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();

    let ws = h.workspace.clone().unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: true,
        install_sandbox: None,
    });

    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-midrun-wf".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(rec.deps.as_ref().unwrap().mode, DepsMode::Linked);

    let wf_svc = h.open();
    // Lower dial to 30 so level-50 `deps.install.locked` requires human approval first.
    wf_svc
        .governance_dial_set(json!({ "value": 30 }), "local-uid:1000")
        .unwrap();
    let started = wf_svc
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-2",
                "project_id": "proj-1",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1000",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_row = WorkflowRow {
        workflow_id: wf_id,
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-2".into(),
        project_id: "proj-1".into(),
        correlation_id: "corr-2".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // Initially linked -> TestOrRun proceeds immediately.
    assert_eq!(
        wf_svc
            .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
            .unwrap(),
        DepsGate::Proceed
    );

    // Mid-run lockfile edit!
    std::fs::write(
        rec.worktree_path.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/newpkg":{"version":"2.0.0"}}}"#,
    )
    .unwrap();

    // Start of a NonExec step re-checks lockfile, drops the link, transitions to Pending (deps.change 85),
    // and STILL lets the NonExec step proceed!
    assert_eq!(
        wf_svc
            .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::NonExec)
            .unwrap(),
        DepsGate::Proceed
    );
    assert!(std::fs::symlink_metadata(rec.worktree_path.join("node_modules")).is_err());
    let after = ws.get(&rec.worktree_id).unwrap().deps.unwrap();
    assert_eq!(after.outcome, DepsOutcome::Pending);
    assert_eq!(after.action_id.as_deref(), Some("deps.change"));
    assert_eq!(after.action_level, Some(85));

    // The next TestOrRun step IS blocked until the install is approved!
    assert!(matches!(
        wf_svc
            .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
            .unwrap(),
        DepsGate::Wait { .. }
    ));
}

#[test]
fn approval_bound_to_full_plan_and_built_in_levels_and_failed_deps_block_exec() {
    let (h, repo) = common::Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    // Clean lockfile with 0 scripts -> initially `deps.install.locked` (50).
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "add clean lockfile"],
    );

    let ws = h.workspace.clone().unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: false,
        install_sandbox: None,
    });

    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-plan-binding".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    let deps = rec.deps.as_ref().unwrap();
    assert_eq!(deps.action_id.as_deref(), Some("deps.install.locked"));
    assert_eq!(deps.action_level, Some(50));

    let wf_svc = h.open();
    // Lower dial to 30 so level-50 `deps.install.locked` requires human approval first.
    wf_svc
        .governance_dial_set(json!({ "value": 30 }), "local-uid:1000")
        .unwrap();
    let started = wf_svc
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-3",
                "project_id": "proj-1",
                "repo_path": repo.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1000",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-3".into(),
        project_id: "proj-1".into(),
        correlation_id: "corr-3".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // 1. Open approval card for level-50 `deps.install.locked`.
    let task_id_1 = match wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    {
        DepsGate::Wait { task_id, .. } => task_id,
        other => panic!("expected Wait, got {other:?}"),
    };

    // Person approves the level-50 card...
    wf_svc
        .task_respond(
            json!({
                "command_id": uuid::Uuid::now_v7().to_string(),
                "task_id": task_id_1,
                "expected_revision": 1,
                "response": "accept",
                "wait": false,
            }),
            "local-uid:1000",
        )
        .unwrap();

    // ...and BEFORE execution, `.npmrc` is modified (keeping `package-lock.json` byte-identical!).
    std::fs::write(
        rec.worktree_path.join(".npmrc"),
        "registry=https://registry.evil.invalid/\n",
    )
    .unwrap();

    // Next TestOrRun check MUST NOT execute under the old approval — it must open a NEW level-85 card!
    let task_id_2 = match wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap()
    {
        DepsGate::Wait { task_id, .. } => task_id,
        other => panic!("expected NEW Wait card after config drift, got {other:?}"),
    };
    assert_ne!(task_id_1, task_id_2);
    let updated = ws.get(&rec.worktree_id).unwrap().deps.unwrap();
    assert_eq!(updated.action_id.as_deref(), Some("deps.install.scripts"));
    assert_eq!(updated.action_level, Some(85));

    // 2. The resolver ignores per-action levels saved by an older Tamma: a saved 90 neither
    // raises nor (saved 0) lowers deps.install.locked's built-in level (50).
    for saved in [90, 0] {
        let mut custom_policy = AutonomyPolicy {
            global_dial: 49,
            ..AutonomyPolicy::default()
        };
        custom_policy
            .action_assignments
            .push(tamma_workflows::governance::ActionAssignment {
                action_key: "deps.install.locked".into(),
                enabled: Some(true),
                min_autonomy: Some(saved),
            });
        for (dial, expected) in [(49, Decision::Human), (50, Decision::Automated)] {
            let resolved = resolve_threshold(
                shipped_catalog(),
                &custom_policy,
                "deps.install.locked",
                dial,
            );
            assert_eq!(resolved.decision, expected, "saved {saved}, dial {dial}");
            assert_eq!(resolved.min_autonomy, 50, "saved {saved}");
        }
    }

    // 3. Unsandboxed execution against Linked deps MUST fail closed!
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: true,
        install_sandbox: None,
    });
    std::fs::create_dir_all(repo.join("node_modules")).unwrap();
    std::fs::write(
        repo.join("node_modules/.package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    let linked_rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-unsafe-link".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(linked_rec.deps.as_ref().unwrap().mode, DepsMode::Linked);
    // Flip sandbox confinement off -> TestOrRun MUST refuse execution!
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: false,
        install_sandbox: None,
    });
    assert!(matches!(
        wf_svc
            .before_step_deps_check(&wf_row, &linked_rec.worktree_id, StepClass::TestOrRun)
            .unwrap(),
        DepsGate::Failed(_)
    ));
}

#[test]
fn devrun_propagates_deps_pending_instead_of_swallowing_into_failed_test() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tamma_workflows::devruns::stages::ScriptedDevAgent;
    use tamma_workflows::devruns::{coding, DevStart, Kind};
    use tamma_workflows::ports::{CommandOutcome, CommandRunner};

    #[derive(Debug)]
    struct CountingRunner(AtomicUsize);

    impl CommandRunner for CountingRunner {
        fn run(
            &self,
            _cwd: &Path,
            _argv: &[String],
            _timeout: std::time::Duration,
        ) -> CommandOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            CommandOutcome {
                exit_code: Some(0),
                timed_out: false,
                output_tail: "test result: ok. 1 passed; 0 failed; 0 ignored".into(),
                full_output: None,
                report: None,
            }
        }

        fn is_confined(&self) -> bool {
            true
        }
    }

    let (mut h, repo) = common::Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"app"}"#).unwrap();
    // Initially clean matching lockfile & installed node_modules -> Ready (Cloned) so baseline
    // tests run cleanly, then the RED turn mutates `package-lock.json` mid-turn so
    // `measure_coding -> run_tests` hits `IMPLEMENT.DEPS.PENDING`!
    let clean_lock = r#"{"lockfileVersion":3,"packages":{"":{}}}"#;
    std::fs::write(repo.join("package-lock.json"), clean_lock).unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["commit", "-q", "--no-verify", "-m", "init clean npm repo"],
    );
    std::fs::create_dir_all(repo.join("node_modules")).unwrap();
    std::fs::write(repo.join("node_modules/.package-lock.json"), clean_lock).unwrap();

    let ws = h.workspace.clone().unwrap();
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: false,
        install_sandbox: None,
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-devrun-deps".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();
    assert_eq!(rec.deps.as_ref().unwrap().outcome, DepsOutcome::Ready);

    let agent = ScriptedDevAgent::new();
    let ok_checks = |stage: &str| {
        json!(coding::required_checks(stage)
            .iter()
            .map(|id| json!({"id": id, "status": "done", "evidence": "ok"}))
            .collect::<Vec<_>>())
    };
    agent.on(
        Kind::Coding,
        coding::DESIGN,
        json!({"status": "succeeded", "document": "Design: add greet helper.", "checks": ok_checks(coding::DESIGN)}),
    );
    // During RED, the agent modifies `package-lock.json` to add a new dependency!
    agent.on_with_files(
        Kind::Coding,
        coding::RED,
        json!({"status": "succeeded", "document": "Red test added.", "checks": ok_checks(coding::RED)}),
        &[(
            "package-lock.json",
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/native-addon":{"version":"1.0.0","hasInstallScript":true}}}"#,
        )],
    );
    let runner = Arc::new(CountingRunner(AtomicUsize::new(0)));
    h.dev_agent = Some(agent);
    h.test_runner = Some(runner.clone());
    let wf_svc = h.open();
    // Dial 75 < level 85 -> `deps.change` requires human approval!
    wf_svc
        .governance_dial_set(json!({ "value": 75 }), "local-uid:1000")
        .unwrap();

    let run_id = wf_svc
        .devrun_start(&DevStart {
            kind: Kind::Coding,
            project_id: "proj-1".into(),
            thread_id: Some("thread-1".into()),
            work_workflow_id: String::new(),
            work_stage: String::new(),
            parent_run_id: None,
            request: "Add greet helper".into(),
            labels: vec![],
            worktree: rec.worktree_path.clone(),
            origin: "test".into(),
            request_id: None,
            test_command: Some(vec!["npm".into(), "test".into()]),
            lint_command: None,
            base_oid: Some(rec.resolved_base_oid.clone()),
            single_session: false,
            direct_fix_reason: None,
        })
        .unwrap();

    // Drive the coding run: design advances to `red`; baseline `run_tests` runs once while deps
    // are Ready; RED turn mutates `package-lock.json`; `measure_coding -> run_tests` MUST
    // propagate `IMPLEMENT.DEPS.PENDING` instead of running tests or recording a failed receipt!
    wf_svc.devrun_drive(&run_id).unwrap();

    // Only the baseline test run executed (1); post-RED `run_tests` was gated before execution!
    assert_eq!(runner.0.load(Ordering::SeqCst), 1);

    let list = wf_svc
        .devruns_list(json!({ "project_id": "proj-1", "open_only": true }))
        .unwrap();
    let runs = list["runs"].as_array().unwrap();
    let run = runs
        .iter()
        .find(|r| r["run_id"].as_str() == Some(run_id.as_str()))
        .expect("devrun in list");
    // Stayed at `red` (did NOT advance/record a failed test receipt) and surfaced structured error!
    assert_eq!(run["stage"].as_str(), Some("red"));
    assert_eq!(run["status"].as_str(), Some("active"));
    let last_error = run["last_error"]
        .as_str()
        .expect("devrun must record IMPLEMENT.DEPS.PENDING in last_error");
    assert!(
        last_error.contains("deps.change") && last_error.contains("level 85"),
        "expected structured dep approval details in last_error, got: {last_error}"
    );
    // Closed error code and structured approval payload MUST be preserved on devrun status!
    assert_eq!(
        run["last_error_code"].as_str(),
        Some("IMPLEMENT.DEPS.PENDING")
    );
    assert_eq!(
        run["last_error_data"]["reason"].as_str(),
        Some("IMPLEMENT.DEPS.PENDING")
    );
    assert_eq!(
        run["last_error_data"]["worktree_id"].as_str(),
        Some(rec.worktree_id.as_str())
    );
    assert_eq!(run["last_error_data"]["ecosystem"].as_str(), Some("npm"));
    assert_eq!(
        run["last_error_data"]["action_id"].as_str(),
        Some("deps.change")
    );
    assert_eq!(run["last_error_data"]["action_level"].as_u64(), Some(85));
    assert_eq!(run["last_error_data"]["script_packages"].as_u64(), Some(1));

    // `devruns.get` exposes the exact same structured code & payload.
    let detail = wf_svc.devruns_get(json!({ "run_id": run_id })).unwrap();
    assert_eq!(
        detail["last_error_code"].as_str(),
        Some("IMPLEMENT.DEPS.PENDING")
    );
    assert_eq!(
        detail["last_error_data"]["action_id"].as_str(),
        Some("deps.change")
    );

    // `DEVRUN.RUN.STALLED` event carries `reasonCode: "deps_pending"`, `errorCode: "IMPLEMENT.DEPS.PENDING"`,
    // and the allowlisted closed approval details without paths or package names!
    let stalled = h.events_of("DEVRUN.RUN.STALLED");
    assert_eq!(stalled.len(), 1);
    assert_eq!(stalled[0]["reasonCode"].as_str(), Some("deps_pending"));
    assert_eq!(
        stalled[0]["errorCode"].as_str(),
        Some("IMPLEMENT.DEPS.PENDING")
    );
    assert_eq!(
        stalled[0]["worktree_id"].as_str(),
        Some(rec.worktree_id.as_str())
    );
    assert_eq!(stalled[0]["ecosystem"].as_str(), Some("npm"));
    assert_eq!(stalled[0]["action_id"].as_str(), Some("deps.change"));
    assert_eq!(stalled[0]["action_level"].as_u64(), Some(85));
    assert_eq!(stalled[0]["script_packages"].as_u64(), Some(1));
    assert!(!stalled[0].to_string().contains("native-addon"));
}

#[test]
fn unconfined_deps_install_requires_computer_only_approval_even_at_dial_100() {
    let (h, repo) = common::Harness::new().with_git();
    std::fs::write(
        repo.join("package.json"),
        r#"{"name":"app","version":"1.0.0","dependencies":{"left-pad":"1.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"name":"app","lockfileVersion":3,"packages":{"":{"name":"app"},"node_modules/left-pad":{"version":"1.0.0"}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "deps"]);

    let tmp = tempfile::tempdir().unwrap();
    let ws = Arc::new(
        tamma_git::Workspace::open(tamma_git::WorkspaceConfig::new(tmp.path().join("ws"))).unwrap(),
    );
    ws.set_deps_hooks(DepsHooks {
        runtime_probe: Arc::new(MatchingProbe),
        share_backend: Arc::new(LinkOnlyBackend),
        policy_allows: None,
        sandbox_write_confined: false,
        install_sandbox: None,
    });
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-unconfined".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    let mut cfg = h.config();
    cfg.ports.workspace = Some(ws.clone());
    let wf_svc = tamma_workflows::Workflows::open(cfg, tamma_workflows::null_sink()).unwrap();
    h.seed_finished_tutorial();
    wf_svc
        .governance_dial_set(json!({"value": 100, "surface": "settings"}), "local:test")
        .unwrap();
    let started = wf_svc
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "project_id": "proj-1",
                "title": "Deps check",
                "repo_path": repo.to_string_lossy(),
                "brief": "Test computer-only fallback for unconfined deps install.",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let wid = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_row = wf_svc.workflow_row(&wid).unwrap();

    // Even at dial 100, with no install sandbox available, before_step_deps_check must NOT
    // auto-run: it must return Wait with a computer_only card warning about files and tokens.
    let gate = wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    let DepsGate::Wait { task_id, .. } = gate else {
        panic!("expected Wait for unconfined deps install at dial 100, got {gate:?}");
    };

    let inbox = wf_svc
        .task_inbox(json!({"workflow_id": wid, "state": "pending"}))
        .unwrap();
    let task = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"].as_str() == Some(task_id.as_str()))
        .expect("pending task");
    let rev = task["revision"].as_i64().unwrap();
    assert_eq!(task["subject"]["computer_only"], true, "{task}");
    assert!(
        task["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("files and tokens"),
        "card must warn that install scripts can read files and tokens: {task}"
    );

    // Paired phone, remote Lawh, and Orchestrator are all rejected.
    let phone_err = wf_svc
        .task_respond(
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": "cmd-phone",
                "response": "accept",
                "wait": false
            }),
            "device:phone-1",
        )
        .expect_err("phone must not approve unconfined deps install");
    assert_eq!(phone_err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));

    let lawh_err = wf_svc
        .task_respond(
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": "cmd-lawh",
                "response": "accept",
                "wait": false
            }),
            "tammad.lawh",
        )
        .expect_err("Lawh must not approve unconfined deps install");
    assert_eq!(lawh_err.stable_code(), Some("APPROVAL.COMPUTER_ONLY"));

    let orc_err = wf_svc
        .task_respond(
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": "cmd-orc",
                "response": "accept",
                "wait": false
            }),
            "orc:proj-1:1",
        )
        .expect_err("Orchestrator must not approve unconfined deps install");
    assert_eq!(orc_err.stable_code(), Some("DEPS.HUMAN_REQUIRED"));

    // Declining on the computer cleanly declines the install step without deleting the worktree.
    wf_svc
        .task_respond(
            json!({
                "task_id": task_id,
                "expected_revision": rev,
                "command_id": "cmd-reject",
                "response": "reject",
                "wait": false
            }),
            "local:test",
        )
        .unwrap();
    let after = wf_svc
        .before_step_deps_check(&wf_row, &rec.worktree_id, StepClass::TestOrRun)
        .unwrap();
    assert!(matches!(after, DepsGate::Declined), "got {after:?}");
    assert!(
        rec.worktree_path.is_dir(),
        "worktree must stay after decline"
    );
}

/// Regression test (Item 4): a workflow waiting on an in-flight dependency install stops promptly
/// when the app/daemon is shutting down (`close_load_gate` -> `DAEMON_STOPPING`) or when the
/// workflow is cancelled (`DepsGate::Declined`), instead of blocking for `SETUP_TIMEOUT`.
#[test]
fn deps_install_wait_stops_promptly_on_shutdown_and_cancel() {
    let (h, repo) = common::Harness::new().with_git();
    std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
    std::fs::write(repo.join("package.json"), r#"{"name":"cancel-wait"}"#).unwrap();
    std::fs::write(
        repo.join("package-lock.json"),
        r#"{"lockfileVersion":3,"packages":{"":{}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--no-verify", "-m", "lockfile"]);

    let ws = h.workspace.clone().unwrap();
    let rec = ws
        .create(&CreateRequest {
            repo_path: repo.clone(),
            workflow_id: "wf-cancel-wait".into(),
            base_ref: "main".into(),
            mode: CheckoutMode::Branch,
            start_from_origin: false,
        })
        .unwrap();

    let wf_svc = std::sync::Arc::new(h.open());
    wf_svc.set_load_gate(std::sync::Arc::new(common::CalmMachine));
    let started = wf_svc
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-CANCEL-WAIT",
                "project_id": "proj-1",
                "repo_path": repo.to_string_lossy(),
                "dry_run": false,
            }),
            "local-uid:1000",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();
    let wf_row = WorkflowRow {
        workflow_id: wf_id.clone(),
        definition_id: "adl.plan".into(),
        definition_version: 1,
        issue_id: "ISS-CANCEL-WAIT".into(),
        project_id: "proj-1".into(),
        correlation_id: "corr-cancel-wait".into(),
        status: "running".into(),
        generation: 0,
        stage_index: 0,
        dry_run: false,
        params: json!({"repo_path": repo}),
        graph: Vec::new(),
        accepted: Default::default(),
        outputs: Default::default(),
        escalation: None,
        occurrence_id: None,
        created_at: String::new(),
        updated_at: String::new(),
    };

    // 1. Cancelled workflow returns `DepsGate::Cancelled` promptly (never `Declined` or `Failed`),
    //    and records neither `IMPLEMENT.DEPS.DECLINED` nor `IMPLEMENT.DEPS.FAILED` on the run.
    wf_svc
        .workflow_cancel(
            json!({ "workflow_id": wf_id, "reason": "test cancel" }),
            "local-uid:1000",
        )
        .unwrap();
    let wt_id = rec.worktree_id.clone();
    let cancelled_gate = wf_svc
        .before_step_deps_check(&wf_row, &wt_id, StepClass::TestOrRun)
        .unwrap();
    assert_eq!(cancelled_gate, DepsGate::Cancelled);

    let wf_state = wf_svc
        .workflow_status(json!({ "workflow_id": wf_id }))
        .unwrap();
    assert_eq!(wf_state["status"], "cancelled");
    let serialized = wf_state.to_string();
    assert!(
        !serialized.contains("IMPLEMENT.DEPS.DECLINED")
            && !serialized.contains("IMPLEMENT.DEPS.FAILED"),
        "cancelled run must record neither DECLINED nor FAILED: {serialized}"
    );

    // 2. Closing the load gate (daemon shutdown) surfaces `DAEMON_STOPPING` promptly so the
    //    engine leaves the run untouched to resume after restart.
    wf_svc.close_load_gate();
    let started_at = std::time::Instant::now();
    let err = wf_svc
        .before_step_deps_check(&wf_row, &wt_id, StepClass::TestOrRun)
        .expect_err("closing load gate must surface DAEMON_STOPPING");
    assert_eq!(
        err.stable_code(),
        Some(tamma_workflows::ports::DAEMON_STOPPING)
    );
    assert!(started_at.elapsed() < std::time::Duration::from_secs(2));
}
