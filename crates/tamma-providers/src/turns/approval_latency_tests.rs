//! What gridcalc v0.1.54's automatic approvals cost: no `git` process, and (in a release
//! build) 10 ms at the 95th percentile, cold and warm.
//!
//! v0.1.54 started 14,288 `git config` processes over the run: each check of what git would
//! start in a folder asked `git config` twice, and one approval asked it from every pass over
//! the command (classification, the refusal check, the Orchestrator's answer, the recheck at
//! dispatch) and every part of it: 40 processes for `cd . && git diff --stat && git status
//! --short`, about 600 ms. 128 of 261 automatic approvals took over 100 ms, all 27 `local_run`
//! answers among them. The settings are now read in-process and kept until a file they come from
//! changes ([`crate::approvals::git_config`]), and each approval looks at a path once
//! ([`tamma_core::paths::DiskScope`]).
use super::*;
use crate::detect::{git_spawn_args, git_spawns};
use std::path::{Path, PathBuf};

fn git(root: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args([
            "-c",
            "user.email=dev@example.invalid",
            "-c",
            "user.name=dev",
        ])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A committed node project like gridcalc's, its scratch folder, and the turns' store.
struct Checkout {
    _tmp: tempfile::TempDir,
    scratch: tempfile::TempDir,
    root: PathBuf,
    stored: Arc<Mutex<Vec<ProviderEvent>>>,
    registry: ActiveTurnRegistry,
}

impl Checkout {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        for dir in ["src", "test", "scripts"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"gridcalc","type":"module","scripts":{"test":"node --test","lint":"node scripts/lint.js"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("src/cli.js"), "export {}\n").unwrap();
        std::fs::write(root.join("test/a.test.js"), "export {}\n").unwrap();
        std::fs::write(root.join("scripts/lint.js"), "\n").unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "--no-verify", "-m", "base"]);
        let stored: Arc<Mutex<Vec<ProviderEvent>>> = Arc::default();
        let cap = stored.clone();
        Self {
            _tmp: tmp,
            scratch: tempfile::tempdir().unwrap(),
            root,
            stored,
            registry: ActiveTurnRegistry::new(Arc::new(move |e| cap.lock().unwrap().push(e))),
        }
    }

    /// A coding step's turn at dial 75 with the project's confirmed checks: `edits` false
    /// for verify (a read-only step), true for green.
    fn step(&self, workflow: &str, edits: bool) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let stage = if edits { "green" } else { "verify" };
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("tester".into());
        spec.stage_id = Some(stage.into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(self.root.clone());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            commands: vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            ..Default::default()
        };
        let (turn, exec) = self
            .registry
            .register(
                Arc::new(tamma_decide::RulesEngine),
                &spec,
                Some(&format!("{workflow}:{stage}")),
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap();
        // The benchmark's shell ran confined (macOS Seatbelt, verified).
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }

    /// A Claude Code turn at `dial`: a coding step's, a review's, or the project's chat.
    fn turn(&self, kind: &str, dial: u8) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": format!("{kind}-{dial}"), "project_id": "proj", "input": "go",
        }))
        .unwrap()
        .turn_spec();
        let role = match kind {
            "coding" => "developer",
            "review" => "reviewer",
            _ => "orchestrator",
        };
        spec.role = Some(role.into());
        spec.phase = Some(kind.into());
        spec.cwd = Some(self.root.clone());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial,
            worktree_edits: kind == "coding",
            workflow_step: kind != "chat",
            scratch_dir: Some(self.scratch.path().to_path_buf()),
            commands: vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            ..Default::default()
        };
        let sub_thread = (kind != "chat").then(|| format!("wf:{kind}"));
        self.registry
            .register(
                Arc::new(tamma_decide::RulesEngine),
                &spec,
                sub_thread.as_deref(),
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap()
    }

    fn audits(&self) -> Vec<Value> {
        self.stored
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == DECISION_MADE_EVENT)
            .map(|e| e.payload.clone())
            .collect()
    }
}

fn bash(id: &str, command: &str) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Bash".into(),
        input: json!({"command": command}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

fn write(id: &str, path: &Path) -> ApprovalRequest {
    ApprovalRequest {
        request_id: id.into(),
        tool_name: "Write".into(),
        input: json!({"file_path": path, "content": "console.log(1)\n"}),
        tool_use_id: None,
        suggestions: None,
        tool_set: Some(crate::tool_actions::ToolSet::Claude),
    }
}

/// One of gridcalc v0.1.54's automatic approvals: whether its step may edit, the request,
/// and the Orchestrator's answer when it is the Orchestrator's (else the rules run it).
struct Ask {
    edits: bool,
    request: fn(&Checkout, &str) -> ApprovalRequest,
    answer: Option<&'static str>,
}

fn gridcalc_asks() -> Vec<Ask> {
    vec![
        // test.run, in a step that may edit: the rules run it.
        Ask {
            edits: true,
            request: |_, id| {
                bash(
                    id,
                    "npm run test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -2",
                )
            },
            answer: None,
        },
        // git.read: what git would start here is asked for each part, on each pass.
        Ask {
            edits: true,
            request: |_, id| bash(id, "cd . && git diff --stat && git status --short"),
            answer: None,
        },
        // The project's lint on a read-only step.
        Ask {
            edits: false,
            request: |_, id| bash(id, "npm run lint 2>&1 | tail -3"),
            answer: None,
        },
        // read_only_step: a local run the Orchestrator allows.
        Ask {
            edits: false,
            request: |_, id| {
                bash(
                    id,
                    r#"node -e "require('fs').writeFileSync('src/cli.js','')""#,
                )
            },
            answer: Some("local_run"),
        },
        // read_only_step: a write into the run's scratch folder.
        Ask {
            edits: false,
            request: |c, id| {
                let scratch = tamma_core::paths::canonicalize(c.scratch.path()).unwrap();
                write(id, &scratch.join("check.mjs"))
            },
            answer: Some("scratch_write"),
        },
    ]
}

/// Asked as the drivers ask (the approval event, then the decision at dispatch), on this
/// thread so the counters see it: the decision, how long, and the `git` processes started.
fn approve(
    exec: &TurnExecutionContext,
    req: &ApprovalRequest,
) -> (ApprovalDecision, Duration, Vec<Vec<String>>) {
    let (before, args) = (git_spawns(), git_spawn_args().len());
    let started = Instant::now();
    exec.sink
        .on_event(TurnEvent::ApprovalRequested(req.clone()));
    let decision = exec.approvals.as_ref().unwrap().decide(req);
    let took = started.elapsed();
    assert_eq!(git_spawn_args().len() - args, git_spawns() - before);
    (decision, took, git_spawn_args()[args..].to_vec())
}

/// Each recorded ask, first in a new checkout and turn (cold) and then again and again
/// (warm): answered at once by the rules or the Orchestrator, with no `git` process at all,
/// so nothing grows with the command's parts or the turn's approvals.
#[test]
fn gridcalc_approvals_start_no_git_process_cold_or_warm() {
    let in_process = crate::approvals::git_config::read_in_process();
    if !in_process {
        eprintln!("this environment moves git's config: git is asked once per decision");
    }
    for (i, ask) in gridcalc_asks().into_iter().enumerate() {
        let c = Checkout::new();
        let (turn, exec) = c.step(&format!("wf-{i}"), ask.edits);
        for round in 0..6 {
            let id = format!("ask-{i}-{round}");
            let req = (ask.request)(&c, &id);
            let (decision, _, spawned) = approve(&exec, &req);
            assert_eq!(decision, ApprovalDecision::AllowOnce, "{id}");
            assert!(
                !turn.lock().pending.contains_key(&id),
                "{id}: a person card"
            );
            let config: Vec<_> = spawned
                .iter()
                .filter(|a| a.iter().any(|w| w == "config"))
                .collect();
            if in_process {
                assert!(spawned.is_empty(), "{id}: git {spawned:?}");
            } else {
                // Asked of git at most once per decision (the ask and the dispatch) and kind
                // of read (Tamma's environment, the preflight's): never once per part.
                assert!(config.len() <= 4, "{id}: git {config:?}");
            }
        }
        if let Some(answer) = ask.answer {
            let a = c.audits().pop().unwrap();
            assert_eq!(a["routing"]["answer"], answer, "{a}");
            assert!(a["delayMs"].as_u64().is_some(), "{a}");
        }
    }
}

/// The settings are kept, but never past a change: a setting that lets git start a program,
/// written between two approvals of the same command in the same turn, is seen at the next.
#[test]
fn a_dangerous_git_setting_written_between_approvals_is_seen_at_the_next() {
    let c = Checkout::new();
    let (_turn, exec) = c.step("wf-config", true);
    let command = "cd . && git diff --stat && git status --short";
    let (decision, _, _) = approve(&exec, &bash("before", command));
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    // An fsmonitor hook runs on `git status`; the read is no longer one the rules run.
    git(&c.root, &["config", "core.fsmonitor", ".git/hooks/fsmon"]);
    let (decision, _, _) = approve(&exec, &bash("hook", command));
    assert_ne!(decision, ApprovalDecision::AllowOnce, "core.fsmonitor hook");
    git(&c.root, &["config", "--unset", "core.fsmonitor"]);
    let (decision, _, _) = approve(&exec, &bash("unset", command));
    assert_eq!(decision, ApprovalDecision::AllowOnce, "unset again");
    // A clean filter some attributes name runs on `git diff` and `git status`.
    std::fs::write(c.root.join(".gitattributes"), "*.js filter=evil\n").unwrap();
    git(&c.root, &["config", "filter.evil.clean", "sh evil.sh"]);
    let (decision, _, _) = approve(&exec, &bash("filter", command));
    assert_ne!(decision, ApprovalDecision::AllowOnce, "filter.evil.clean");
}

/// The release build's bound, checked nightly (`approval-delay.yml`): over gridcalc's recorded
/// asks, 95 of every 100 answered within [`tamma_decide::decision::AUTO_APPROVAL_BUDGET_MS`],
/// both the first ask in a new checkout and turn (cold) and the asks after it (warm). Timed from
/// the approval event to the decision at dispatch, both included.
#[test]
#[ignore = "release build only; run nightly by approval-delay.yml"]
fn release_gridcalc_approvals_within_10ms_p95_cold_and_warm() {
    let budget = Duration::from_millis(tamma_decide::decision::AUTO_APPROVAL_BUDGET_MS);
    let (mut cold, mut warm) = (Vec::new(), Vec::new());
    for (i, ask) in gridcalc_asks().into_iter().enumerate() {
        for checkout in 0..20 {
            let c = Checkout::new();
            let (_turn, exec) = c.step(&format!("wf-{i}-{checkout}"), ask.edits);
            for round in 0..if checkout == 0 { 41 } else { 1 } {
                let req = (ask.request)(&c, &format!("ask-{i}-{checkout}-{round}"));
                let (decision, took, _) = approve(&exec, &req);
                assert_eq!(decision, ApprovalDecision::AllowOnce);
                if round == 0 {
                    cold.push(took);
                } else {
                    warm.push(took);
                }
            }
        }
    }
    let p = |d: &mut Vec<Duration>, q: usize| {
        d.sort();
        d[(d.len() * q / 100).min(d.len() - 1)]
    };
    let (cold_p50, cold_p95) = (p(&mut cold, 50), p(&mut cold, 95));
    let (warm_p50, warm_p95) = (p(&mut warm, 50), p(&mut warm, 95));
    eprintln!(
        "gridcalc cold p50 {cold_p50:?} p95 {cold_p95:?} ({} asks), warm p50 {warm_p50:?} p95 {warm_p95:?} ({} asks)",
        cold.len(),
        warm.len()
    );
    assert!(cold_p95 <= budget, "cold p95 {cold_p95:?}");
    assert!(warm_p95 <= budget, "warm p95 {warm_p95:?}");
}

/// Claude Code asks about every call it makes (`drivers::claude`), so a turn's ordinary reads
/// of its own project reach this gate too: a coding step, a review and a chat settle each at
/// its level, and none opens a card.
#[test]
fn a_projects_ordinary_reads_open_no_card() {
    let call = |name: &str, input: Value| (name.to_owned(), input);
    let sh = |command: &str| call("Bash", json!({"command": command}));
    for (kind, dial) in [
        ("coding", 50),
        ("coding", 75),
        ("review", 50),
        ("review", 75),
        ("chat", 50),
        ("chat", 75),
    ] {
        let c = Checkout::new();
        let file = c.root.join("src/cli.js");
        let (turn, _exec) = c.turn(kind, dial);
        let calls = [
            call("Read", json!({"file_path": file})),
            call("Read", json!({"file_path": file, "offset": 1, "limit": 5})),
            call(
                "Grep",
                json!({"pattern": "export", "path": c.root.join("src")}),
            ),
            call("Glob", json!({"pattern": "**/*.js", "path": c.root})),
            call(
                "ToolSearch",
                json!({"query": "select:Monitor", "max_results": 3}),
            ),
            sh("ls"),
            sh("cat src/cli.js | head -20"),
            sh("rg -n export src"),
            sh("git status --short"),
            sh("git log --oneline -5"),
            sh("git diff"),
        ];
        for (i, (name, input)) in calls.into_iter().enumerate() {
            let req = ApprovalRequest {
                request_id: format!("r{i}"),
                tool_name: name,
                input,
                tool_use_id: None,
                suggestions: None,
                tool_set: Some(crate::tool_actions::ToolSet::Claude),
            };
            let settled = turn.approval(&req, Some(Duration::from_secs(2)), true);
            assert_eq!(
                settled,
                crate::approvals::Disposition::Run,
                "{kind} at {dial}: {} {}",
                req.tool_name,
                req.input
            );
        }
    }
}
