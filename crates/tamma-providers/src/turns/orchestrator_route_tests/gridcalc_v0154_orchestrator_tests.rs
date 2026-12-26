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
//! - Layer 3: the model's allow of a program the command map does not know is remembered for
//!   the project by its shape, and the next call of that shape is answered with no model call.
//!
//! The store keeps no tool input, only its shape and a redacted command, so the commands
//! below rebuild each recorded shape (programs, options, argument kinds) in a fixture checkout
//! with the same history: a base commit and two checkpoints after it.
use super::judged_tests::FakeJudge;
use super::*;
use std::process::Command;
use tamma_decide::approval_memory::{ApprovalMemory, ApprovalMemorySource};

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
/// `read_only_step` rule; a program the rules still cannot read in its place goes to the model.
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
        &format!("git annotate -s src/cli.js > {out}; cat {out} | head"),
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

// --- Layer 3: the Orchestrator remembers its model's allow of a shape ------------------------

/// One project's remembered decisions, in memory, counting lookups.
#[derive(Debug, Default)]
pub(super) struct Kept {
    pub(super) rows: Mutex<Vec<(String, MemorySource, MemoryDecision)>>,
}

impl ApprovalMemorySource for Kept {
    fn lookup(&self, key: &str, sources: &[MemorySource]) -> Option<Remembered> {
        let rows = self.rows.lock().unwrap();
        sources.iter().find_map(|s| {
            rows.iter()
                .enumerate()
                .find(|(_, (k, src, _))| k == key && src == s)
                .map(|(i, (_, source, decision))| Remembered {
                    entry_id: format!("am-{i}"),
                    decision: *decision,
                    source: *source,
                })
        })
    }

    fn remember(&self, e: &NewMemory<'_>) -> Option<String> {
        let mut rows = self.rows.lock().unwrap();
        rows.push((e.key.key.clone(), e.source, e.decision));
        Some(format!("am-{}", rows.len() - 1))
    }
}

/// The model's list for `git annotate -s <path>`: a read of the path.
fn reads(path: &str) -> String {
    format!(r#"{{"parts":[{{"part":1,"actions":[{{"action":"git.read","paths":["{path}"]}}]}}]}}"#)
}

#[test]
fn a_judged_unknown_program_is_remembered_and_answered_without_the_model_next_time() {
    let g = GitRun::new();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(&reads(".run-output"));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    // Call 1: `git annotate` is a subcommand the command map does not know
    // (`ACTION.MISSING`, 85): the model maps it, the engine allows it, and the allow is kept.
    let first = bash("check-ignore-1", "git annotate -s .run-output");
    let (decision, carded, audits) = g.ask(
        "wf-l3-1",
        "plan-implementation",
        true,
        memory.clone(),
        &first,
    );
    let a = audits.last().unwrap();
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a:#}");
    assert!(!carded);
    assert_eq!(a["routing"]["rule"], "unclear", "{a:#}");
    assert_eq!(a["routing"]["judge"]["model"], "orc-model", "{a:#}");
    assert_eq!(judge.calls(), 1);
    {
        let rows = kept.rows.lock().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let (key, source, decision) = &rows[0];
        assert!(key.starts_with("judge:v1:"), "{key}");
        // The key is a digest: no word of the call.
        assert!(
            !key.contains("run-output") && !key.contains("annotate"),
            "{key}"
        );
        assert_eq!(
            (*source, *decision),
            (MemorySource::Orchestrator, MemoryDecision::Allow)
        );
    }
    // Call 2, the same shape with another path: answered from memory, with no model call.
    let second = bash("check-ignore-2", "git annotate -s package.json");
    let started = Instant::now();
    let (decision, carded, audits) = g.ask(
        "wf-l3-2",
        "plan-implementation",
        true,
        memory.clone(),
        &second,
    );
    let waited = started.elapsed();
    let a = audits.last().unwrap();
    assert_eq!(decision, ApprovalDecision::AllowOnce, "{a:#}");
    assert!(!carded);
    assert_eq!(judge.calls(), 1, "the model was asked again: {a:#}");
    assert_eq!(a["decider"], "llm_judged", "{a:#}");
    assert_eq!(a["routing"]["to"], "orchestrator", "{a:#}");
    assert_eq!(a["routing"]["judge"]["outcome"], "allowed", "{a:#}");
    assert_eq!(a["routing"]["judge"].get("model"), None, "{a:#}");
    assert_eq!(a["remembered"]["source"], "orchestrator", "{a:#}");
    assert_eq!(a["remembered"]["entryId"], "am-0", "{a:#}");
    assert!(waited < Duration::from_secs(2), "{waited:?}");
    // Every later call of the shape too, and nothing more is kept. What a replay costs is held by
    // `orchestrator_judge::tests::a_replay_takes_no_longer_than_its_own_classings`.
    for i in 0..3 {
        let req = bash(&format!("check-ignore-r{i}"), "git annotate -s SPEC.md");
        let (decision, ..) = g.ask(
            &format!("wf-l3-r{i}"),
            "plan-implementation",
            true,
            memory.clone(),
            &req,
        );
        assert_eq!(decision, ApprovalDecision::AllowOnce);
    }
    assert_eq!(judge.calls(), 1);
    assert_eq!(kept.rows.lock().unwrap().len(), 1);
}

/// A remembered shape never clears a value it was not shown: a secret, a path out of the run,
/// a word that is not a file in it, another dial or a read-only step each go to the model.
#[test]
fn a_remembered_shape_never_clears_a_value_it_was_not_shown() {
    let g = GitRun::new();
    std::fs::write(g.run.root_path().join(".env"), "TOKEN=x\n").unwrap();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(&reads(".run-output"));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let first = bash("ci-1", "git annotate -s .run-output");
    let (decision, ..) = g.ask("wf-v-1", "implement-feature", true, memory.clone(), &first);
    assert_eq!(decision, ApprovalDecision::AllowOnce);
    assert_eq!(judge.calls(), 1);
    for (i, command) in [
        // A secret file: the engine classes it a secret read, so the model is asked (and its
        // list, which leaves the path out, is not enough).
        "git annotate -s .env",
        // A path outside the run.
        "git annotate -s /etc/hosts",
        // A word that is no file here: perhaps a host.
        "git annotate -s example.com",
    ]
    .into_iter()
    .enumerate()
    {
        let calls = judge.calls();
        let req = bash(&format!("ci-v-{i}"), command);
        let (_, _, audits) = g.ask(
            &format!("wf-val-{i}"),
            "implement-feature",
            true,
            memory.clone(),
            &req,
        );
        let a = audits.last().unwrap();
        assert_eq!(a.get("remembered"), None, "{command}: {a:#}");
        assert!(
            judge.calls() > calls || a["routing"]["rule"] != "unclear",
            "{command}: answered from memory: {a:#}"
        );
    }
    // A read-only step is a key of its own.
    let calls = judge.calls();
    let req = bash("ci-ro", "git annotate -s package.json");
    let (_, _, audits) = g.ask("wf-v-ro", "verify-change", false, memory.clone(), &req);
    assert_eq!(audits.last().unwrap().get("remembered"), None);
    assert_eq!(judge.calls(), calls + 1);
}

/// One question asks git for its settings once, however many passes the checks make and however
/// many parts the command has: also where git is asked rather than its files read (off Unix).
#[test]
fn a_question_asks_git_for_its_settings_once() {
    use crate::detect::git_spawn_args;
    let g = GitRun::new();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(&reads(".run-output"));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let counted = |i: usize, command: &str| {
        let (_turn, exec) = g.step(
            &format!("wf-once-{i}"),
            "implement-feature",
            true,
            memory.clone(),
        );
        let before = git_spawn_args().len();
        let decision = crate::approvals::git_config::as_off_unix(|| {
            let req = bash(&format!("once-{i}"), command);
            exec.sink
                .on_event(TurnEvent::ApprovalRequested(req.clone()));
            // On this thread, where the processes are counted.
            exec.approvals.as_ref().unwrap().decide(&req)
        });
        assert_eq!(decision, ApprovalDecision::AllowOnce, "{command}");
        git_spawn_args()[before..].to_vec()
    };
    // Where git keeps the person's and the system's settings is asked once per process, by the
    // first turn in the background, or by the first question when that has not ended yet.
    let places = |args: &Vec<String>| {
        args.iter()
            .any(|w| w == "--show-origin" || w == "GIT_CONFIG_SYSTEM" || w == "GIT_CONFIG_GLOBAL")
    };
    let mut asked_places = Vec::new();
    let mut wrong = Vec::new();
    for (i, command) in [
        // The model is asked, then memory answers.
        "git annotate -s .run-output",
        "git annotate -s package.json",
        // The rules answer, with one part and with three.
        "git status --short",
        "git status --short && git diff --stat && git log --oneline",
    ]
    .into_iter()
    .enumerate()
    {
        let (asked, started): (Vec<_>, Vec<_>) = counted(i, command).into_iter().partition(places);
        asked_places.extend(asked);
        let settings = started.iter().filter(|a| a.iter().any(|w| w == "config"));
        let settings = settings.count();
        // Once for the ask and once for the recheck at dispatch.
        if settings > 2 || started.len() > settings {
            wrong.push((command, settings, started.len()));
        }
    }
    assert!(wrong.is_empty(), "(command, settings, all): {wrong:?}");
    let once: std::collections::BTreeSet<_> = asked_places.iter().collect();
    assert_eq!(once.len(), asked_places.len(), "{asked_places:?}");
    // A filter the settings name: which files choose it is asked of git, once per decision too.
    git(&g.run.root_path(), &["config", "filter.own.clean", "./own"]);
    let started = counted(9, "git status --short && git diff --stat");
    for one in &started {
        let times = started.iter().filter(|s| *s == one).count();
        assert!(times <= 2, "{times} times: git {one:?}");
    }
    assert_eq!(judge.calls(), 1);
}

/// What one question read is never used for the next: a setting or a hook written between two
/// questions of the same line in the same turn counts at once, for memory's answers too.
#[test]
fn a_changed_setting_or_hook_counts_at_the_next_question() {
    let g = GitRun::new();
    let root = g.run.root_path();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept));
    let judge = FakeJudge::new(&reads(".run-output"));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let first = bash("change-first", "git annotate -s .run-output");
    let (decision, ..) = g.ask("wf-ch", "implement-feature", true, memory.clone(), &first);
    assert_eq!(decision, ApprovalDecision::AllowOnce);

    let hook = root.join(".git/hooks/post-index-change");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let mut n = 0;
    for off_unix in [false, true] {
        let mut runs = |command: &str| {
            n += 1;
            let req = bash(&format!("change-{n}"), command);
            let ask = || {
                let policy = crate::approvals::ReadPolicy {
                    dial: 75,
                    worktree_edits: true,
                    memory: memory.clone(),
                    ..Default::default()
                };
                let _disk = tamma_core::paths::DiskScope::open();
                let class = policy.classify("proj", "wf-ch", Some(&root), &req);
                matches!(policy.baseline_of(&class), crate::approvals::Baseline::Run)
            };
            if off_unix {
                crate::approvals::git_config::as_off_unix(ask)
            } else {
                ask()
            }
        };
        assert!(runs("git status --short"));
        std::fs::write(&hook, "id\n").unwrap();
        assert!(!runs("git status --short"), "a new hook");
        std::fs::remove_file(&hook).unwrap();
        assert!(runs("git status --short"));
        git(&root, &["config", "core.fsmonitor", "./own"]);
        assert!(!runs("git status --short"), "a new setting");
        git(&root, &["config", "--unset", "core.fsmonitor"]);
        assert!(runs("git status --short"));
    }

    git(&root, &["config", "core.fsmonitor", "./own"]);
    let again = bash("change-again", "git annotate -s .run-output");
    let (_, _, audits) = g.ask("wf-ch-2", "implement-feature", true, memory, &again);
    let a = audits.last().unwrap();
    assert_eq!(a.get("remembered"), None, "{a:#}");
}

/// A model's list for a call: one action on `paths`.
fn named(action: &str, paths: &[&str]) -> String {
    serde_json::json!({"parts": [{"part": 1, "actions": [{"action": action, "paths": paths}]}]})
        .to_string()
}

/// Asks `first`, which the judge allows, then each of `then`, and returns how many of those the
/// judge was asked about and how many memory answered.
fn remembered_then(
    g: &GitRun,
    tag: &str,
    first: &str,
    list: &str,
    then: &[&str],
) -> (usize, usize, Arc<Kept>) {
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(list);
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let (decision, _, audits) = g.ask(
        &format!("wf-{tag}-0"),
        "implement-feature",
        true,
        memory.clone(),
        &bash(&format!("{tag}-0"), first),
    );
    assert_eq!(
        decision,
        ApprovalDecision::AllowOnce,
        "{first}: {audits:#?}"
    );
    assert_eq!(judge.calls(), 1, "{first}");
    let mut answered = 0;
    for (i, command) in then.iter().enumerate() {
        let (_, _, audits) = g.ask(
            &format!("wf-{tag}-{}", i + 1),
            "implement-feature",
            true,
            memory.clone(),
            &bash(&format!("{tag}-{}", i + 1), command),
        );
        if audits.iter().any(|a| a.get("remembered").is_some()) {
            answered += 1;
        }
    }
    (judge.calls() - 1, answered, kept)
}

/// The Layer-3 key pins every word in its place: another subcommand or mode, the same options
/// in another order, another count, or another word where the program's own name was, is a
/// shape of its own, which the model maps again. Only a file already in the run stands for
/// another one.
#[test]
fn a_remembered_shape_pins_every_word_but_the_runs_files() {
    let g = GitRun::new();
    std::fs::create_dir_all(g.run.root_path().join("deploy")).unwrap();
    for (tag, first, list, then) in [
        (
            "sub",
            "mytool lint",
            named("fs.read", &[]),
            vec!["mytool deploy"],
        ),
        (
            "mode",
            "mytool --mode=check src/cli.js",
            named("fs.read", &["src/cli.js"]),
            vec!["mytool --mode=delete src/cli.js"],
        ),
        (
            "order",
            "mytool --input src/cli.js --output SPEC.md",
            named("fs.read", &["src/cli.js", "SPEC.md"]),
            vec!["mytool --output src/cli.js --input SPEC.md"],
        ),
        (
            "count",
            "mytool -1 src/cli.js",
            named("fs.read", &["src/cli.js"]),
            vec!["mytool -9 src/cli.js"],
        ),
        (
            "argv",
            "mytool -v lint",
            named("fs.read", &[]),
            vec!["mytool -v mytool"],
        ),
    ] {
        let (asked, answered, kept) = remembered_then(&g, tag, first, &list, &then);
        // The first call is kept; a later one the model allowed is kept under its own shape.
        assert!(!kept.rows.lock().unwrap().is_empty(), "{first}: not kept");
        assert_eq!(
            (asked, answered),
            (then.len(), 0),
            "{first} answered {then:?}"
        );
    }
    // The control: the same words with another file of the run is answered from memory.
    let (asked, answered, _) = remembered_then(
        &g,
        "same",
        "mytool --mode=check src/cli.js",
        &named("fs.read", &["src/cli.js"]),
        &["mytool --mode=check SPEC.md"],
    );
    assert_eq!((asked, answered), (0, 1));
}

/// A redirect or a shell operator is never remembered or answered from memory: `> src/ops.js`
/// beside a remembered shape would write the checkout with no model call.
#[test]
fn a_redirect_never_reaches_a_remembered_shape() {
    let g = GitRun::new();
    let ops = std::fs::read_to_string(g.run.root_path().join("src/ops.js")).unwrap();
    let (asked, answered, kept) = remembered_then(
        &g,
        "redir",
        "git annotate -s .run-output",
        &named("git.read", &[".run-output"]),
        &[
            "git annotate -s SPEC.md > src/ops.js",
            "git annotate -s SPEC.md; git annotate -s README.md",
            "git annotate -s SPEC.md | head",
        ],
    );
    assert_eq!((asked, answered), (3, 0));
    assert_eq!(kept.rows.lock().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(g.run.root_path().join("src/ops.js")).unwrap(),
        ops
    );
    // Nor is any call with one given a Layer-3 shape to keep.
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        ..Default::default()
    };
    for command in [
        "git annotate -s SPEC.md > /dev/null",
        "git annotate -s SPEC.md < README.md",
        "git annotate -s SPEC.md && true",
        "git annotate -s $(ls)",
    ] {
        assert!(
            policy
                .judge_shape(Some(&g.run.root_path()), &bash("s", command))
                .is_none(),
            "{command}"
        );
    }
}

/// Only a judge's list of reads is kept: an allowed write, delete or program run is mapped
/// again every time, never replayed as a read.
#[test]
fn only_a_list_of_reads_is_remembered() {
    let g = GitRun::new();
    for (tag, action) in [
        ("write", "fs.write"),
        ("delete", "fs.delete.untracked"),
        ("run", "shell.run.local"),
    ] {
        let (asked, answered, kept) = remembered_then(
            &g,
            tag,
            "mytool tidy README.md",
            &named(action, &["README.md"]),
            &["mytool tidy README.md"],
        );
        assert!(kept.rows.lock().unwrap().is_empty(), "{action} was kept");
        assert_eq!((asked, answered), (1, 0), "{action}");
    }
}

/// A kept entry for a shape is never written over: a refusal stays a refusal, and the model,
/// which is asked again, does not turn it into an allow.
#[test]
fn a_kept_refusal_is_never_written_over() {
    let g = GitRun::new();
    let root = g.run.root_path();
    let req = bash("deny-0", "git annotate -s .run-output");
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(g.run.scratch.path().to_path_buf()),
        commands: vec![
            vec!["npm".into(), "run".into(), "test".into()],
            vec!["npm".into(), "run".into(), "lint".into()],
        ],
        revisions: vec![g.base.clone()],
        ..Default::default()
    };
    let shape = policy
        .judge_shape(Some(&root), &req)
        .expect("a Layer-3 shape");
    let key = shape.key_for(&["git.read".to_owned()]).unwrap().key.clone();
    let kept = Arc::new(Kept::default());
    kept.rows.lock().unwrap().push((
        key.clone(),
        MemorySource::Orchestrator,
        MemoryDecision::Deny,
    ));
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(&named("git.read", &[".run-output"]));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let (decision, _, audits) = g.ask("wf-deny-0", "implement-feature", true, memory, &req);
    assert_eq!(judge.calls(), 1);
    // The model's allow does not run over the kept refusal: the person answers.
    assert!(!decision.is_allow(), "{audits:#?}");
    assert!(audits.iter().all(|a| a.get("remembered").is_none()));
    let rows = kept.rows.lock().unwrap();
    assert_eq!(
        rows.as_slice(),
        &[(key, MemorySource::Orchestrator, MemoryDecision::Deny)]
    );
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

/// Only an allow of a program the map does not know is kept: a file written then run, an
/// escalated list, and an unseeable value are never remembered.
#[test]
fn only_an_allow_of_an_unknown_program_is_remembered() {
    let g = GitRun::new();
    let kept = Arc::new(Kept::default());
    let memory = ApprovalMemory::new(Some(kept.clone()));
    // Escalated: the model's list names a read outside the run.
    let judge = FakeJudge::new(&reads("/etc/hosts"));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let req = bash("esc", "git annotate -s /etc/hosts");
    let (decision, ..) = g.ask("wf-o-1", "implement-feature", true, memory.clone(), &req);
    assert!(!decision.is_allow());
    // Unseeable: a variable the model cannot see.
    let req = bash("unseen", "git annotate -s $DIR");
    let (decision, ..) = g.ask("wf-o-2", "implement-feature", true, memory.clone(), &req);
    assert!(!decision.is_allow());
    // Written then run: allowed by the model, never remembered (the file's content is a value).
    let scratch = g.run.scratch_path().join("v.sh");
    let script = scratch.to_str().unwrap();
    let judge = FakeJudge::new(&format!(
        r#"{{"parts":[{{"part":1,"actions":[{{"action":"shell.run.local","paths":["{script}"]}}]}}]}}"#
    ));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let req = bash("wtr", &format!("printf 'echo 1' > {script}; sh {script}"));
    let _ = g.ask("wf-o-3", "implement-feature", true, memory.clone(), &req);
    assert!(
        kept.rows.lock().unwrap().is_empty(),
        "{:?}",
        kept.rows.lock().unwrap()
    );
}

/// A kept allow that does not replay (here the person's, which the judge never answers from) is
/// no refusal: the model maps the call, its allow runs, and nothing is written over the entry.
#[test]
fn a_kept_allow_that_does_not_replay_still_lets_the_model_allow() {
    let g = GitRun::new();
    let root = g.run.root_path();
    let req = bash("kept-0", "git annotate -s .run-output");
    let policy = crate::approvals::ReadPolicy {
        dial: 75,
        worktree_edits: true,
        scratch_dir: Some(g.run.scratch.path().to_path_buf()),
        commands: vec![
            vec!["npm".into(), "run".into(), "test".into()],
            vec!["npm".into(), "run".into(), "lint".into()],
        ],
        revisions: vec![g.base.clone()],
        ..Default::default()
    };
    let shape = policy
        .judge_shape(Some(&root), &req)
        .expect("a Layer-3 shape");
    let key = shape.key_for(&["git.read".to_owned()]).unwrap().key.clone();
    let kept = Arc::new(Kept::default());
    kept.rows
        .lock()
        .unwrap()
        .push((key.clone(), MemorySource::Person, MemoryDecision::Allow));
    let memory = ApprovalMemory::new(Some(kept.clone()));
    let judge = FakeJudge::new(&named("git.read", &[".run-output"]));
    g.run.judged_by(judge.clone(), Duration::from_secs(5));
    let (decision, _, audits) = g.ask("wf-kept-0", "implement-feature", true, memory, &req);
    assert_eq!(judge.calls(), 1);
    assert!(decision.is_allow(), "{audits:#?}");
    assert!(audits.iter().all(|a| a.get("remembered").is_none()));
    let rows = kept.rows.lock().unwrap();
    assert_eq!(
        rows.as_slice(),
        &[(key, MemorySource::Person, MemoryDecision::Allow)]
    );
}
