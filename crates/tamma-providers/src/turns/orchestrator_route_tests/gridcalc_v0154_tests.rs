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

#[allow(dead_code)]
mod more {
    include!("../../../../tamma-decide/tests/fixtures/gridcalc_v0154/asks_more.rs");
}

/// The recorded asks name fixed ports (3917, 3177, 3187): deciding one binds the port for a
/// moment to see that nothing listens there, so two replays at once would see each other.
static FIXED_PORTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    /// Each checkpoint's short id in the recorded run, and its short id here.
    checkpoints: Vec<(String, String)>,
    scratch: PathBuf,
    base: String,
}

/// The short ids of Tamma's checkpoint commits the recorded run printed (asks 50-56).
const CHECKPOINTS: [&str; 9] = [
    "3ec37c4", "12c068e", "1da10cf", "8db705e", "57d3279", "1b7b6ad", "c28b5cd", "bff6bff",
    "42a6362",
];

impl Gridcalc {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = tamma_core::paths::canonicalize(home.path()).unwrap();
        let project = root.join("project");
        for d in ["src", "test", "scripts", "public"] {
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
            "SPEC.md",
            "README.md",
            "public/index.html",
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
        // Tamma's copies of the run's check output, untracked in the worktree (asks 46-48, 55).
        std::fs::create_dir_all(worktree.join(".run-output")).unwrap();
        for step in ["green-s4", "verify-s7"] {
            std::fs::write(
                worktree.join(format!(
                    ".run-output/cod-01a251fa-8e6b-76ed-95ae-db20a7ee83e9-{step}-test-output.txt"
                )),
                "ℹ tests 9\n",
            )
            .unwrap();
        }
        // The test file the run's debug step added, untracked (asks 55, 56).
        std::fs::write(worktree.join("test/debug-exact-strings.test.js"), "x\n").unwrap();
        // Tamma's checkpoint commits, which asks 50-56 name by the short ids the run printed:
        // commits of the same repository pinned where Tamma pins them (`refs/tamma/cp/<id>/
        // <label>`), on no branch.
        let mut parent = base.clone();
        let checkpoints = CHECKPOINTS
            .iter()
            .map(|recorded| {
                let id = git(
                    &project,
                    &["commit-tree", "HEAD^{tree}", "-p", &parent, "-m", recorded],
                )
                .trim()
                .to_owned();
                git(
                    &project,
                    &[
                        "update-ref",
                        &format!("refs/tamma/cp/{recorded}/after"),
                        &id,
                    ],
                );
                parent = id.clone();
                ((*recorded).to_owned(), id[..7].to_owned())
            })
            .collect();
        Self {
            _home: home,
            project,
            worktree,
            scratch,
            base,
            checkpoints,
        }
    }

    fn line(&self, ask: &str) -> String {
        let mut line = ask
            // Spelled with `/`: the asks hold it unquoted, where bash reads a `\` as an escape.
            .replace("{WT}", &self.worktree.to_string_lossy().replace('\\', "/"))
            .replace("{BASE}", &self.base)
            .replace("{SHORT}", &self.base[..7]);
        for (recorded, here) in &self.checkpoints {
            line = line.replace(recorded.as_str(), here);
        }
        line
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
                // Long enough for a loaded test machine: a card that reaches the person is
                // denied at once below, so this only bounds the rules' own time.
                Duration::from_secs(60),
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
    let _ports = FIXED_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let g = Gridcalc::new();
    // An unread program after the listing: unclear to the rules, shown the model.
    let line = "wc -l $(git ls-files); frobnicate package.json";
    let mapped = |paths: &str| judged(&g.worktree, &g.policy(false), line, paths);
    assert_eq!(
        mapped(r#""package.json","$(git ls-files)""#),
        JudgeOutcome::Allowed
    );
    // The same listing named under another spelling is still left unbounded.
    for paths in [
        r#""package.json","git ls-files""#,
        r#""package.json","$(ls)""#,
    ] {
        assert_eq!(mapped(paths), JudgeOutcome::Unmapped, "{paths}");
    }
}

/// The listing is read from the index before the line runs: after a part that may change git,
/// files or programs (an unread program included) it is no longer known, and the model's
/// `$(git ls-files)` is left unbounded (PR #625 review, blocking 4).
#[test]
fn a_listing_after_a_change_is_not_the_index_read_before_it() {
    let g = Gridcalc::new();
    for line in [
        "git add -A && frobnicate package.json; wc -l $(git ls-files)",
        "git switch -q gridcalc-other 2>/dev/null; frobnicate package.json; cat $(git ls-files)",
        "frobnicate package.json; wc -l $(git ls-files)",
        "for i in 1 2; do wc -l $(git ls-files); frobnicate package.json; done",
        "alias git=frobnicate; frobnicate package.json; wc -l $(git ls-files)",
        "touch src/new.js; frobnicate package.json; wc -l $(git ls-files)",
    ] {
        let got = judged(
            &g.worktree,
            &g.policy(false),
            line,
            r#""package.json","$(git ls-files)""#,
        );
        assert_eq!(got, JudgeOutcome::Unmapped, "{line}");
    }
}

/// A project with more tracked files than one action may name (64) still has its listing
/// mapped: the engine's own files do not count toward the model's limit.
#[test]
fn a_listing_of_more_than_64_tracked_files_is_mapped() {
    let home = tempfile::tempdir().unwrap();
    let project = tamma_core::paths::canonicalize(home.path())
        .unwrap()
        .join("p");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("package.json"), "{}").unwrap();
    for n in 0..150 {
        std::fs::write(project.join(format!("src/m{n}.js")), "x\n").unwrap();
    }
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "base"]);
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        project_root: Some(project.clone()),
        read_roots: vec![project.clone()],
        workflow_step: true,
        ..Default::default()
    };
    let got = judged(
        &project,
        &policy,
        "wc -l $(git ls-files); frobnicate package.json",
        r#""package.json","$(git ls-files)""#,
    );
    assert_eq!(got, JudgeOutcome::Allowed);
}

/// The judge's mapping of a `fs.read` of `paths` for each unread part of `line` (as many parts
/// as the call shows the model). A call the engine never shows the model (a word it cannot
/// place) is [`JudgeOutcome::Unmapped`] too: no model answer clears it.
fn judged(
    root: &Path,
    policy: &crate::approvals::ReadPolicy,
    line: &str,
    paths: &str,
) -> JudgeOutcome {
    use crate::orchestrator_judge::map_reply;
    use tamma_decide::orchestrator::judge::cannot_place;
    let req = bash("ask-1", line);
    let (_, rules) = policy.decide_with_audit("p", "r", Some(root), &req);
    let ask = crate::orchestrator_route::Ask::from_rules(
        policy,
        Some(root),
        &req,
        &rules,
        AskedBy::default(),
    );
    if ask.with_shared(cannot_place) {
        return JudgeOutcome::Unmapped;
    }
    let mut last = None;
    for n in 1..=4 {
        let parts = (1..=n)
            .map(|p| {
                format!(r#"{{"part":{p},"actions":[{{"action":"fs.read","paths":[{paths}]}}]}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        let mapped = map_reply(&ask, &format!(r#"{{"parts":[{parts}]}}"#));
        let more = mapped
            .reason
            .as_deref()
            .is_some_and(|r| r.ends_with("is not mapped"));
        last = Some(mapped);
        if !more {
            break;
        }
    }
    let mapped = last.unwrap();
    eprintln!("{line} / {paths}: {:?} {:?}", mapped.outcome, mapped.reason);
    mapped.outcome
}

use tamma_decide::decision::JudgeOutcome;

/// PR #625 review, blocking 1 and 3: in a read-only step a line that writes a project file is
/// never the Orchestrator's own answer (a local run or a scratch write), whether it writes with
/// `perl -0pi` or through a request's output file, and a request that may change what it
/// reaches is not either; with or without a temp folder.
#[test]
fn a_read_only_step_never_answers_a_project_write_by_perl_or_a_request() {
    use tamma_decide::decision::OrchestratorAnswer;
    let g = Gridcalc::new();
    let with_scratch = g.policy(false);
    let no_scratch = crate::approvals::ReadPolicy {
        scratch_dir: None,
        ..g.policy(false)
    };
    for policy in [&with_scratch, &no_scratch] {
        for line in [
            "perl -0pi -e 's/a/b/' src/app.js",
            "perl -0777 -pi -e 's/a/b/' src/app.js",
            "perl -0pie 's/a/b/' src/app.js",
            "perl -0pi123 -e 's/a/b/' src/app.js",
            "PORT=4791 node src/server.js & curl -s -o src/index.js http://127.0.0.1:4791/",
            "PORT=4791 node src/server.js & curl -so src/index.js http://127.0.0.1:4791/",
            "PORT=4791 node src/server.js & curl -s -O http://127.0.0.1:4791/index.js",
            "PORT=4791 node src/server.js & curl -s -D src/h.txt http://127.0.0.1:4791/",
            "PORT=4791 node src/server.js & curl -s -X POST http://127.0.0.1:4791/api",
            "PORT=4791 node src/server.js & curl -s -XDELETE http://127.0.0.1:4791/api/1",
            "PORT=4791 node src/server.js & curl -s -d x=1 http://127.0.0.1:4791/api",
            "PORT=4791 node src/server.js & curl -s --request=PUT http://127.0.0.1:4791/api",
            "PORT=4791 node src/server.js & wget -q http://127.0.0.1:4791/index.js",
            "PORT=4791 node src/server.js & wget -q -O src/index.js http://127.0.0.1:4791/",
            "PORT=4791 node src/server.js & wget -q --post-data=x http://127.0.0.1:4791/",
        ] {
            let req = bash("ro", &g.line(line));
            let answer = policy.read_only_step_answer(Some(&g.worktree), &req);
            assert!(
                matches!(answer, None | Some(OrchestratorAnswer::ProjectWrite)),
                "scratch={:?} {line}: {answer:?}",
                policy.scratch_dir
            );
            assert!(
                !policy.allows(Some(&g.worktree), &req),
                "scratch={:?} {line}",
                policy.scratch_dir
            );
        }
    }
    // The gridcalc shapes, a read of the line's own server into scratch or nowhere, stay the
    // Orchestrator's own answer. Only the macOS and Linux sandboxes lift the write-then-read
    // floor (the matcher's `s1_confined_by_sandbox`): elsewhere the floor holds the line, and it
    // is not the Orchestrator's to answer by rule.
    let lifted = cfg!(any(target_os = "macos", target_os = "linux"));
    for line in [
        "PORT=4791 node src/server.js > \"$TMPDIR/s.log\" 2>&1 & curl -s -o \"$TMPDIR/i.html\" http://127.0.0.1:4791/",
        "PORT=4791 node src/server.js > \"$TMPDIR/s.log\" 2>&1 & curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:4791/",
    ] {
        let req = bash("ro", &g.line(line));
        let answer = with_scratch.read_only_step_answer(Some(&g.worktree), &req);
        if !lifted {
            assert_eq!(answer, None, "{line}");
            continue;
        }
        assert!(
            matches!(
                answer,
                Some(OrchestratorAnswer::LocalRun | OrchestratorAnswer::ScratchWrite)
            ),
            "{line}: {answer:?}"
        );
    }
}

/// Asks 20-69 of the full run: (number, recorded step, whether it may edit, the command).
fn recorded_more() -> Vec<(u8, &'static str, bool, &'static str)> {
    vec![
        (20, "verify-change", false, more::ASK20),
        (21, "verify-change", false, more::ASK21),
        (22, "write-tests", true, more::ASK22),
        (23, "verify-change", false, more::ASK23),
        (24, "verify-change", false, more::ASK24),
        (25, "verify-change", false, more::ASK25),
        (26, "review-diff", false, more::ASK26),
        (27, "write-tests", true, more::ASK27),
        (28, "verify-change", false, more::ASK28),
        (29, "verify-change", false, more::ASK29),
        (30, "verify-change", false, more::ASK30),
        (31, "verify-change", false, more::ASK31),
        (32, "plan-implementation", false, more::ASK32),
        (33, "write-tests", true, more::ASK33),
        (34, "verify-change", false, more::ASK34),
        (35, "verify-change", false, more::ASK35),
        (36, "verify-change", false, more::ASK36),
        (37, "verify-change", false, more::ASK37),
        (38, "verify-change", false, more::ASK38),
        (39, "verify-change", false, more::ASK39),
        (40, "verify-change", false, more::ASK40),
        (41, "verify-change", false, more::ASK41),
        (42, "plan-implementation", false, more::ASK42),
        (43, "write-tests", true, more::ASK43),
        (44, "implement-feature", true, more::ASK44),
        (45, "implement-feature", true, more::ASK45),
        (46, "collect-telemetry", false, more::ASK46),
        (47, "collect-telemetry", true, more::ASK47),
        (48, "collect-telemetry", true, more::ASK48),
        (49, "collect-telemetry", false, more::ASK49),
        (50, "collect-telemetry", true, more::ASK50),
        (51, "collect-telemetry", true, more::ASK51),
        (52, "collect-telemetry", true, more::ASK52),
        (53, "collect-telemetry", true, more::ASK53),
        (54, "collect-telemetry", true, more::ASK54),
        (55, "collect-telemetry", true, more::ASK55),
        (56, "collect-telemetry", true, more::ASK56),
        (57, "write-regression-test", true, more::ASK57),
        (58, "write-regression-test", true, more::ASK58),
        (59, "write-regression-test", true, more::ASK59),
        (60, "debug-rootcause", false, more::ASK60),
        (61, "debug", true, more::ASK61),
        (62, "debug", true, more::ASK62),
        (63, "plan-review", false, more::ASK63),
        (64, "implement-feature", true, more::ASK64),
        (65, "implement-feature", true, more::ASK65),
        (66, "implement-feature", true, more::ASK66),
        (67, "verify-change", false, more::ASK67),
        (68, "verify-change", false, more::ASK68),
        (69, "verify-change", false, more::ASK69),
    ]
}

/// Where each of asks 20-69 goes now. Every other ask runs with no card and no model call.
///
/// - The person, by design: ask 38 starts with `cd "$OLDPWD"`, a folder the agent's previous
///   command left and this one cannot know, then runs `node` on code it imports from there.
///
/// Fixed here (owner's rules: reads are level 0 and never asked; running and testing the app
/// never asks): ask 25 requests `localhost:3187` where nothing listens (refused, it reaches
/// nothing); asks 50-56 and 62 read checkpoint commits of the project's own repository by
/// short id (`git ls-tree`, `git show <c>:<path>`, `$(git rev-parse <c>)`, `git grep -c` at a
/// revision); ask 57 lists git settings, which runs where they hold no credential. This
/// machine's own settings (`~/.gitconfig`, the system file) are in what it lists: where one
/// holds a credential, ask 57 still reaches the person, as it must.
const PERSON: [u8; 1] = [38];

/// Whether `git config --list` in `dir` shows a credential, as the live turn reads it.
fn settings_hold_a_credential(dir: &Path) -> bool {
    let out = std::process::Command::new("git")
        .args(["config", "--list", "--includes", "-z"])
        .current_dir(dir)
        .output()
        .unwrap();
    !out.status.success() || tamma_decide::matrix::git_config_holds_secret(&out.stdout)
}
const ORCHESTRATOR: [u8; 0] = [];

#[test]
fn asks_20_to_69_reach_the_person_only_where_they_must() {
    let _ports = FIXED_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Asks 21, 24, 30, 31, 37, 41 and 69 stop their server with `kill`, which only the macOS
    // sandbox confines.
    if !cfg!(target_os = "macos") {
        return;
    }
    let g = Gridcalc::new();
    let mut bad = Vec::new();
    for (n, stage, edits, command) in recorded_more() {
        let run = Run::new();
        let judge = FakeJudge::new(DENY);
        run.judged_by(judge.clone(), Duration::from_secs(60));
        let req = bash(&format!("ask-{n}"), &g.line(command));
        let (decision, carded, audit) = ask(&run, &g, &format!("wf-{n}"), stage, edits, &req);
        let got = match (carded, judge.calls() != 0, &decision) {
            (true, _, _) => "person",
            (false, true, _) => "orchestrator",
            (false, false, ApprovalDecision::AllowOnce) => "runs",
            _ => "denied",
        };
        let want = if PERSON.contains(&n) || (n == 57 && settings_hold_a_credential(&g.worktree)) {
            "person"
        } else if ORCHESTRATOR.contains(&n) {
            "orchestrator"
        } else {
            "runs"
        };
        if got != want {
            bad.push(format!(
                "ask {n} ({stage}): {got}, want {want}: {decision:?} {audit:?}"
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
