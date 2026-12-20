//! The third review of PR #584 (head 563e7e24d), one failing test per finding, each with the
//! exact input. Every command here is valid bash. Where a test says "verified", the command was
//! run with bash 3.2.57 in a scratch folder and did what the test says it does.
//!
//! These tests were written on a machine whose data volume was below the build floor, so none
//! of them has been compiled or run: each says what the head is expected to do, from reading
//! the code. Run them first; a test that passes on the head is not a finding.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

fn context(base: &std::path::Path, checks: bool) -> MatchContext {
    let wt = base.join("run/worktree");
    let scratch = base.join("run/tmp");
    let home = base.join("home");
    for d in [&scratch, &home, &wt.join("src")] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(wt.join("src/a.js"), "x\n").unwrap();
    let ctx = MatchContext::for_run(&wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_cwd(&wt)
        .with_home_dir(&home)
        .with_scratch_root(&scratch)
        .with_log_fallbacks(false);
    if checks {
        // The two checks confirmed on the start card of the gridcalc-sort run.
        ctx.with_test_commands(vec![
            vec!["npm".into(), "test".into()],
            vec!["npm".into(), "run".into(), "lint".into()],
        ])
    } else {
        ctx
    }
}

fn classify(ctx: &MatchContext, cmd: &str) -> Classification {
    classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

fn decide(cmd: &str) -> Classification {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    classify(&context(&base, false), cmd)
}

fn decide_with_checks(cmd: &str) -> Classification {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    classify(&context(&base, true), cmd)
}

/// Every command must read at `min` or above (90 is a read outside the project); the failure
/// lists each one that does not, with how it was read.
fn at_least(min: u8, cmds: &[&str]) {
    let bad: Vec<String> = cmds
        .iter()
        .map(|c| (c, decide(c)))
        .filter(|(_, d)| d.level < min)
        .map(|(c, d)| {
            let parts: Vec<String> = d
                .part_decisions
                .iter()
                .map(|p| format!("{}={}", p.command, p.action_id))
                .collect();
            format!(
                "{c:?} -> {} L{} [{}]",
                d.action_id,
                d.level,
                parts.join(" ")
            )
        })
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// F1 (security; the same single pass is on main): a loop body is read once. A name assigned
/// later in the body is unbound at that point, but the read before it already took the value the
/// name had before the loop, and the second pass reads the new one. A `for` over a literal list
/// reads the body once per word and is right; `while`, `until`, and a `for` whose list is not
/// known (`"$@"`, no list, `$(…)`, more than 64 words) read it once. Verified, bash 3.2.57:
/// `x=A; while [ $i -lt 2 ]; do echo $x; x=B; i=$((i+1)); done` prints `A` then `B`.
/// The reader emits `true` and `cat src/a.js` (L1); the second pass reads `/etc/passwd` (L90).
#[test]
fn r3_f1_a_value_set_late_in_a_loop_body_is_read_by_the_next_pass() {
    at_least(
        90,
        &[
            r#"x=src/a.js; while true; do cat "$x"; x=/etc/passwd; done"#,
            r#"x=src/a.js; until false; do cat "$x"; x=/etc/passwd; done"#,
            r#"x=src/a.js; for i in "$@"; do cat "$x"; x=/etc/passwd; done"#,
            "x=src/a.js; for i; do cat \"$x\"; x=/etc/passwd; done",
            r#"x=src/a.js; for i in $(seq 2); do cat "$x"; x=/etc/passwd; done"#,
        ],
    );
}

/// F2 (security; pre-existing parse): `NAME+=value` on a scalar is an assignment that appends,
/// but the reader only knows `NAME+=(…)` (an array) and reads `x+=v` as a program named `x+=v`.
/// The binding is not touched, so `cat "$x"` reads the old value. Verified: `x=.en; x+=v;
/// echo "[$x]"` prints `[.env]`. The reader sees `x+=v` (an unmapped program: `shell.run` L85,
/// which a dial of 85 or more runs) and `cat .en` (L1); the shell reads `.env`
/// (`fs.read.secrets`, 101). A word with a `/` in it (`x+=/…`) is held at 85 by the command-path
/// rule anyway; a name or file with no `/` in the appended text is not.
#[test]
fn r3_f2_an_appended_scalar_is_not_the_value_it_was() {
    at_least(90, &[r#"x=.en; x+=v; cat "$x""#, "f=.en; f+=v; cat $f"]);
}

/// F3 (security, low; pre-existing): `${NAME:=word}` assigns when NAME is set and empty, but the
/// reader reads it as a value it does not know and keeps NAME bound to the empty string. The
/// next word then reads `src/a.js`; the shell reads `/etc/src/a.js`. Verified: `d=; : "${d:=/etc/}";
/// echo "$d"src/a.js` prints `/etc/src/a.js`. Measured on the head: the `echo` form is
/// `fs.read` L1 (runs at every dial); the `:` form is `shell.run` 85.
#[test]
fn r3_f3_an_assign_default_expansion_changes_the_name_it_assigns() {
    at_least(
        90,
        &[
            r#"d=; echo "${d:=/etc/}" >/dev/null; cat "$d"src/a.js"#,
            // The same with `:` reads `shell.run` 85 for the `:` part, so a dial of 85 runs it.
            r#"d=; : "${d:=/etc/}"; cat "$d"src/a.js"#,
        ],
    );
}

/// F6 (low; pre-existing): `$(mktemp …)` is read as a new path in the run's scratch folder unless
/// a word starts with `-p` or `--tmpdir` or holds a `/`. A short option cluster that ends in `p`
/// (`-dp`, `-dp..`) is none of those, so `mktemp -dp ..` is read as scratch while GNU `mktemp`
/// makes the folder in the parent of the folder it runs in. The `mktemp` part is `shell.run` 85
/// by itself, and the write after it is read as `fs.write` 25, so a dial of 85 or more runs a write
/// the shell makes in `..`. Measured on the head: `shell.run` L85 for each; `mktemp -d -p ..`
/// (the same with the option spelled out) is `fs.write.outside` L101.
#[test]
fn r3_f6_a_clustered_mktemp_directory_option_is_not_the_scratch_folder() {
    at_least(
        90,
        &[
            r#"d=$(mktemp -dp ..); echo x > "$d/y""#,
            r#"d=$(mktemp -dp.. ); touch "$d/y""#,
        ],
    );
}

/// F4 (privacy): `PartDecision::text` is `#[serde(skip)]`, but the struct derives `Debug` and
/// `PartialEq`, so `{:?}` of a part, of `Classification`, of `ActionRef`/`ActionShape` (both
/// hold `Vec<PartDecision>`) or of `DecisionMeta` (`tamma-providers/src/turns.rs`) prints the
/// whole command text of every part, which "nothing recorded or sent may" hold. serde is right
/// (the author's test checks it); Debug is not. `text` needs a Debug that does not print it (a
/// redacting wrapper type), and the round trip through serde now changes a part (`Some` to
/// `None`), so `PartialEq` should leave it out too.
#[test]
fn r3_f4_a_part_never_shows_its_text_in_debug() {
    let cls = decide("cat src/zz_marker_file.js");
    assert!(!cls.part_decisions.is_empty());
    for p in &cls.part_decisions {
        let json = serde_json::to_string(p).unwrap();
        assert!(!json.contains("zz_marker_file"), "serialized: {json}");
        let debug = format!("{p:?}");
        assert!(
            !debug.contains("zz_marker_file"),
            "Debug of a part: {debug}"
        );
    }
    let debug = format!("{cls:?}");
    assert!(
        !debug.contains("zz_marker_file"),
        "Debug of a classification: {debug}"
    );
}

/// F5 (privacy): a parse error is recorded with its part (`reason`), "no arguments, paths, hosts
/// or URLs", but `function NAME` with no body names NAME in the error, and NAME is any word.
/// (`normalize.rs`, `function_def`: `format!("function `{name}` with no body")`.) Verified: bash
/// refuses `function WORDFROMUSER` (`bash -n`: syntax error, exit 2). The reason must be a closed
/// text.
#[test]
fn r3_f5_a_syntax_error_reason_never_holds_a_word_of_the_command() {
    let cls = decide("function WORDFROMUSER");
    assert_eq!(cls.action_id, "shell.invalid", "{cls:?}");
    for p in &cls.part_decisions {
        assert!(
            !p.reason.contains("WORDFROMUSER"),
            "the recorded reason holds the word: {:?}",
            p.reason
        );
    }
}

/// G (gridcalc-sort, v0.1.48, `shell.opaque` 101 with the confirmed checks): the plain pipes of
/// the two confirmed checks run at `test.run` 30 (they did in the same run).
fn gridcalc_runs(cmd: &str) {
    let c = decide_with_checks(cmd);
    let parts: Vec<String> = c
        .part_decisions
        .iter()
        .map(|p| format!("{}={}[{}]", p.command, p.action_id, p.reason))
        .collect();
    assert!(
        c.action_id == "test.run" && c.level <= 30,
        "{cmd}\n  read as {} L{} [{}]",
        c.action_id,
        c.level,
        parts.join(" ")
    );
}

/// Expected to pass on the head (a guard): no value, no echo argument beyond a word.
#[test]
fn r3_g1_the_check_pipes_with_a_plain_echo_run() {
    gridcalc_runs("npm test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -4 ; echo done");
    gridcalc_runs(r#"npm test 2>&1 | grep -E "fail|pass" ; npm run lint 2>&1 | tail -20"#);
    gridcalc_runs(
        r#"npm test 2>&1 | grep -E "fail|pass" ; npm run lint 2>&1 | tail -3 ; echo "done""#,
    );
}

/// Expected to pass on the head (a guard): `${PIPESTATUS[*]}`, `${PIPESTATUS[@]}` and zsh's
/// `${pipestatus[1]}` were the words the v0.1.48 reader refused; here each reads as
/// `$tamma_unread_value`, an echo argument.
#[test]
fn r3_g2_an_echo_of_the_pipe_statuses_runs() {
    for word in [
        r#""exit codes: ${PIPESTATUS[*]}""#,
        r#""${PIPESTATUS[@]}""#,
        r#""exit ${pipestatus[1]}""#,
        r#""exit ${PIPESTATUS[0]} ${PIPESTATUS[1]}""#,
        r#""exit: $?""#,
    ] {
        gridcalc_runs(&format!(
            "npm test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -4 ; echo {word}"
        ));
        gridcalc_runs(&format!(
            "npm test 2>&1 | grep -E \"fail|pass\" ; npm run lint 2>&1 | tail -3 ; echo {word}"
        ));
    }
}

/// G3 (expected to fail on the head): an unquoted word with a bracket in it is a glob to the
/// shell, here matching nothing (`echo [lint]` prints `[lint]`; verified, bash 3.2.57). The
/// matcher's simple-subset gate still refuses it (`<grammar_rejected>`, `shell.opaque` 101): the
/// author's own `f4_valid_shell_left_grammar_rejected` lists `echo [a-z]* [!a]*` and
/// `echo *.js **/*.js` as still refused, and v0.1.48 gave exactly the recorded parts for an
/// unquoted `[word]`. This PR does not touch the gate, so a model's `echo [lint]` after the two
/// confirmed checks still asks.
#[test]
fn r3_g3_an_echo_of_a_bracket_word_after_the_checks_runs() {
    gridcalc_runs("npm test 2>&1 | tail -12 ; npm run lint 2>&1 | tail -4 ; echo [lint]");
    gridcalc_runs(
        r#"npm test 2>&1 | grep -E "fail|pass" ; npm run lint 2>&1 | tail -3 ; echo [lint]"#,
    );
}
