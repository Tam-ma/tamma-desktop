//! Benchmark run v0.1.51 `roombook-move` (dial 75, verified Seatbelt sandbox, write steps): the
//! eleven commands the run asked a person about, classified by the command map alone (no
//! approval policy), in the run's layout: the worktree and the scratch folder (`TMPDIR`) both
//! under Tamma's data home, and the scratch folder holding the thousands of `roombook-*` folders
//! the run's repeated test runs left there.
//!
//! The store keeps each command only as its redacted line plus the audited parts, so each line
//! below is rebuilt to the same shape (`ACT.TOOL.STARTED` `command` and `DECISION.AUDIT.MADE`
//! `shape.parts`). See `crates/tamma-providers/tests/roombook_v0151_commands.rs` for the
//! seq/class table and the same lines through the live approval policy.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;
#[path = "support/walk_budget.rs"]
mod walk_budget;

use std::path::PathBuf;

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

struct Layout {
    /// The test's own environment: none of this process's variables (`foreign_env`).
    _env: HermeticEnv,
    _tmp: tempfile::TempDir,
    home: PathBuf,
    state: PathBuf,
    wt: PathBuf,
    scratch: PathBuf,
}

/// The run's folders. `run_dirs` empty folders named as the run's own test runs named theirs
/// (`roombook-<n>`) sit in the scratch folder beside the agent's output files.
fn layout(run_dirs: usize) -> Layout {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let state = home.join(".tamma-bench/h/u1roombook-move1");
    let wt = state.join("worktrees/954549f4f34b49d5");
    let scratch = state.join("worktrees/scratch/01a25064-2ebe-7738");
    for d in [wt.join("test"), wt.join("src"), scratch.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    // A linked worktree's `.git` is a file.
    std::fs::write(wt.join(".git"), "gitdir: /elsewhere/.git/worktrees/rb\n").unwrap();
    for f in [
        "test/move.test.js",
        "test/a.test.js",
        "test/b.test.js",
        "test/c.test.js",
        "src/move.js",
        "SPEC.md",
        "package.json",
        ".env",
    ] {
        std::fs::write(wt.join(f), "x\n").unwrap();
    }
    for f in ["sa1.txt", "sa2.txt", "sa3.txt", "run.txt"] {
        std::fs::write(scratch.join(f), "ok 1\n").unwrap();
    }
    for n in 0..run_dirs {
        std::fs::create_dir(scratch.join(format!("roombook-{n}"))).unwrap();
    }
    Layout {
        _env: hermetic_env(&[]),
        _tmp: tmp,
        home,
        state,
        wt,
        scratch,
    }
}

fn ctx(l: &Layout, sandbox_verified: bool) -> MatchContext {
    walk_budget::for_run(&l.wt)
        .with_cwd(&l.wt)
        .with_home_dir(&l.home)
        .with_state_root(&l.state)
        .with_scratch_root(&l.scratch)
        .with_test_commands(vec![
            vec!["npm".into(), "test".into()],
            vec!["npm".into(), "run".into(), "test".into()],
            vec!["npm".into(), "run".into(), "lint".into()],
        ])
        .with_sandbox_verified(sandbox_verified)
        .with_log_fallbacks(false)
}

fn classification(l: &Layout, line: &str, sandbox_verified: bool) -> Classification {
    // `$TMPDIR` is left for the reader to expand to the scratch folder: a literal Windows path
    // (`\\?\C:\…`) does not lex as a POSIX shell word.
    let cmd = line.to_owned();
    classify_call_with_map(
        shipped_matrix(),
        &ctx(l, sandbox_verified),
        &ToolCall::Bash { command: cmd },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

/// `(action_id, level)` of the whole command at the run's sandbox state (verified).
fn classify(l: &Layout, line: &str) -> (String, u8) {
    let c = classification(l, line, true);
    (c.action_id, c.level)
}

// The eleven asks, rebuilt (see the providers test for seq numbers and recorded parts).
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

/// The scratch folder of the run held about 9,450 `roombook-*` folders; 3,000 is past the
/// 2,048 path evaluations one classification may spend.
const RUN_DIRS: usize = 3_000;

// ---------------------------------------------------------------------------------------------
// Asks 1-3: `perl -pi -e` on files of the checkout (recorded `shell.run` 85, `map.unlisted_option`).
// ---------------------------------------------------------------------------------------------

/// `perl -pi -e CODE FILE` is the inline code `perl -e` already runs at `shell.run.local` (40),
/// editing files of the checkout: `perl.inplace.eval`.
#[test]
fn asks_1_to_3_perl_in_place_on_checkout_files_runs_as_inline_code() {
    let l = layout(0);
    for line in [
        "perl -pi -e 's/a/b/' test/move.test.js",
        "perl -i -pe 's/a/b/' test/a.test.js test/b.test.js",
        "perl -e 's/a/b/' -pi test/move.test.js",
    ] {
        let c = classification(&l, line, true);
        assert_eq!(
            (c.action_id.as_str(), c.level, c.matched_form_id.as_deref()),
            ("shell.run.local", 40, Some("perl.inplace.eval")),
            "{line}"
        );
    }
    for line in [ASK1, ASK2, ASK3] {
        let (action, level) = classify(&l, line);
        assert!(level <= 40, "{line}\n  got {action} {level}");
    }
}

/// The in-place edit stays where it was for anything but files of the checkout, a plain `-i`,
/// and a verified sandbox.
#[test]
fn perl_in_place_outside_the_checkout_on_a_secret_or_with_a_suffix_still_asks() {
    let l = layout(0);
    for (line, want) in [
        ("perl -pi -e 's/a/b/' ~/.zshrc", ("fs.write.outside", 101)),
        ("perl -pi -e 's/a/b/' /etc/hosts", ("fs.write.outside", 101)),
        (
            "perl -pi -e 's/a/b/' test/move.test.js ~/.zshrc",
            ("fs.write.outside", 101),
        ),
        ("perl -pi -e 's/a/b/' .env", ("fs.read.secrets", 101)),
        // No file: perl edits nothing in place and reads standard input.
        ("perl -pi -e 's/a/b/'", ("shell.run", 85)),
        // `-pie` is `-p -ie`: `e` is a backup suffix, and the code is a file name.
        ("perl -pie 's/a/b/' test/move.test.js", ("shell.run", 85)),
        (
            "perl -i.bak -pe 's/a/b/' test/move.test.js",
            ("shell.run", 85),
        ),
    ] {
        let (action, level) = classify(&l, line);
        assert_eq!((action.as_str(), level), want, "{line}");
    }
    // `-F` never takes the next word: a suffix or an unlisted option after it is read as one.
    for line in [
        "perl -pi -F -i.bak -e 's/a/b/' test/move.test.js",
        "perl -pi -F -i/tmp/* -e 's/a/b/' test/move.test.js",
        "perl -pi -F -MPOSIX -e 's/a/b/' test/move.test.js",
        "perl -pi -F -I/tmp -e 's/a/b/' test/move.test.js",
    ] {
        let (action, level) = classify(&l, line);
        assert!(level >= 85, "{line}\n  got {action} {level}");
    }
    // Code attached to `-e`, or after `-E` in a cluster, is not a file: the file after it is.
    for line in [
        "perl -pi -eprint ~/.zshrc",
        "perl -pi -pE's/a/b/' ~/.zshrc",
        "perl -pi -E 's/a/b/' ~/.zshrc",
        "perl -i -pes/a/b/ test/move.test.js ~/.zshrc",
        // `-C`/`-d`/`-D`/`-V` read the rest of their word, never the next one.
        "perl -pi -e 's/a/b/' -CI ~/.zshrc",
        "perl -pi -e 's/a/b/' -CE ~/.zshrc",
        "perl -pi -e 's/a/b/' -Dm ~/.zshrc",
        // A bare `-V` or `-d`/`-dt` is a flag: the word goes on to `-e` and its code.
        "perl -pi -Ves/a/b/ ~/.zshrc",
        "perl -pi -des/a/b/ ~/.zshrc",
        "perl -pi -dtes/a/b/ ~/.zshrc",
        // `-V:…` and `-d:…` read the rest of their word.
        "perl -pi -e 's/a/b/' -V:I ~/.zshrc",
        "perl -pi -e 's/a/b/' -d:I ~/.zshrc",
        // No switch after the first operand or `-`: a later `-e` is a file name.
        "perl -pi -e 's/a/b/' test/move.test.js -e ~/.zshrc",
        "perl -pi script.pl -e ~/.zshrc",
        "perl -pi - -e ~/.zshrc",
    ] {
        let (action, level) = classify(&l, line);
        assert_eq!(
            (action.as_str(), level),
            ("fs.write.outside", 101),
            "{line}"
        );
    }
    // `.git` is never a file of the checkout to edit.
    let (action, level) = classify(&l, "perl -pi -e 's/a/b/' .git/config");
    assert!(level >= 90, "{action} {level}");
    // Code on several lines is held as a script (#320).
    let (action, level) = classify(&l, "perl -i -pe \"\ns/a/b/\" test/move.test.js");
    assert!(level >= 85, "{action} {level}");
    // Without a verified sandbox, inline code asks as a script does (H6).
    let c = classification(&l, "perl -pi -e 's/a/b/' test/move.test.js", false);
    assert!(c.level >= 85, "{} {}", c.action_id, c.level);
}

// ---------------------------------------------------------------------------------------------
// Ask 4: `awk '!seen[$0]++'` (recorded `shell.run` 85, `map.positional_kind_failed`).
// ---------------------------------------------------------------------------------------------

/// An element of the program's own array (`seen[$0]`) is the dedupe idiom: a read.
#[test]
fn ask_4_awk_dedupe_on_a_user_array_is_a_read() {
    let l = layout(0);
    assert_eq!(classify(&l, ASK4), ("fs.read".to_owned(), 0));
    for prog in [
        "'!seen[$0]++'",
        "'{n[$1]++} END {print n[\"a\"]}' SPEC.md",
        "'{c[$1] += 1}' SPEC.md",
        "'{k[$1, $2] = 1; print k[$1, $2]}' SPEC.md",
    ] {
        let line = format!("awk {prog}");
        assert_eq!(classify(&l, &line), ("fs.read".to_owned(), 0), "{line}");
    }
}

/// Built-in arrays, `delete`, `in`, calls in a subscript and redirections stay refused.
#[test]
fn awk_arrays_never_reach_built_ins_files_or_commands() {
    let l = layout(0);
    // A heredoc's output with `IFS` changed is not known either: `aax/etc/passwd` splits on `x`.
    let (action, level) = classify(&l, "IFS=x; cat $(cat <<'EOF'\naax/etc/passwd\nEOF\n)");
    assert!(level >= 90, "{action} {level}");
    for line in [
        "awk 'BEGIN{print ENVIRON[\"HOME\"]}'",
        "awk '{ARGV[1]=\"..\"}' SPEC.md",
        "awk 'BEGIN{print PROCINFO[\"pid\"]}'",
        "awk '{print SYMTAB[\"x\"]}'",
        "awk '{delete a[$0]}'",
        "awk '(k in seen)'",
        "awk '{print a[system(\"id\")]}'",
        "awk '{a[getline]++}'",
        "awk '{print a[$0] | \"sh\"}'",
    ] {
        let (action, level) = classify(&l, line);
        assert!(level >= 85, "{line}\n  got {action} {level}");
    }
    for line in [
        "awk '{a[$0] > \"/tmp/x\"}'",
        "awk '{print a[$0] > \"/tmp/x\"}'",
    ] {
        let (action, level) = classify(&l, line);
        assert_eq!(
            (action.as_str(), level),
            ("fs.write.outside", 101),
            "{line}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Ask 5: `printf '%s\n' '' …` (recorded `shell.run` 85, `map.positional_kind_failed`).
// ---------------------------------------------------------------------------------------------

/// An empty argument to `printf` (or `echo`) prints an empty line: the append is a write in
/// the checkout.
#[test]
fn ask_5_printf_of_empty_lines_appended_to_the_spec_is_a_write() {
    let l = layout(0);
    assert_eq!(classify(&l, ASK5), ("fs.write".to_owned(), 25));
    assert_eq!(
        classify(&l, "echo '' >> SPEC.md"),
        ("fs.write".to_owned(), 25)
    );
    assert_eq!(
        classify(&l, "printf '%s\\n' '' x"),
        ("fs.read".to_owned(), 0)
    );
}

#[test]
fn printf_options_outside_writes_and_piped_text_still_ask() {
    let l = layout(0);
    for (line, want) in [
        ("printf -v PATH x", ("shell.run", 85)),
        ("printf ''", ("shell.run", 85)),
        ("printf x >> /etc/passwd", ("fs.write.outside", 101)),
        ("printf '%s\\n' '' x >> ~/.zshrc", ("fs.write.outside", 101)),
    ] {
        let (action, level) = classify(&l, line);
        assert_eq!((action.as_str(), level), want, "{line}");
    }
    // Text piped to a shell is read as the script it is.
    let (action, level) = classify(&l, "printf '%s\\n' '' 'rm -rf ~' | sh");
    assert_eq!(level, 101, "{action}");
}

// ---------------------------------------------------------------------------------------------
// Asks 6-10: globs over a scratch folder full of earlier runs' folders (recorded `unknown` 101;
// `shell.oversize` 101 on v0.1.52).
// ---------------------------------------------------------------------------------------------

/// `$TMPDIR/sa*.txt` matches three files. The 3,000 folders it does not match are listed, not
/// judged: they no longer spend the 2,048 path evaluations of one classification.
#[test]
fn ask_7_a_glob_that_matches_three_files_beside_3000_folders_is_a_read() {
    let l = layout(RUN_DIRS);
    assert_eq!(classify(&l, ASK7), ("fs.read".to_owned(), 0));
    // The same with the run's ~9,450 folders' worth of listing, twice over.
    assert_eq!(
        classify(
            &l,
            "grep -c ok $TMPDIR/sa*.txt $TMPDIR/run*.txt $TMPDIR/s*.txt"
        ),
        ("fs.read".to_owned(), 0)
    );
}

/// Asks 8 and 10 run the confirmed test command into scratch, then read what it wrote: the
/// check's reading (`test.run`, 30). Ask 10 also counts with `$(seq 1 3)`.
#[test]
fn asks_8_and_10_the_confirmed_check_into_scratch_then_its_output_runs() {
    let l = layout(RUN_DIRS);
    for line in [ASK8, ASK10] {
        // Only on macOS and Linux is the verified sandbox proven to confine the check's
        // redirect (`run_private_temp.rs`); elsewhere the write-then-read floor stays.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let want = ("test.run".to_owned(), 30);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let want = ("shell.run".to_owned(), 85);
        assert_eq!(classify(&l, line), want, "{line}");
    }
}

/// Asks 6 and 9 run `node --test` (code the agent picks, not the confirmed check) and then
/// read its output files. They are no longer unreadable (101): the glob and the `seq` loop read.
/// Inside the verified sandbox the write-then-read floor no longer applies (owner's rule,
/// gridcalc v0.1.54, docs/spec/SHELL-WRITE-THEN-READ.md), so they run within the dial; with no
/// sandbox the floor stays and they ask at `shell.run` (85).
#[test]
fn asks_6_and_9_code_then_a_read_of_its_output_floor_only_without_a_sandbox() {
    let l = layout(RUN_DIRS);
    for line in [ASK6, ASK9] {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let c = classification(&l, line, true);
            assert!(c.level <= 40, "{line}: {} {}", c.action_id, c.level);
            assert!(
                c.part_decisions
                    .iter()
                    .all(|p| p.reason != "map.s1_write_then_read" && p.level <= 40),
                "{line}: {:?}",
                c.part_decisions
            );
        }
        let c = classification(&l, line, false);
        assert!(c.level >= 85, "{line}: {} {}", c.action_id, c.level);
    }
}

/// A glob that matches more entries than one classification judges still fails closed.
#[test]
fn a_glob_matching_thousands_of_entries_is_still_oversize() {
    let l = layout(RUN_DIRS);
    assert_eq!(
        classify(&l, "ls -d $TMPDIR/roombook-*"),
        ("shell.oversize".to_owned(), 101)
    );
}

/// The listing itself is bounded: a folder with more than 65,536 entries fails closed even
/// when the glob matches none of them.
#[test]
fn a_glob_over_a_folder_past_the_listing_cap_is_oversize() {
    let l = layout(0);
    let big = l.scratch.join("big");
    std::fs::create_dir(&big).unwrap();
    for n in 0..66_000 {
        std::fs::File::create(big.join(format!("f{n}"))).unwrap();
    }
    assert_eq!(
        classify(&l, "grep -c ok $TMPDIR/big/sa*.txt"),
        ("shell.oversize".to_owned(), 101)
    );
}

// ---------------------------------------------------------------------------------------------
// `$(seq …)` in a loop list (asks 6, 9, 10: recorded `fs.write.outside` before #609's reader).
// ---------------------------------------------------------------------------------------------

/// The `echo` parts of the classification: one per pass of the loop.
fn echo_parts(c: &Classification) -> usize {
    c.part_decisions
        .iter()
        .filter(|p| p.command == "echo")
        .count()
}

/// `for i in $(seq 1 3)` is the loop over `1 2 3`: three passes, each writing a file of
/// scratch.
#[test]
fn a_seq_loop_counts_its_words() {
    let l = layout(0);
    let c = classification(
        &l,
        "for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        true,
    );
    assert_eq!((c.action_id.as_str(), c.level), ("fs.write", 25));
    assert_eq!(echo_parts(&c), 3, "{:?}", c.part_decisions);
    for line in [
        "for i in $(seq 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1 2 5); do echo hi > $TMPDIR/q-$i.txt; done",
    ] {
        let c = classification(&l, line, true);
        assert_eq!((c.action_id.as_str(), c.level), ("fs.write", 25), "{line}");
        assert_eq!(echo_parts(&c), 3, "{line}");
    }
    // In quotes it is one word: one pass.
    let c = classification(
        &l,
        "for i in \"$(seq 1 3)\"; do echo hi > \"$TMPDIR/q-$i.txt\"; done",
        true,
    );
    assert_eq!(echo_parts(&c), 1, "{:?}", c.part_decisions);
}

/// Anything but a short count of plain integers by a `seq` the script left alone is a value
/// not known here, and a write to a path built from it is outside.
#[test]
fn a_seq_that_is_long_redefined_or_split_otherwise_is_not_known() {
    let l = layout(0);
    for line in [
        // With `IFS` changed even an output with no space splits where the reader cannot see.
        "IFS=2; for i in $(seq 123 123); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1 1000); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq -w 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1 0 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 01 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1.5 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "IFS=:; for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "seq() { echo /etc/passwd; }; for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1 3 | tr 1 /); do echo hi > $TMPDIR/q-$i.txt; done",
        "for i in $(seq 1 3); do echo hi > /etc/q-$i; done",
    ] {
        let (action, level) = classify(&l, line);
        assert_eq!(
            (action.as_str(), level),
            ("fs.write.outside", 101),
            "{line}"
        );
    }
    // A changed `PATH` may make `seq` any program.
    let (action, level) = classify(
        &l,
        "PATH=/tmp:$PATH; for i in $(seq 1 3); do echo hi > $TMPDIR/q-$i.txt; done",
    );
    assert_eq!(level, 101, "{action}");
}

// ---------------------------------------------------------------------------------------------
// Ask 11: `ps` (recorded `fs.read.outside` 90). Right, kept.
// ---------------------------------------------------------------------------------------------

/// A process list shows other programs' command lines on the host: a read outside (90), which
/// asks at dial 75. This PR does not change it.
#[test]
fn ask_11_a_process_list_is_a_read_outside() {
    let l = layout(0);
    assert_eq!(classify(&l, ASK11), ("fs.read.outside".to_owned(), 90));
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
