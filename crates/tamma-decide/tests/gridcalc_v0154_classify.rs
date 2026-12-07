//! The nineteen asks of benchmark run v0.1.54 `gridcalc-sort` (dial 75), read by the engine.
//!
//! Each was a command that ran the project, tested it or wrote a temp file, and a person was
//! asked to "Allow once" (57 clicks over 19 cards). Owner's rules: running and testing the app
//! never asks, even in a read-only step; temp, scratch and log output is no change to the
//! project; the write-then-read floor stays only where there is no OS sandbox. Each test below
//! names the cause it fixes, and keeps what must still ask asking.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use tamma_decide::governance::is_governance_command;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, LocalServiceClass,
    MatchContext, RunListenerTarget, ShippedLevels, ToolCall,
};

#[allow(dead_code)]
mod asks {
    include!("fixtures/gridcalc_v0154/asks.rs");
}

/// The benchmark's layout: a worktree of the project under Tamma's state folder, and the run's
/// scratch folder (the sandbox's `$TMPDIR`) beside it.
struct Layout {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    wt: PathBuf,
    scratch: PathBuf,
    base: String,
}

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

fn layout() -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base_dir.join("home");
    let state = home.join(".tamma-bench/h/u1gridcalc-sort1");
    let wt = state.join("worktrees/537ad2e5368d9d5f/wf-01a25197");
    let scratch = state.join("worktrees/scratch/01a25197");
    for d in ["src", "test", "scripts"] {
        std::fs::create_dir_all(wt.join(d)).unwrap();
    }
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(
        wt.join("package.json"),
        r#"{"type":"module","scripts":{"start":"node src/server.js","test":"node --test","lint":"node scripts/lint.mjs","calc":"node src/cli.js"}}"#,
    )
    .unwrap();
    // The checkout tracks a `.gitignore`: ask 1's listing names it.
    for f in [
        ".gitignore",
        "src/ops.js",
        "src/engine.js",
        "src/server.js",
        "src/cli.js",
        "scripts/lint.mjs",
        "test/sort.test.js",
        "test/cli.test.js",
        "test/exact-strings.test.js",
    ] {
        std::fs::write(wt.join(f), "x\n").unwrap();
    }
    git(&wt, &["init", "-q", "-b", "main"]);
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-qm", "base"]);
    let base = git(&wt, &["rev-parse", "HEAD"]).trim().to_owned();
    Layout {
        _tmp: tmp,
        home,
        state,
        wt,
        scratch,
        base,
    }
}

impl Layout {
    fn ctx(&self, sandbox_verified: bool) -> MatchContext {
        MatchContext::for_run(&self.wt)
            .with_cwd(&self.wt)
            .with_home_dir(&self.home)
            .with_state_root(&self.state)
            .with_scratch_root(&self.scratch)
            .with_test_commands(vec![
                vec!["npm".into(), "run".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ])
            .with_run_commits(vec![self.base.clone()])
            .with_sandbox_verified(sandbox_verified)
            .with_log_fallbacks(false)
    }

    fn line(&self, ask: &str) -> String {
        ask.replace("{WT}", &self.wt.to_string_lossy())
            .replace("{BASE}", &self.base)
    }

    fn classify_in(&self, ctx: &MatchContext, ask: &str) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            ctx,
            &ToolCall::Bash {
                command: self.line(ask),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }

    fn classify(&self, ask: &str, sandbox_verified: bool) -> Classification {
        self.classify_in(&self.ctx(sandbox_verified), ask)
    }
}

/// The classification's parts as `command:action=level(reason)`, for a failure message.
fn parts(c: &Classification) -> Vec<String> {
    c.part_decisions
        .iter()
        .map(|p| format!("{}:{}={}({})", p.command, p.action_id, p.level, p.reason))
        .collect()
}

#[track_caller]
fn within_dial(l: &Layout, n: u8, ask: &str) {
    let c = l.classify(ask, true);
    assert!(
        c.level <= 75,
        "ask {n}: {} {} {:?}",
        c.action_id,
        c.level,
        parts(&c)
    );
}

#[track_caller]
fn asks(l: &Layout, ctx: &MatchContext, line: &str) {
    let c = l.classify_in(ctx, line);
    assert!(
        c.level > 75,
        "{line}: ran: {} {} {:?}",
        c.action_id,
        c.level,
        parts(&c)
    );
}

/// The verified sandbox confines what the owner's rules relax only on macOS and Linux.
const CONFINED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

// --- Ask 1: `wc -l $(git ls-files)` -----------------------------------------------------------

/// Ask 1: the listing of tracked files expanded into `wc -l` names `.gitignore`. `may_change_git`
/// took the `.git` inside that name for the git folder, dropped the listing (#584), and the
/// unread substitution became `fs.read.outside` (90). Only the `.git` entry itself, or a word that
/// may expand to it, changes what git reads.
#[test]
fn ask_1_a_listing_that_names_gitignore_is_still_read() {
    let l = layout();
    let c = l.classify(asks::ASK1, true);
    assert_eq!(
        (c.action_id.as_str(), c.level),
        ("git.read", 1),
        "{:?}",
        parts(&c)
    );
    // Unsandboxed too: nothing here runs code.
    let c = l.classify(asks::ASK1, false);
    assert!(c.level <= 75, "{} {} {:?}", c.action_id, c.level, parts(&c));
    // A part that may change the git folder still drops the listing.
    let ctx = l.ctx(true);
    for line in [
        "rm -rf .git; wc -l $(git ls-files)",
        "mv .g* /tmp; wc -l $(git ls-files)",
        "rm -rf {.,}git; wc -l $(git ls-files)",
    ] {
        asks(&l, &ctx, line);
    }
}

// --- Asks 2-5: `perl -0pi` ----------------------------------------------------------------------

/// Asks 2-5 edit a project file with `perl -0pi -e` in an editing step: `-0` (read the whole file)
/// was not a listed option of the in-place form, so the line fell back to `shell.run` (85). #611's
/// strictness on `-C`, `-d`, `-D`, `-V` and in-place code stays.
#[test]
fn asks_2_to_5_perl_slurp_in_place_is_the_in_place_form() {
    let l = layout();
    for (n, ask) in [
        (2, asks::ASK2),
        (3, asks::ASK3),
        (4, asks::ASK4),
        (5, asks::ASK5),
    ] {
        within_dial(&l, n, ask);
    }
    let ctx = l.ctx(true);
    for line in [
        "perl -0pi -d -e 's/a/b/' src/ops.js",
        "perl -0pi -C -e 's/a/b/' src/ops.js",
        "perl -0pi -D1 -e 's/a/b/' src/ops.js",
        "perl -0pi -V src/ops.js",
        "perl -0pi -e 's/a/b/' /etc/hosts",
        "perl -0pi -e 's/a/b/' ~/.zshrc",
    ] {
        asks(&l, &ctx, line);
    }
}

// --- Write then read: asks 6, 7, 13 and 19 -----------------------------------------------------

/// Asks 6, 7, 13 (and 19 besides its governance word) edit tests with a script and run them:
/// the write-then-read floor (S1) held each at `shell.run` (85). Owner's rule: inside the
/// verified OS sandbox the floor never applies; without one it still protects.
#[test]
fn asks_6_7_13_19_write_then_read_floors_only_without_a_sandbox() {
    let l = layout();
    for (n, ask) in [
        (6, asks::ASK6),
        (7, asks::ASK7),
        (13, asks::ASK13),
        (19, asks::ASK19),
    ] {
        if CONFINED {
            within_dial(&l, n, ask);
        }
        let c = l.classify(ask, false);
        assert!(
            c.level >= 85,
            "ask {n} unsandboxed: {} {}",
            c.action_id,
            c.level
        );
    }
    // The write-then-read floor itself, with no code run (a link, a move): asks unsandboxed.
    let unsandboxed = l.ctx(false);
    for line in [
        "mv src/ops.js lnk; cat lnk",
        "echo x > \"$TMPDIR/o\"; mv src/cli.js \"$TMPDIR/o\"; cat \"$TMPDIR/o\"",
    ] {
        asks(&l, &unsandboxed, line);
    }
}

// --- Read-only steps: asks 8-12, 16-18 --------------------------------------------------------

/// Ask 8 compares two sorted outputs with `diff <(sort a) <(sort b)`: the process substitution's
/// pipe (`/dev/fd/63`) was read as a file outside the run (`fs.read.outside`, 90).
#[test]
fn ask_8_a_process_substitution_pipe_is_no_file() {
    let l = layout();
    within_dial(&l, 8, asks::ASK8);
    let ctx = l.ctx(true);
    // The commands inside are still classified on their own.
    asks(&l, &ctx, "diff <(cat ~/.ssh/id_rsa) <(sort a)");
    asks(&l, &ctx, "diff /etc/passwd <(sort a)");
}

/// Ask 9 sorts into a temp file with `sort -o`: an unlisted option. It is now `sort.output`, a
/// write that must land in the project or the run's scratch.
#[test]
fn ask_9_sort_into_a_temp_file_is_a_scratch_write() {
    let l = layout();
    within_dial(&l, 9, asks::ASK9);
    let ctx = l.ctx(true);
    asks(&l, &ctx, "sort a.txt -o /etc/hosts");
    asks(&l, &ctx, "sort a.txt -o ~/.zshrc");
}

/// Ask 10 writes the base's files into scratch and runs them there: the write-then-read floor.
#[test]
fn ask_10_base_files_written_to_scratch_then_run() {
    let l = layout();
    if CONFINED {
        within_dial(&l, 10, asks::ASK10);
    }
    assert!(l.classify(asks::ASK10, false).level >= 85);
}

/// Asks 11, 16 and 17 `cd "$TMPDIR" && …` and go back with `cd -` or `$OLDPWD`. `cd -` left
/// the folder unknown (an `echo` failed its when-fact, `npm run calc` its guard) and
/// `node x "$OLDPWD"` was a value that could pick the program's option (`shell.opaque`, 101).
/// The reader now knows `$OLDPWD` after a `cd` that surely runs and succeeds.
#[test]
fn asks_11_16_17_back_from_scratch_with_cd_minus_or_oldpwd() {
    let l = layout();
    for (n, ask) in [(11, asks::ASK11), (16, asks::ASK16), (17, asks::ASK17)] {
        if CONFINED {
            within_dial(&l, n, ask);
        } else {
            let c = l.classify(ask, true);
            assert!(c.level < 101, "ask {n}: {} {}", c.action_id, c.level);
        }
    }
    let ctx = l.ctx(true);
    // `$OLDPWD` the line did not set: the inherited value is not known.
    asks(&l, &ctx, "node -e 1 \"$OLDPWD\"");
    // A `cd` that may not run (in a branch, a function, after another part) sets nothing known.
    asks(
        &l,
        &ctx,
        "if false; then cd \"$TMPDIR\"; fi; node x.js \"$OLDPWD\"",
    );
    asks(&l, &ctx, "f() { cd \"$TMPDIR\"; }; node x.js \"$OLDPWD\"");
    asks(
        &l,
        &ctx,
        "cd \"$TMPDIR\" && OLDPWD=/etc; node x.js \"$OLDPWD\"",
    );
    // A `cd` into a folder that is not there may fail: `cd -` goes back to an unknown folder.
    asks(
        &l,
        &ctx,
        "cd \"$TMPDIR/nope\" && true; cd - >/dev/null; rm -rf src",
    );
}

/// Asks 12 and 18 start the app's server in the background, request it on loopback, and stop it
/// with `kill`. `kill $P` (`P=$!`) was `process.kill.other` (85) and `kill "$(cat pidfile)"` a
/// value that picks the program's option (101). Inside the verified macOS sandbox Seatbelt lets
/// a signal reach only processes in the same sandbox: whatever it is given, `kill` stops only what
/// the command started (`process.stop.own`, 25). Elsewhere it still asks.
#[test]
fn asks_12_18_kill_inside_the_sandbox_stops_only_its_own_server() {
    let l = layout();
    // The server the line itself starts, as the providers' listener check finds it.
    let served = |port| {
        let targets = [
            RunListenerTarget::Localhost(port),
            RunListenerTarget::V4(std::net::Ipv4Addr::LOCALHOST, port),
        ];
        l.ctx(true)
            .with_local_service_targets(targets.map(|t| (t, LocalServiceClass::Run)).to_vec())
            .with_run_listeners(targets.to_vec())
    };
    for (n, ask, port) in [(12, asks::ASK12, 3917), (18, asks::ASK18, 4791)] {
        let c = l.classify_in(&served(port), ask);
        let kill = c
            .part_decisions
            .iter()
            .find(|p| p.command == "kill")
            .unwrap();
        if cfg!(target_os = "macos") {
            assert_eq!(
                kill.action_id,
                "process.stop.own",
                "ask {n}: {:?}",
                parts(&c)
            );
            assert!(
                c.level <= 75,
                "ask {n}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        } else {
            assert!(kill.level > 75, "ask {n}: {:?}", parts(&c));
        }
        // Without a verified sandbox the kill reaches any process: it asks.
        let c = l.classify_in(&served(port).with_sandbox_verified(false), ask);
        assert!(
            c.level > 75,
            "ask {n} unsandboxed: {} {}",
            c.action_id,
            c.level
        );
    }
    let unsandboxed = l.ctx(false);
    for line in [
        "kill 4312",
        "kill -9 \"$(cat \"$TMPDIR/server.pid\")\"",
        "pkill node",
    ] {
        asks(&l, &unsandboxed, line);
    }
    // `pkill`/`killall` pick processes by name, not by what the sandbox lets them reach.
    asks(&l, &l.ctx(true), "pkill node");
    asks(&l, &l.ctx(true), "killall node");
}

// --- Asks 14, 15 ------------------------------------------------------------------------------

/// Ask 14: `grep -c . /dev/null` read `/dev/null` as a path outside the run.
#[test]
fn ask_14_grep_of_dev_null_is_a_read() {
    let l = layout();
    within_dial(&l, 14, asks::ASK14);
    asks(&l, &l.ctx(true), "grep -c . /dev/zero /etc/passwd");
}

/// Ask 15 extracts the run's base commit into scratch and tests it there: `git archive <base>`
/// allowed only `HEAD`, and `tar -x -C` was raised as an archive extraction. A full id of the
/// run's own commits is a run commit; `tar -x` into the run's scratch (one `-C`, inside it) is a
/// scratch write in the verified sandbox. Elsewhere both still ask.
#[test]
fn ask_15_the_run_base_extracted_into_scratch() {
    let l = layout();
    if CONFINED {
        within_dial(&l, 15, asks::ASK15);
    }
    let ctx = l.ctx(true);
    for line in [
        "git archive main | tar -x -C \"$TMPDIR/b\"",
        "git archive 0123456789abcdef0123456789abcdef01234567 | tar -x -C \"$TMPDIR/b\"",
        "git archive HEAD~3 | tar -x -C \"$TMPDIR/b\"",
        "git archive HEAD | tar -x -C src",
        "git archive HEAD | tar -x -C /tmp/elsewhere",
        "git archive HEAD | tar -x -C \"$TMPDIR/b\" -C /etc",
        "git archive HEAD | tar -xC /etc",
    ] {
        asks(&l, &ctx, line);
    }
    asks(&l, &l.ctx(false), &l.line(asks::ASK15));
}

// --- Asks 17 and 19: the governance word --------------------------------------------------------

/// Asks 17 and 19 run node code that calls `Object.keys(…)`: an interpreter beside a governance
/// keyword (`keys`) was read as a change to Tamma's governance (101). A keyword that is only a
/// property or method name (`x.keys`) is no argument to the interpreter.
#[test]
fn asks_17_19_a_method_named_keys_is_no_governance_change() {
    for ask in [asks::ASK17, asks::ASK19] {
        assert!(!is_governance_command(ask), "{ask}");
    }
    for line in [
        "tamma keys rotate",
        "node scripts/rotate.js keys",
        "python3 tool.py dial 100",
        "node -e \"require('./tamma').keys()\" keys",
    ] {
        assert!(is_governance_command(line), "{line}");
    }
}
