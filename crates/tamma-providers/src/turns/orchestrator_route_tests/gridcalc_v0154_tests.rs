//! The nineteen approval cards of benchmark run v0.1.54 `gridcalc-sort` (dial 75), asked again
//! of a live turn in the step each was recorded in.
//!
//! In v0.1.54 each reached a person: 57 "Allow once" clicks over 19 cards. None went to the
//! Orchestrator first (#612): seventeen were above the dial or always-ask (the person, by rule:
//! `above_dial`, `always_ask`), and the one the judge saw (ask 1) it escalated, because the model
//! listed `$(git ls-files)` where the engine wanted a project glob. #612's triage answers only an
//! ask below the dial, and the read-only step's answer needs the level within the dial too. The
//! fixes put each back within the dial (the rules run it) or, in a read-only step, into the
//! Orchestrator's own answer (`read_only_step`): no card, no model call.
//!
//! The step's sandbox is verified (`arm_for_tests`), as the benchmark's macOS Seatbelt was.
use super::judged_tests::FakeJudge;
use super::*;

#[allow(dead_code)]
mod asks {
    include!("../../../../tamma-decide/tests/fixtures/gridcalc_v0154/asks.rs");
}

/// The judge's answer, were it asked: no ask below should reach it.
const DENY: &str = r#"{"decision":"deny","guidance":"no"}"#;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The benchmark's project: a node app in git (tracking a `.gitignore`), the run's worktree of
/// it, and the run's scratch folder.
struct Gridcalc {
    _home: tempfile::TempDir,
    project: PathBuf,
    worktree: PathBuf,
    scratch: PathBuf,
    base: String,
}

impl Gridcalc {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(home.path()).unwrap();
        let project = root.join("project");
        for d in ["src", "test", "scripts"] {
            std::fs::create_dir_all(project.join(d)).unwrap();
        }
        std::fs::write(
            project.join("package.json"),
            r#"{"type":"module","scripts":{"start":"node src/server.js","test":"node --test","lint":"node scripts/lint.mjs","calc":"node src/cli.js"}}"#,
        )
        .unwrap();
        for f in [
            ".gitignore",
            "src/ops.js",
            "src/engine.js",
            "src/server.js",
            "src/cli.js",
            "src/app.js",
            "src/static-server.js",
            "scripts/lint.mjs",
            "test/sort.test.js",
            "test/ops.test.js",
            "test/cli.test.js",
            "test/exact-strings.test.js",
        ] {
            std::fs::write(project.join(f), "x\n").unwrap();
        }
        git(&project, &["init", "-q", "-b", "main"]);
        git(&project, &["add", "-A"]);
        git(&project, &["commit", "-qm", "base"]);
        let base = git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
        let worktree = root.join("worktrees/wf-01a25197");
        let scratch = root.join("scratch/01a25197");
        std::fs::create_dir_all(&scratch).unwrap();
        let wt = worktree.to_string_lossy().into_owned();
        git(&project, &["worktree", "add", "-q", "-b", "gridcalc", &wt]);
        Self {
            _home: home,
            project,
            worktree,
            scratch,
            base,
        }
    }

    fn line(&self, ask: &str) -> String {
        ask.replace("{WT}", &self.worktree.to_string_lossy())
            .replace("{BASE}", &self.base)
    }

    /// The step's policy, as a coding step's turn gets it.
    fn policy(&self, edits: bool) -> crate::approvals::ReadPolicy {
        crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            commands: vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            project_root: Some(self.project.clone()),
            read_roots: vec![self.project.clone()],
            revisions: vec![self.base.clone()],
            sandbox_verified: true,
            declared_checks: true,
            workflow_step: true,
            ..Default::default()
        }
    }

    /// A live turn for the recorded step, in the worktree, its sandbox verified.
    fn step(
        &self,
        run: &Run,
        workflow: &str,
        stage: &str,
        edits: bool,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("tester".into());
        spec.stage_id = Some(stage.into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(self.worktree.clone());
        spec.approval_policy = self.policy(edits);
        let (turn, exec) = run
            .registry
            .register(
                run.engine.clone(),
                &spec,
                Some(&format!("{workflow}:{stage}")),
                true,
                Duration::from_secs(2),
                None,
                None,
            )
            .unwrap();
        turn.sandbox.arm_for_tests();
        (turn, exec)
    }
}

/// The nineteen asks: (number, recorded step, whether it may edit, the command).
fn recorded() -> [(u8, &'static str, bool, &'static str); 19] {
    [
        (1, "research-context", false, asks::ASK1),
        (2, "write-tests", true, asks::ASK2),
        (3, "write-tests", true, asks::ASK3),
        (4, "write-tests", true, asks::ASK4),
        (5, "write-tests", true, asks::ASK5),
        (6, "write-tests", true, asks::ASK6),
        (7, "implement-feature", true, asks::ASK7),
        (8, "verify-change", false, asks::ASK8),
        (9, "verify-change", false, asks::ASK9),
        (10, "verify-change", false, asks::ASK10),
        (11, "verify-change", false, asks::ASK11),
        (12, "verify-change", false, asks::ASK12),
        (13, "write-tests", true, asks::ASK13),
        (14, "write-tests", true, asks::ASK14),
        (15, "write-tests", true, asks::ASK15),
        (16, "verify-change", false, asks::ASK16),
        (17, "verify-change", false, asks::ASK17),
        (18, "verify-change", false, asks::ASK18),
        (19, "write-tests", true, asks::ASK19),
    ]
}

/// Asks `req` of a fresh turn; a card that reaches the person is denied at once. Returns the
/// decision, whether a card went up, and the ask's audit when one was written.
fn ask(
    run: &Run,
    g: &Gridcalc,
    workflow: &str,
    stage: &str,
    edits: bool,
    req: &ApprovalRequest,
) -> (ApprovalDecision, bool, Option<Value>) {
    let (turn, exec) = g.step(run, workflow, stage, edits);
    let before = run.audits().len();
    let mut asked_person = false;
    let decision = std::thread::scope(|s| {
        let asked = s.spawn(|| exec.decide(req));
        while !asked.is_finished() {
            if carded(&turn, &req.request_id) {
                asked_person = true;
                let _ = run.registry.respond(
                    &turn.turn_id,
                    &req.request_id,
                    ApprovalChoice::Deny,
                    Some("the person said no"),
                    "desktop",
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        asked.join().unwrap()
    });
    asked_person |= carded(&turn, &req.request_id);
    (decision, asked_person, run.audits().get(before).cloned())
}

#[test]
fn none_of_the_nineteen_asks_reaches_the_person() {
    // Asks 12 and 18 stop their server with `kill`, which only the macOS sandbox confines.
    if !cfg!(target_os = "macos") {
        return;
    }
    let g = Gridcalc::new();
    let mut bad = Vec::new();
    for (n, stage, edits, command) in recorded() {
        // A session of its own for each: a turn that asked stays live.
        let run = Run::new();
        let judge = FakeJudge::new(DENY);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let req = bash(&format!("ask-{n}"), &g.line(command));
        let (decision, carded, audit) = ask(&run, &g, &format!("wf-{n}"), stage, edits, &req);
        let routed = audit.as_ref().map(|a| a["routing"]["rule"].clone());
        if decision != ApprovalDecision::AllowOnce || carded {
            bad.push(format!(
                "ask {n} ({stage}): {decision:?} carded={carded} {audit:?}"
            ));
        } else if !edits && audit.is_some() {
            // In a read-only step, an ask the rules hold is the Orchestrator's to answer.
            let a = audit.unwrap();
            if a["decider"] != "orchestrator" || routed != Some(json!("read_only_step")) {
                bad.push(format!(
                    "ask {n}: answered by {} via {routed:?}",
                    a["decider"]
                ));
            }
        }
        if judge.calls() != 0 {
            bad.push(format!("ask {n}: the judge was asked"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Without a verified sandbox the write-then-read floor and the unconfined `kill` still ask
/// the person.
#[test]
fn without_a_sandbox_the_floors_still_ask() {
    let g = Gridcalc::new();
    let mut ran = Vec::new();
    for (n, _, edits, command) in recorded() {
        if ![6, 7, 10, 12, 13, 18].contains(&n) {
            continue;
        }
        let policy = crate::approvals::ReadPolicy {
            sandbox_verified: false,
            ..g.policy(edits)
        };
        let req = bash(&format!("ask-{n}"), &g.line(command));
        let (decision, audit) = policy.decide_with_audit("p", "r", Some(&g.worktree), &req);
        if !decision.escalate || audit.level <= 75 {
            ran.push(format!("ask {n}: {} {}", audit.action_id, audit.level));
        }
    }
    assert!(ran.is_empty(), "ran without a sandbox:\n{}", ran.join("\n"));
}

/// Ask 1's shape, as v0.1.54's judge saw it: the model lists the substitution itself where the
/// files it names go. `$(git ls-files)` can only name the project's tracked files, so it stands
/// for the files it lists; any other spelling still leaves the listing unbounded.
#[test]
fn a_listing_named_as_its_own_substitution_is_every_project_file() {
    use crate::orchestrator_judge::map_reply;
    use tamma_decide::decision::JudgeOutcome;
    use tamma_decide::orchestrator::judge::cannot_place;
    let g = Gridcalc::new();
    let policy = g.policy(false);
    // `cat` of an unread file name beside the listing: unclear to the rules, shown the model.
    let req = bash("ask-1", "frobnicate package.json; wc -l $(git ls-files)");
    let (_, rules) = policy.decide_with_audit("p", "r", Some(&g.worktree), &req);
    let ask = crate::orchestrator_route::Ask::from_rules(
        &policy,
        Some(&g.worktree),
        &req,
        &rules,
        AskedBy::default(),
    );
    assert!(!ask.with_shared(cannot_place), "{rules:?}");
    let reply = |paths: &str| {
        format!(
            r#"{{"parts":[{{"part":1,"actions":[{{"action":"fs.read","paths":[{paths}]}}]}}]}}"#
        )
    };
    let mapped = map_reply(&ask, &reply(r#""package.json","$(git ls-files)""#));
    assert_eq!(mapped.outcome, JudgeOutcome::Allowed, "{mapped:?}");
    // The same listing named under another spelling is still left unbounded.
    for paths in [
        r#""package.json","git ls-files""#,
        r#""package.json","$(ls)""#,
    ] {
        let mapped = map_reply(&ask, &reply(paths));
        assert_eq!(
            mapped.outcome,
            JudgeOutcome::Unmapped,
            "{paths}: {mapped:?}"
        );
    }
}
