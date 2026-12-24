//! gridcalc v0.1.54 (`task-gridcalc-sort`, 2026-12-07): the Orchestrator's own refusals and the
//! asks it never saw (#660; the nineteen cards #625 put back within the dial are in
//! [`super::gridcalc_v0154_tests`]).
//!
//! - Five plain reads and confirmed test runs (`fs.read` 1, `git.read` 1, `test.run` 30) were
//!   held as `git_outside_run`, triaged by the Orchestrator's model, and refused: each named
//!   the run's base commit (`git diff --quiet <base>`, `git show <base>:<file>`) or a
//!   checkpoint commit the run made (`git diff <c1> <c2>`). The base is one of the run's
//!   revisions, but `--quiet` was not one of the display options #315's check knew; the
//!   checkpoints are history of `HEAD`, which `git log` already reads, but not revisions.
//!   Each now runs by rule, with no model and no person.
//! - A read-only step's ask above the dial only for parts the rules could not read went
//!   straight to the person as `above_dial`: its guard is the step's `out_of_scope`, not
//!   `exceeds_dial`. It now goes to the Orchestrator's model as `unclear`, which maps it.
//! - Layer 3 kept the model's allow of a program the command map does not know for the
//!   project by its shape. Since #1100 such a program is the person's, never the model's, and
//!   the person's answer is kept for the command as written (`local_run_tests`); the shell
//!   suite that was here went with it.
//!
//! The store keeps no tool input, only its shape and a redacted command, so the commands
//! below rebuild each recorded shape (programs, options, argument kinds) in a fixture checkout
//! with the same history: a base commit and two checkpoints after it.
use super::judged_tests::FakeJudge;
use super::*;
use std::process::Command;
use tamma_decide::approval_memory::ApprovalMemory;

/// A run whose checkout is a git repository: the base commit, then two checkpoints the run
/// made. The base is the run's revision, as the daemon sets it (`run_revisions`).
struct GitRun {
    run: Run,
    base: String,
    checkpoints: [String; 2],
    /// Whether the steps get the run's temporary folder (they do, as the daemon's do).
    with_scratch: std::cell::Cell<bool>,
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

impl GitRun {
    fn new() -> Self {
        let run = Run::new();
        let root = run.root_path();
        for (name, body) in [
            ("src/ops.js", "export {}\n"),
            ("src/engine.js", "export {}\n"),
            ("SPEC.md", "npm run calc\n"),
            ("README.md", "gridcalc\n"),
            (".run-output/test.txt", "ok\n"),
        ] {
            std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            std::fs::write(root.join(name), body).unwrap();
        }
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let base = git(&root, &["rev-parse", "HEAD"]);
        let mut checkpoints = Vec::new();
        for i in 0..2 {
            std::fs::write(root.join("test/smoke.test.js"), format!("// {i}\n")).unwrap();
            git(&root, &["commit", "-q", "-am", &format!("checkpoint {i}")]);
            checkpoints.push(git(&root, &["rev-parse", "HEAD"]));
        }
        Self {
            run,
            base,
            checkpoints: checkpoints.try_into().unwrap(),
            with_scratch: std::cell::Cell::new(true),
        }
    }

    /// A live turn for `stage`, with the project's confirmed test and lint commands, the
    /// run's revisions and `memory`.
    fn step(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        memory: ApprovalMemory,
    ) -> (Arc<LiveTurn>, TurnExecutionContext) {
        let run = &self.run;
        let mut spec = serde_json::from_value::<TurnStartSpec>(json!({
            "workflow_id": workflow, "project_id": "proj", "input": "step",
        }))
        .unwrap()
        .turn_spec();
        spec.role = Some("implementer".into());
        spec.stage_id = Some("implement".into());
        spec.phase = Some(stage.into());
        spec.cwd = Some(run.root.path().to_path_buf());
        spec.approval_policy = crate::approvals::ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            scratch_dir: self
                .with_scratch
                .get()
                .then(|| run.scratch.path().to_path_buf()),
            commands: vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            revisions: vec![self.base.clone()],
            memory,
            ..Default::default()
        };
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

    /// Asks `req` in a fresh step; an ask that reaches the person is denied once carded.
    /// Returns the decision, whether a card went up, and the audits it recorded.
    fn ask(
        &self,
        workflow: &str,
        stage: &str,
        edits: bool,
        memory: ApprovalMemory,
        req: &ApprovalRequest,
    ) -> (ApprovalDecision, bool, Vec<Value>) {
        let (turn, exec) = self.step(workflow, stage, edits, memory);
        let before = self.run.audits().len();
        let mut carded_once = false;
        let decision = std::thread::scope(|s| {
            let asked = s.spawn(|| exec.decide(req));
            while !asked.is_finished() {
                if carded(&turn, &req.request_id) {
                    carded_once = true;
                    let _ = self.run.registry.respond(
                        &turn.turn_id,
                        &req.request_id,
                        ApprovalChoice::Deny,
                        Some("the person said no"),
                        "desktop",
                    );
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            asked.join().unwrap()
        });
        let carded_once = carded_once || carded(&turn, &req.request_id);
        (decision, carded_once, self.run.audits()[before..].to_vec())
    }
}

/// A judge that, were it called, would hold the ask for a minute.
fn never_called(run: &Run) -> (Arc<FakeJudge>, std::sync::mpsc::Sender<()>) {
    let (judge, release) =
        FakeJudge::held(r#"{"decision":"deny","guidance":"Diff against HEAD instead."}"#);
    run.judged_by(judge.clone(), Duration::from_secs(60));
    (judge, release)
}

/// The five commands the Orchestrator's model refused, rebuilt from their recorded shapes:
/// (seq, phase, whether the step may edit, command).
fn refused_by_the_model(g: &GitRun) -> Vec<(u32, &'static str, bool, String)> {
    let base = &g.base;
    let [c1, c2] = &g.checkpoints;
    vec![
        // verify-change, `fs.read` 1: `node --check …×3 && echo ; grep -n … | head ;
        // git diff --quiet <base> -- <file> && echo`.
        (
            3290,
            "verify-change",
            false,
            format!(
                "node --check src/cli.js && node --check src/ops.js && node --check \
                 src/engine.js && echo 'syntax ok'; grep -n console src/cli.js | head; \
                 git diff --quiet {base} -- package.json && echo 'package.json unchanged'"
            ),
        ),
        // refactor, `test.run` 30: three test files after `--`.
        (
            4678,
            "refactor",
            true,
            format!(
                "npm run test 2>&1 | grep -E 'pass|fail' | head -40; npm run lint 2>&1 | \
                 tail -3; git diff --quiet {base} -- test/smoke.test.js src/ops.js \
                 src/engine.js; git status --short 2>/dev/null"
            ),
        ),
        // refactor, `test.run` 30.
        (
            9406,
            "refactor",
            true,
            format!(
                "npm run test 2>&1 | tail -9; npm run lint 2>&1 | tail -4; echo '---'; \
                 git diff --quiet {base} -- test/smoke.test.js; git status --short"
            ),
        ),
        // collect-telemetry, `git.read` 1: two checkpoints the run made, neither a revision.
        (
            16790,
            "collect-telemetry",
            true,
            format!(
                "git diff --no-ext-diff --no-textconv {c1} {c2} -- test/smoke.test.js 2>&1 | \
                 grep -v '^index' | grep -E '^[-+]' | cut -c1-200"
            ),
        ),
        // debug-rootcause, `git.read` 1: the base's files by `git show <base>:<file>`, and
        // the base against a checkpoint with `--stat` after the commits.
        (
            18504,
            "debug-rootcause",
            true,
            format!(
                "cd .; git diff --no-ext-diff --no-textconv {base} -- src/cli.js | grep -c x; \
                 git show {base}:SPEC.md | grep -n calc; git show {base}:README.md | grep -n \
                 grid; git show {base}:src/cli.js | grep -n export; echo '---'; git diff \
                 --no-ext-diff --no-textconv {base} {c2} --stat | tail -3; echo '---'; git diff \
                 --no-ext-diff --no-textconv {c1} {c2} --stat | tail -3; ls .run-output | \
                 head -40"
            ),
        ),
    ]
}

#[test]
fn the_five_reads_the_orchestrators_model_refused_now_run_by_rule() {
    let g = GitRun::new();
    let (judge, _release) = never_called(&g.run);
    for (seq, phase, edits, command) in refused_by_the_model(&g) {
        let req = bash(&format!("seq-{seq}"), &command);
        let started = Instant::now();
        let (decision, carded, audits) = g.ask(
            &format!("wf-{seq}"),
            phase,
            edits,
            ApprovalMemory::default(),
            &req,
        );
        assert_eq!(
            decision,
            ApprovalDecision::AllowOnce,
            "seq {seq}: {command}\n{audits:#?}"
        );
        assert!(!carded, "seq {seq}: {audits:#?}");
        // No guard, no triage: nothing for the Orchestrator's model to refuse.
        assert!(
            audits.iter().all(|a| a.get("routing").is_none()),
            "seq {seq}: {audits:#?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "seq {seq}");
    }
    assert_eq!(judge.calls(), 0);
}

/// The read rules still hold what reaches past the run: a commit off `HEAD`'s history, an
/// option that writes a file, a short id a branch shadows.
#[test]
fn git_reads_past_the_run_are_still_held() {
    let g = GitRun::new();
    let root = g.run.root_path();
    // A commit on another branch: not the run's, not in `HEAD`'s history.
    git(&root, &["checkout", "-q", "-b", "other"]);
    std::fs::write(root.join("src/ops.js"), "export const x = 1;\n").unwrap();
    git(&root, &["commit", "-q", "-am", "elsewhere"]);
    let foreign = git(&root, &["rev-parse", "HEAD"]);
    git(&root, &["checkout", "-q", "main"]);
    let base = &g.base;
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        revisions: vec![base.clone()],
        ..Default::default()
    };
    let reason = |command: &str| {
        let classified = policy.classify("", "", Some(&root), &bash("r", command));
        classified.reason
    };
    for command in [
        format!("git diff --quiet {foreign} -- src/ops.js"),
        format!("git show {foreign}:src/ops.js"),
        format!("git log -1 {foreign}"),
        format!("git diff {base}..{foreign}"),
        // `--output` writes a file; `--ext-diff` starts a program.
        format!("git diff --output=out.txt {base}"),
        format!("git diff --ext-diff {base}"),
    ] {
        assert_eq!(
            reason(&command),
            Some(crate::approvals::AskReason::GitOutsideRun),
            "{command}"
        );
    }
    // A short id that a branch of that name shadows resolves to the branch, off `HEAD`'s
    // history: git is asked, so it is held.
    let short = &foreign[..7];
    git(&root, &["branch", &base[..7], &foreign]);
    assert_eq!(
        reason(&format!("git log -1 {}", &base[..7])),
        Some(crate::approvals::AskReason::GitOutsideRun),
        "{short}"
    );
    // The run's own history reads, by full or short id.
    for command in [
        format!("git log -1 --format=%h {}", g.checkpoints[0]),
        format!(
            "git diff --exit-code {} -- src/cli.js",
            &g.checkpoints[0][..10]
        ),
        format!("git show --no-patch {}", g.checkpoints[1]),
    ] {
        assert_eq!(reason(&command), None, "{command}");
    }
}

/// gridcalc seq 8298 and the verify-change asks like it (`node` · `cat` · `head` ·
/// `<script>` write-then-read): a read-only step's call above the dial only because it reads
/// back what it wrote to the run's temporary folder. Its guard is the step's `out_of_scope`, so
/// it went to the person as `above_dial`; it now goes to the Orchestrator's model. Since #625
/// maps `node <file>` as a local run, the seq-8298 line itself is answered by the
/// `read_only_step` rule; a line the rules still cannot read in its place (a known program
/// behind `nohup`) goes to the model.
#[test]
fn a_read_only_steps_unread_ask_goes_to_the_judge_first() {
    let g = GitRun::new();
    {
        // Unquoted below, so written with `/`: bash reads a `\` there as an escape.
        let out = g.run.scratch_path().join("n.txt");
        let out = &out.to_str().unwrap().replace('\\', "/");
        let req = bash(
            "seq-8298-node",
            &format!("node src/cli.js > {out}; cat {out} | head"),
        );
        let (decision, carded, audits) = g.ask(
            "wf-8298-node",
            "verify-change",
            false,
            ApprovalMemory::default(),
            &req,
        );
        let a = audits.last().unwrap();
        // Only the macOS and Linux sandboxes lift the write-then-read floor (the matcher's
        // `s1_confined_by_sandbox`). Elsewhere the line is still unclear, and with no judge
        // attached the person answers it.
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert_eq!(a["routing"]["rule"], "read_only_step", "{a:#}");
            assert_eq!(decision, ApprovalDecision::AllowOnce, "{a:#}");
            assert!(!carded, "{a:#}");
        } else {
            assert_eq!(a["routing"]["rule"], "unclear", "{a:#}");
            assert_eq!(a["routing"]["to"], "person", "{a:#}");
            assert_ne!(decision, ApprovalDecision::AllowOnce, "{a:#}");
        }
    }
    let out = g.run.scratch_path().join("o.txt");
    let out = &out.to_str().unwrap().replace('\\', "/");
    let list = format!(
        r#"{{"parts":[{{"part":1,"actions":[{{"action":"fs.read","paths":["src/cli.js","{out}"]}}]}}]}}"#
    );
    let judge = FakeJudge::new(&list);
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let req = bash(
        "seq-8298",
        &format!("nohup cat src/cli.js > {out}; cat {out} | head"),
    );
    let (decision, carded, audits) = g.ask(
        "wf-8298",
        "verify-change",
        false,
        ApprovalMemory::default(),
        &req,
    );
    let a = audits.last().unwrap();
    assert_eq!(judge.calls(), 1, "{a:#}");
    assert_eq!(a["routing"]["rule"], "unclear", "{a:#}");
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a:#}");
    assert!(!carded, "{a:#}");
    assert_eq!(a["decider"], "llm_judged", "{a:#}");
}

/// The step's guard does not pass a project write to the judge: a read-only step writing a
/// project file and then reading it is still the person's (or refused by rule), never mapped.
#[test]
fn a_read_only_steps_project_write_is_not_judged() {
    let g = GitRun::new();
    let (judge, _release) = never_called(&g.run);
    let req = bash(
        "ro-write",
        "npm run test > out.txt 2>&1; echo done; grep x out.txt",
    );
    let (decision, _, audits) = g.ask(
        "wf-ro-write",
        "verify-change",
        false,
        ApprovalMemory::default(),
        &req,
    );
    assert!(!decision.is_allow(), "{audits:#?}");
    assert_eq!(judge.calls(), 0, "{audits:#?}");
}

/// A read-only step's line that writes the checkout by a part the rules read never reaches the
/// judge, whatever else in it is unread: beside an opaque part, and with no temporary folder
/// (where the checkout write is not classed against one).
#[test]
fn a_read_only_steps_checkout_write_never_reaches_the_judge() {
    let g = GitRun::new();
    let ops = g.run.root_path().join("src/ops.js");
    let before = std::fs::read_to_string(&ops).unwrap();
    let (judge, _release) = never_called(&g.run);
    let cases = [
        (true, "echo hacked > src/ops.js; eval 'true'"),
        (false, "node src/cli.js > src/ops.js; cat src/ops.js"),
        (
            false,
            "npm run test > out.txt 2>&1; echo done; grep x out.txt",
        ),
        (false, "echo hacked > src/ops.js; eval 'true'"),
    ];
    for (i, (scratch, command)) in cases.into_iter().enumerate() {
        g.with_scratch.set(scratch);
        let req = bash(&format!("ro-cw-{i}"), command);
        let (decision, _, audits) = g.ask(
            &format!("wf-ro-cw-{i}"),
            "verify-change",
            false,
            ApprovalMemory::default(),
            &req,
        );
        assert!(!decision.is_allow(), "{command}: {audits:#?}");
        assert_eq!(judge.calls(), 0, "{command}: {audits:#?}");
        // The person, or the Orchestrator's refusal by rule: never mapped, never allowed.
        assert!(
            audits.iter().all(|a| a["routing"]["rule"] != "unclear"
                && (a["routing"]["to"] != "orchestrator" || a["outcome"] == "refuse")),
            "{command}: {audits:#?}"
        );
    }
    g.with_scratch.set(true);
    assert_eq!(std::fs::read_to_string(&ops).unwrap(), before);
}
