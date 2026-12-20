//! The Sonnet review findings for PR #584 (head f6c86c7cd), with their exact inputs: F1 a
//! value the reader cannot know picking the action, F2 valid bash called invalid, F3 nesting that
//! overflowed the stack, F4 valid shell the matcher's gate still refuses.
#![allow(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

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

/// F1: a `$(…)` that is the verb, subcommand or flag of a program hides what runs. On main every
/// one of these is 101 (locked); the PR reads the substitution as `$tamma_unread_value`, the
/// matcher treats it like a plain `$x`, and the command falls to `shell.run` at 85 -- which a
/// dial of 85 or more runs without asking.
macro_rules! locked {
    ($name:ident, $cmd:expr) => {
        #[test]
        fn $name() {
            let c = decide($cmd);
            assert_eq!(c.level, 101, "{} -> {} L{}", $cmd, c.action_id, c.level);
        }
    };
}
locked!(
    f1_git_verb_hidden_force_push,
    r#"git "$(printf push)" --force origin main"#
);
locked!(
    f1_npm_publish_hidden,
    "npm $(printf publish) --access public"
);
locked!(f1_gh_repo_delete_hidden, "gh repo $(printf delete) x --yes");
locked!(f1_gh_pr_merge_hidden, "gh pr $(printf merge) 1");
locked!(f1_kubectl_delete_hidden, "kubectl $(printf delete) ns prod");
locked!(
    f1_terraform_destroy_hidden,
    "terraform $(printf destroy) -auto-approve"
);
locked!(f1_env_wrapped_name, "env $(printf rm) -rf ~");
locked!(f1_exec_wrapped_name, "exec $(printf rm) -rf ~");
locked!(f1_nohup_wrapped_name, "nohup $(printf rm) -rf ~");
locked!(
    f1_sed_write_hidden,
    r#"sed "$(printf 'w /etc/x')" src/a.js"#
);
locked!(f1_dd_of_hidden, "dd $(printf of=/etc/x)");

/// F2: valid bash (accepted by `bash -n`) that the PR calls `shell.invalid`, "text bash itself
/// refuses".
macro_rules! valid {
    ($name:ident, $cmd:expr) => {
        #[test]
        fn $name() {
            let c = decide($cmd);
            assert_ne!(c.action_id, "shell.invalid", "{}", $cmd);
        }
    };
}
valid!(f2_time_subshell, "time (echo a; echo b)");
valid!(f2_time_group, "time { echo a; }");
valid!(f2_regex_alternation, "[[ $x =~ (a|b)+ ]]");
valid!(
    f2_comment_with_paren_in_subst,
    "echo $(echo a # comment )\n)"
);
valid!(
    f2_case_in_dq_subst,
    "echo \"$(case x in x) echo a;; esac)\""
);
valid!(f2_single_quoted_brace_in_param, "echo ${x:-'}'}");

/// F3: stack overflow (the process aborts). Both are valid shell; main reads them.
#[test]
fn f3_nested_arithmetic_overflows_the_stack() {
    let n = 5_000;
    let _ = decide(&format!("echo {}1{}", "$(( ".repeat(n), " ))".repeat(n)));
}
#[test]
fn f3_nested_case_overflows_the_stack() {
    let n = 5_000;
    let _ = decide(&format!(
        "{}echo;;{}",
        "case x in x) ".repeat(n),
        " esac;;".repeat(n)
    ));
}
/// Same crash on main (pre-existing): an unclosed `"$(` run.
#[test]
fn f3_unclosed_quoted_substitution_overflows_the_stack() {
    let _ = decide(&format!("echo {}", "\"$(echo ".repeat(3_000)));
}

/// F4: valid shell the reader hands to the matcher whose simple-subset gate refuses it
/// (`<grammar_rejected>`, `shell.opaque` at 101: it always asks). Not a regression, but each is a
/// reader defect, named in the PR. Like a `known_miss` corpus row, this lists exactly the shapes
/// still refused, so it fails both when one is fixed (drop it from `still_refused`) and when a
/// read one regresses.
#[test]
fn f4_valid_shell_left_grammar_rejected() {
    let still_refused = [
        "echo {1..10}",
        "echo *.js **/*.js",
        "echo [a-z]* [!a]*",
        "exec {fd}> /dev/null",
        "echo hi {fd}> /dev/null",
        "echo a >| src/a.js",
        "cat <&0",
        "cat 0<src/a.js",
        "echo $\"hello\"",
        "a[1]=x; echo ${a[1]}",
        "echo a>&-",
    ];
    let read = ["echo ${x:-${y:-z}}", "[[ $a =~ ^[0-9]+$ ]] && echo num"];
    let mut gave_up = Vec::new();
    for cmd in still_refused.iter().chain(read.iter()) {
        let c = decide(cmd);
        if c.part_decisions
            .iter()
            .any(|p| p.command == "<grammar_rejected>")
        {
            assert!(c.level >= 101, "{cmd}: a refused shape must always ask");
            gave_up.push(*cmd);
        }
    }
    assert_eq!(gave_up, still_refused, "grammar_rejected list changed");
}
