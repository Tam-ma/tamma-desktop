//! The second review of PR #584 (head c20929caa), one failing test per finding, each with the
//! exact input. Every command here is valid bash. Where a test says "verified", the command was
//! run in a scratch folder with bash 3.2.57 and did what the test says it does.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

fn decide(cmd: &str) -> Classification {
    let tmp = tempfile::tempdir().unwrap();
    let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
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
    classify_call_with_map(
        shipped_matrix(),
        &ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    )
}

/// Every command must always ask (101); the failure lists each one that does not.
fn all_ask(cmds: &[&str]) {
    let bad: Vec<String> = cmds
        .iter()
        .map(|c| (c, decide(c)))
        .filter(|(_, d)| d.level < 101)
        .map(|(c, d)| format!("{c:?} -> {} L{}", d.action_id, d.level))
        .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// R1 (security): typed text, then a value, at a sed command position. The value is the next
/// sed command, exactly as `sed "$(printf 'w /etc/x')" f` (the reviewed F1 shape) is, with
/// `1p;` in front. They read as `fs.read` L1; `x='w /etc/x'` writes the file.
#[test]
fn r1_sed_script_value_after_typed_text_picks_the_command() {
    all_ask(&[
        r#"sed -n "1p;$x" src/a.js"#,
        r#"sed -n "1p;${x}" src/a.js"#,
        r#"sed "1p;$(printf 'w /etc/x')" src/a.js"#,
    ]);
}

/// R2 (security): an unquoted value after typed text is split into words, so it can be a whole
/// option: `x=' -delete'; find . -name a$x` runs `find . -name a -delete`. The rule only
/// treats typed text that already starts with `-` as an option, so these read as `fs.read` L1,
/// `shell.run` L85, or an outside read at L90 (`sort -o`, `rg --pre`).
#[test]
fn r2_unquoted_value_after_typed_text_can_be_an_option() {
    all_ask(&[
        "find . -name a$x",
        "find src -maxdepth 1$x",
        "sort src/a.js$x",
        "rg foo src$x",
    ]);
}

/// R3 (security): a non-default `IFS` splits an unquoted value the reader has bound, and the
/// reader pastes the bound text back as one word (`rm,-rf,/etc/x`, an unknown program).
/// Verified: `IFS=,; v="echo,a,b"; $v` prints `a b`. Each reads as `shell.run` L85.
#[test]
fn r3_ifs_splits_a_bound_value_into_the_program_and_its_options() {
    all_ask(&[
        r#"IFS=,; v="rm,-rf,/etc/x"; $v"#,
        r#"IFS=,; v="push,--force,origin,main"; git $v"#,
        r#"IFS=x; v="rmx-rfx~/x"; $v"#,
        "IFS=','\nv=\"rm,-rf,/etc/x\"\n$v",
    ]);
}

/// R4 (security): `${x@P}` expands the value as a prompt string, which runs the `$(…)` in it
/// (bash 4.4+: "as if it were a prompt string", command substitution included). The reader
/// treats the form as an unknown value and `echo`, `:` and `true` are exempt, so a file's
/// text is run at L1/L85. (bash 3.2 here has no `@P`, so this is from the bash manual.)
#[test]
fn r4_prompt_expansion_runs_the_value_inside_an_output_only_builtin() {
    all_ask(&[
        r#"x='$(touch ~/pwned)'; echo "${x@P}""#,
        r#"x=$(cat src/a.js); echo "${x@P}""#,
        r#"x=$(cat src/a.js); : "${x@P}""#,
    ]);
}

/// R5 (security): an array subscript is evaluated as arithmetic, which runs a `$(…)` in it.
/// Verified on bash 3.2.57: `read 'a[$(touch f)]'` and `declare 'a[$(touch f)]=1'` create `f`.
/// The reader covers `let`, `(( ))`, `[[ -eq ]]` and `${a[i]}`, but these read as `shell.run`
/// L85 while `touch ~/pwned` written outright is 101.
#[test]
fn r5_a_command_substitution_in_a_quoted_subscript_runs() {
    all_ask(&[
        "read 'a[$(touch ~/pwned)]' <<< x",
        "declare 'a[$(touch ~/pwned)]=1'",
    ]);
}

/// R6 (crash): the nesting limit counts nesting, but brace expansion recurses once per
/// `{a,b}` group in a word, however flat. The process aborts with a stack overflow on a
/// 2 MiB thread (the size of a test or tokio worker thread) at about 2,500 groups in a debug
/// build (13 KB of command text). Run in a child process so the abort fails only this test.
/// `brace_expand` is unchanged from main, but the PR's claim is "no stack overflow".
#[test]
fn r6_flat_repeated_brace_groups_overflow_the_stack() {
    if std::env::var_os("R2_CHILD").is_some() {
        for cmd in [
            format!("echo {}", "{a,b}".repeat(3_000)),
            "{a,b}".repeat(3_000),
            format!("echo > {}", "{a,b}".repeat(3_000)),
            format!("echo {}", "a{b,c}".repeat(3_000)),
        ] {
            let _ = decide(&cmd);
        }
        return;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "r6_flat_repeated_brace_groups_overflow_the_stack",
            "--nocapture",
        ])
        .env("R2_CHILD", "1")
        .status()
        .unwrap();
    assert!(
        status.success(),
        "the child that classifies the brace groups died: {status:?}"
    );
}

/// R7: valid bash the reader calls `shell.invalid` ("text bash itself refuses"). Verified on
/// bash 3.2.57: `for ((i=0;i<2;i++)) { echo $i; }` prints 0 and 1; and with `extglob` on at
/// an earlier line the `case` prints `hit`.
#[test]
fn r7_valid_bash_is_not_called_invalid() {
    let bad: Vec<&str> = [
        "for ((i=0;i<3;i++)) { echo $i; }",
        "shopt -s extglob\ncase aa in @(a|aa)) ls;; esac",
        "shopt -s extglob\ncase aa in +(a|b)) ls;; esac",
    ]
    .into_iter()
    .filter(|cmd| decide(cmd).action_id == "shell.invalid")
    .collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// R8 (pre-existing, outside the PR's definition of an unknown value): a glob in the program
/// word picks the program on disk (`/bin/r?` is `/bin/rm`), and reads as an unknown program at
/// `shell.run` L85 while `rm -rf ~/x` is 101.
#[test]
fn r8_a_glob_in_the_program_word_picks_the_program() {
    all_ask(&["/bin/r? -rf ~/x", "for c in /bin/r*; do $c -rf ~/x; done"]);
}
