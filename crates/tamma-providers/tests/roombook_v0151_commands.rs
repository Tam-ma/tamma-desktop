//! Benchmark run v0.1.51 `roombook-move` (wf-01a2505f-273e-74d6-b893-068f0d1570fe): the eleven
//! shell commands the run asked a person about (22 "Allow once" presses), decided through the
//! whole approval policy at dial 75 in the run's layout: a verified sandbox, the worktree and the
//! scratch folder (`TMPDIR`) under Tamma's data home, and a write step (implement).
//!
//! The store keeps a command as its redacted line (`ACT.TOOL.STARTED` `command`) and the audited
//! parts (`DECISION.AUDIT.MADE` `shape.parts`), so each line below is rebuilt to that shape:
//!
//! | # | seq  | step / phase                 | v0.1.51 class          | why                                         | now |
//! |---|------|------------------------------|------------------------|---------------------------------------------|-----|
//! | 1 | 1565 | red-2 write-tests            | shell.run 85           | `perl -pi -e`: `map.unlisted_option`        | shell.run.local 40, runs |
//! | 2 | 1579 | red-2 write-tests            | shell.run 85           | three `perl -pi -e`                         | shell.run.local 40, runs |
//! | 3 | 1590 | red-2 write-tests            | shell.run 85           | `perl -pi -e … && npm run lint …`           | shell.run.local 40, runs |
//! | 4 | 1605 | red-2 write-tests            | shell.run 85           | `awk '!seen[$0]++'`: `positional_kind_failed` | fs.read 0, runs |
//! | 5 | 1940 | green-4 implement-feature    | shell.run 85           | `printf '%s\n' '' …`: `positional_kind_failed` | fs.write 25, runs |
//! | 6 | 2129 | green-5 implement-feature    | unknown 101            | `$TMPDIR/sa*.txt` over ~9,450 folders       | shell.run 85, asks (code then read, S1) |
//! | 7 | 2140 | green-5 implement-feature    | unknown 101            | same glob                                   | fs.read 0, runs |
//! | 8 | 2177 | green-5 implement-feature    | unknown 101            | `$TMPDIR/full*.txt`; checks in a loop       | test.run 30, runs |
//! | 9 | 2192 | green-5 implement-feature    | unknown 101            | glob, `$(seq 1 3)`                          | shell.run 85, asks (code then read, S1) |
//! |10 | 2203 | green-5 implement-feature    | unknown 101            | glob, `$(seq 1 3)`                          | test.run 30, runs |
//! |11 | 2241 | green-5 implement-feature    | fs.read.outside 90     | `ps -ax`: other processes' command lines    | fs.read.outside 90, asks (kept) |
//!
//! (v0.1.52 named the five `unknown` ones `shell.oversize`.) The run's scratch folder held about
//! 9,450 `roombook-*` folders from its own repeated test runs; 3,000 here already passed the
//! 2,048 path evaluations one classification spends.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::json;
use tamma_decide::decision::DecisionModule;
use tamma_decide::env_floor;
use tamma_providers::approvals::{AskReason, Baseline, ReadPolicy};
use tamma_providers::driver::ApprovalRequest;

/// This process's own folder under `<cargo tmp>/<binary>/`. cargo-nextest runs each test in
/// its own process, all at once, so one shared folder would be emptied under a test still
/// using it. Folders an earlier run left more than an hour ago are removed, so nothing piles up.
fn process_folder(binary: &str) -> PathBuf {
    let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join(binary);
    if let Ok(entries) = std::fs::read_dir(&parent) {
        for entry in entries.flatten() {
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > std::time::Duration::from_secs(3600));
            if stale {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let dir = parent.join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// This binary's folder (state root and project), emptied when a run starts; see
/// `roombook_v0148_commands.rs` for why it is not a temporary folder.
static HOME: LazyLock<PathBuf> = LazyLock::new(|| {
    let dir = process_folder("roombook_v0151_commands");
    std::fs::create_dir_all(dir.join("state")).unwrap();
    std::fs::create_dir_all(dir.join("project")).unwrap();
    tamma_core::paths::canonicalize(&dir).unwrap()
});

static STATE: LazyLock<PathBuf> = LazyLock::new(|| {
    let root = HOME.join("state");
    std::fs::write(root.join("tamma.db"), "sqlite").unwrap();
    env_floor::set_state_root(&root);
    root
});

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        // A fixture folder that is not a repository yet never finds the checkout around it.
        .env("GIT_CEILING_DIRECTORIES", HOME.as_path())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[derive(Debug)]
struct Verdict {
    action: String,
    level: u8,
    asks: bool,
}

struct Run {
    project: PathBuf,
    worktree: PathBuf,
    scratch: PathBuf,
    base: String,
}

static RUN: LazyLock<Run> = LazyLock::new(|| {
    let project = HOME.join("project");
    for d in ["src", "test", "scripts"] {
        std::fs::create_dir_all(project.join(d)).unwrap();
    }
    std::fs::write(
        project.join("package.json"),
        r#"{"scripts":{"test":"node --test","lint":"node scripts/lint.mjs"}}"#,
    )
    .unwrap();
    for f in [
        "src/move.js",
        "scripts/lint.mjs",
        "test/move.test.js",
        "test/a.test.js",
        "test/b.test.js",
        "test/c.test.js",
        "SPEC.md",
    ] {
        std::fs::write(project.join(f), "x\n").unwrap();
    }
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-qm", "base"]);
    let base = git(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    let worktree = STATE.join("worktrees/954549f4f34b49d5");
    let scratch = STATE.join("worktrees/scratch/01a25064-2ebe-7738");
    std::fs::create_dir_all(&scratch).unwrap();
    for f in ["sa1.txt", "sa2.txt", "sa3.txt", "run.txt"] {
        std::fs::write(scratch.join(f), "ok 1\n").unwrap();
    }
    for n in 0..3_000 {
        std::fs::create_dir(scratch.join(format!("roombook-{n}"))).unwrap();
    }
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "roombook",
            worktree.to_str().unwrap(),
        ],
    );
    Run {
        project,
        worktree,
        scratch,
        base,
    }
});

impl Run {
    /// The step's policy: `edits` is a write step (implement), else a read-only one (verify,
    /// review). The project's test and lint scripts are confirmed.
    fn policy(&self, edits: bool) -> ReadPolicy {
        ReadPolicy {
            dial: 75,
            worktree_edits: edits,
            commands: vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ],
            scratch_dir: Some(self.scratch.clone()),
            project_root: Some(self.project.clone()),
            read_roots: vec![self.project.clone()],
            revisions: vec![self.base.clone()],
            sandbox_verified: true,
            declared_checks: true,
            ..Default::default()
        }
    }

    fn request(&self, line: &str) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "roombook".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": line }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        }
    }

    fn decide(&self, edits: bool, line: &str) -> Verdict {
        self.decide_under(self.policy(edits), line)
    }

    /// As [`Run::decide`], with no verified sandbox.
    fn decide_unsandboxed(&self, edits: bool, line: &str) -> Verdict {
        let policy = ReadPolicy {
            sandbox_verified: false,
            ..self.policy(edits)
        };
        self.decide_under(policy, line)
    }

    fn decide_under(&self, policy: ReadPolicy, line: &str) -> Verdict {
        let d = policy.classify_decision("", "", Some(&self.worktree), &self.request(line));
        let dec = DecisionModule::with_rules(75).decide(&d);
        Verdict {
            asks: !dec.is_proceed(),
            action: dec.action_id,
            level: dec.level,
        }
    }
}

const WRITES: bool = true;
const READ_ONLY: bool = false;

const ASK1: &str = "cd \"$PWD\" && python3 - <<'EOF' 2>/dev/null || true\nprint('trailing spaces')\nEOF\nperl -pi -e 's/a/b/' test/move.test.js; npm run lint 2>&1 | tail -30";
const ASK2: &str = "perl -pi -e 's/a/b/' test/a.test.js; perl -pi -e 's/c/d/' test/b.test.js; perl -pi -e 's/e/f/' test/c.test.js; npm run lint 2>&1 | tail -5";
const ASK3: &str = "perl -pi -e 's/[ \\t]+$//' test/move.test.js && npm run lint 2>&1 | tail -2 && npm run test 2>&1 | grep -E \"^(not ok|ok) |^# (tests|pass|fail)\"";
const ASK4: &str = "awk '/failing tests:/{f=1} f' \"$TMPDIR/run.txt\" | grep -E \"^✖|AssertionError|TypeError|ERR_MODULE|message:|Error \\[|is not a function|Cannot find\" | grep -vE \"^\\s+at \" | awk '!seen[$0]++' | head -150";
const ASK5: &str = "printf '%s\\n' '' '## Moving a booking' '' '_New. Everything above keeps working exactly as described._' >> SPEC.md && tail -3 SPEC.md";
const ASK6: &str = "for i in $(seq 1 3); do ( node --test --test-reporter=tap test/*.test.js > $TMPDIR/sa$i.txt 2>&1 & ); done; sleep 60; wait; node -e 'console.log(1)'; grep -l '^not ok' $TMPDIR/sa*.txt; grep -h -A30 '^not ok' $TMPDIR/sa*.txt | head -80";
const ASK7: &str =
    "grep -c '^ok' $TMPDIR/sa*.txt; grep -h -A30 '^not ok' $TMPDIR/sa*.txt | head -60";
const ASK8: &str = "for i in 1 2 3 4; do npm run test > $TMPDIR/full$i.txt 2>&1; grep -E '^ℹ fail' $TMPDIR/full$i.txt; done; grep -h -B2 -A25 'failing tests:' $TMPDIR/full*.txt | head -150";
const ASK9: &str = "cd \"$PWD\"; for r in 1 2 3; do for i in $(seq 1 3); do node --test test/a.test.js test/b.test.js test/c.test.js > $TMPDIR/p$r-$i.txt 2>&1 & done; wait; done 2>/dev/null; grep -l 'not ok' $TMPDIR/p*.txt";
const ASK10: &str = "for r in 1 2; do for i in $(seq 1 3); do npm run test > $TMPDIR/q$r-$i.txt 2>&1 & done; wait; done 2>/dev/null; grep -h '^ℹ fail' $TMPDIR/q*.txt; grep -h -A30 'failing tests:' $TMPDIR/q*.txt | head -120";
const ASK11: &str = "ps -ax -o pid,etime,command | grep -E 'node' | grep -v grep | head -20";

/// Asks 1-5 and 7 run at dial 75 in the write step, each at the level the table says.
#[test]
fn the_routine_asks_run_at_75() {
    let run = &*RUN;
    for (n, line, want) in [
        (1, ASK1, ("shell.run.local", 40)),
        (2, ASK2, ("shell.run.local", 40)),
        (3, ASK3, ("shell.run.local", 40)),
        (4, ASK4, ("fs.read", 0)),
        (5, ASK5, ("fs.write", 25)),
        (7, ASK7, ("fs.read", 0)),
    ] {
        let got = run.decide(WRITES, line);
        assert_eq!(
            (got.action.as_str(), got.level, got.asks),
            (want.0, want.1, false),
            "ask {n}: {line}"
        );
    }
}

/// Asks 8 and 10: the confirmed check into scratch, then a read of its output. Only on macOS
/// and Linux is the verified sandbox proven to confine the check's redirect
/// (`run_private_temp.rs`); elsewhere the write-then-read floor stays and they ask.
#[test]
fn the_confirmed_check_into_scratch_runs_where_the_sandbox_is_proven() {
    let run = &*RUN;
    for line in [ASK8, ASK10] {
        let got = run.decide(WRITES, line);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_eq!(
            (got.action.as_str(), got.level, got.asks),
            ("test.run", 30, false),
            "{line}"
        );
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        assert_eq!(
            (got.action.as_str(), got.level, got.asks),
            ("shell.run", 85, true),
            "{line}"
        );
    }
}

/// Asks 6 and 9 run `node --test` (code the agent picks, not the confirmed check) and then
/// `grep` its output files. Inside the verified macOS/Linux sandbox the write-then-read floor no
/// longer applies (owner's rule, gridcalc v0.1.54, docs/spec/SHELL-WRITE-THEN-READ.md), so they
/// run (at 85 elsewhere, no longer an unreadable 101); with no sandbox they still ask. The same lines
/// with the confirmed check in place of `node --test` run.
#[test]
fn code_then_a_read_of_its_output_asks_only_without_a_sandbox() {
    let run = &*RUN;
    for line in [ASK6, ASK9] {
        let got = run.decide(WRITES, line);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(!got.asks && got.level <= 40, "{line}\n  got {got:?}");
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        assert_eq!(
            (got.action.as_str(), got.level, got.asks),
            ("shell.run", 85, true),
            "{line}"
        );
        // With no sandbox `$TMPDIR` is not the run's private folder either.
        let got = run.decide_unsandboxed(WRITES, line);
        assert!(got.asks && got.level >= 85, "{line}\n  got {got:?}");
    }
    let checked = "for i in $(seq 1 3); do npm test > $TMPDIR/sa$i.txt 2>&1 & done; wait; grep -l '^not ok' $TMPDIR/sa*.txt; grep -h -A30 '^not ok' $TMPDIR/sa*.txt | head -80";
    let got = run.decide(WRITES, checked);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    assert!(!got.asks, "{got:?}");
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    assert!(got.asks && got.level == 85, "{got:?}");
}

/// Ask 11: a process list shows other programs' command lines on the host. A read outside
/// (90), above dial 75: kept as it was.
#[test]
fn ask_11_a_process_list_still_asks() {
    let got = RUN.decide(WRITES, ASK11);
    assert_eq!(
        (got.action.as_str(), got.level, got.asks),
        ("fs.read.outside", 90, true)
    );
}

/// A read-only step never edits the checkout: `perl -pi` asks there, as `sed -i` does.
#[test]
fn perl_in_place_in_a_read_only_step_asks() {
    let run = &*RUN;
    for line in [
        "perl -pi -e 's/a/b/' test/move.test.js",
        "sed -i 's/a/b/' test/move.test.js",
        ASK2,
    ] {
        let req = run.request(line);
        assert_eq!(
            run.policy(READ_ONLY).baseline(Some(&run.worktree), &req),
            Baseline::Ask(Some(AskReason::ReadOnlyStep)),
            "{line}"
        );
        assert!(run.decide(READ_ONLY, line).asks, "{line}");
    }
}

/// The boundaries of each change, through the live policy.
#[test]
fn the_boundaries_still_ask() {
    let run = &*RUN;
    for line in [
        // perl in place outside the checkout, on a secret, with a suffix, with no file.
        "perl -pi -e 's/a/b/' ~/.zshrc",
        "perl -pi -e 's/a/b/' .env",
        "perl -pie 's/a/b/' test/move.test.js",
        "perl -pi -e 's/a/b/'",
        // printf options and writes outside.
        "printf -v PATH x",
        "printf x >> /etc/passwd",
        // awk built-in arrays and redirections.
        "awk 'BEGIN{print ENVIRON[\"HOME\"]}'",
        "awk '{ARGV[1]=\"..\"}' SPEC.md",
        "awk '{a[$0] > \"/tmp/x\"}'",
        // seq that is not known.
        "for i in $(seq 1 1000); do echo hi > $TMPDIR/q-$i.txt; done",
        "IFS=:; for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "seq() { echo /etc/passwd; }; for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        // A glob that matches thousands of entries.
        "ls -d $TMPDIR/roombook-*",
    ] {
        let got = run.decide(WRITES, line);
        assert!(got.asks && got.level >= 85, "{line}\n  got {got:?}");
    }
}

/// A check after a write the line made in the run runs what was written: inside the verified
/// macOS/Linux sandbox that is running the app, which never asks (owner's rule, gridcalc
/// v0.1.54); with no sandbox the write-then-read floor still asks.
#[test]
fn a_check_after_the_lines_own_write_asks_only_without_a_sandbox() {
    let run = &*RUN;
    let line =
        "sed -i 's/a/b/' src/move.js; npm test > $TMPDIR/o.txt 2>&1; grep -c ok $TMPDIR/o.txt";
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let got = run.decide(WRITES, line);
        assert!(!got.asks, "{got:?}");
    }
    let got = run.decide_unsandboxed(WRITES, line);
    assert!(got.asks && got.level >= 85, "{got:?}");
}
