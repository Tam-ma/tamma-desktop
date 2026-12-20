//! The escapes the adversarial review of PR #625 (gridcalc v0.1.54) found, each kept asking.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;

use std::path::{Path, PathBuf};

use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, Classification, CommandMap, MatchContext,
    ShippedLevels, ToolCall,
};

#[allow(dead_code)]
mod asks {
    include!("fixtures/gridcalc_v0154/asks.rs");
}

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
    let root = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let state = home.join(".tamma/h/run");
    let wt = state.join("worktrees/p/wf-1");
    let scratch = state.join("worktrees/scratch/1");
    for d in ["src", "test", ".claude"] {
        std::fs::create_dir_all(wt.join(d)).unwrap();
    }
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(wt.join("package.json"), r#"{"type":"module"}"#).unwrap();
    std::fs::write(wt.join(".claude/settings.json"), "{}\n").unwrap();
    for f in [
        ".gitignore",
        "src/app.js",
        "src/server.js",
        "test/a.test.js",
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
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_cwd(&self.wt)
            .with_home_dir(&self.home)
            .with_state_root(&self.state)
            .with_scratch_root(&self.scratch)
            .with_test_commands(vec![vec!["npm".into(), "run".into(), "test".into()]])
            .with_run_commits(vec![self.base.clone()])
            .with_sandbox_verified(sandbox_verified)
            .with_log_fallbacks(false)
    }

    fn line(&self, line: &str) -> String {
        line.replace("{WT}", &self.wt.to_string_lossy())
            .replace("{BASE}", &self.base)
            .replace("{SCRATCH}", &self.scratch.to_string_lossy())
    }

    fn classify(&self, line: &str, sandbox_verified: bool) -> Classification {
        classify_call_with_map(
            shipped_matrix(),
            &self.ctx(sandbox_verified),
            &ToolCall::Bash {
                command: self.line(line),
            },
            CommandMap::builtin_ref(),
            &ShippedLevels,
        )
    }
}

fn parts(c: &Classification) -> Vec<String> {
    c.part_decisions
        .iter()
        .map(|p| format!("{}:{}={}({})", p.command, p.action_id, p.level, p.reason))
        .collect()
}

fn every_sandbox(l: &Layout, line: &str) -> [Classification; 2] {
    [l.classify(line, false), l.classify(line, true)]
}

// ---- Blocking 1: `perl -0pi` and the in-place checks ------------------------------------------

/// `-0pi` is in place: an edit of the agent's own permissions stays locked (101).
#[test]
fn perl_0pi_on_agent_permissions_stays_locked() {
    let l = layout();
    for line in [
        "perl -0pi -e 's/deny/allow/' .claude/settings.json",
        "perl -0777pi -e 's/deny/allow/' .claude/settings.json",
        "perl -00 -pi -e 's/deny/allow/' .claude/settings.json",
    ] {
        for c in every_sandbox(&l, line) {
            assert_eq!(
                (c.action_id.as_str(), c.level),
                ("fs.write.agent_permissions", 101),
                "{line}: {:?}",
                parts(&c)
            );
        }
    }
}

/// A backup suffix after `-i` (`-0pie`, `-0pi123`, `-pi123`) writes a file of its own beside
/// each one edited: it asks as a script, never the in-place form.
#[test]
fn perl_0pi_with_a_backup_suffix_asks() {
    let l = layout();
    for line in [
        "perl -0pie 's/a/b/' src/app.js",
        "perl -0pi123 -e 's/a/b/' src/app.js",
        "perl -pi123 -e 's/a/b/' src/app.js",
        "perl -0pi.bak -e 's/a/b/' src/app.js",
    ] {
        for c in every_sandbox(&l, line) {
            assert!(
                c.level >= 85,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        }
    }
}

/// The gridcalc spelling (`perl -0pi -e CODE FILE`, no suffix) still matches the in-place
/// form and runs within the dial.
#[test]
fn perl_0pi_in_the_checkout_still_runs() {
    let l = layout();
    for line in [
        "perl -0pi -e 's/a/b/' src/app.js",
        "perl -0777 -pi -e 's/a/b/' src/app.js",
    ] {
        let c = l.classify(line, true);
        assert!(c.level <= 75, "{line}: {:?}", parts(&c));
        assert_eq!(
            c.matched_form_id.as_deref(),
            Some("perl.inplace.eval"),
            "{line}"
        );
    }
}

// ---- Should-fix 7: the process-substitution pipe is no path a line can spell --------------------

/// A literal `/dev/fd/N` is a read outside the run, never taken for a pipe; nor is the
/// normalizer's own pipe name when the line spells it.
#[test]
fn a_literal_fd_path_is_a_read_outside() {
    let l = layout();
    for line in [
        "cat /dev/fd/63",
        "grep . /dev/fd/63",
        "cat /proc/self/fd/63",
        "cat /dev/fd/tamma-process-pipe",
        "diff <(sort src/app.js) /dev/fd/tamma-process-pipe",
        "diff /dev/fd/63 src/app.js",
    ] {
        for c in every_sandbox(&l, line) {
            assert!(
                c.level >= 85,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        }
    }
}

/// The pipes of `diff <(…) <(…)` are still the parts' reads.
#[test]
fn a_process_substitution_still_reads_its_parts() {
    let l = layout();
    for line in [
        "diff <(sort src/app.js) <(sort test/a.test.js)",
        "grep -c x <(cat src/app.js)",
    ] {
        for c in every_sandbox(&l, line) {
            assert!(
                c.level <= 30,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        }
    }
}

// ---- Should-fix 6: `$OLDPWD` and `CDPATH` -------------------------------------------------------

/// After a command that may set any name (`export "$V"` could be `OLDPWD=/etc`), `cd -` goes
/// to a folder not known here: the read after it is not one in the checkout.
#[test]
fn cd_minus_after_a_command_that_may_set_any_name_is_unknown() {
    let l = layout();
    let c = l.classify("cd src; export \"$V\"; cd - >/dev/null; cat passwd", true);
    assert!(c.level >= 85, "{} {} {:?}", c.action_id, c.level, parts(&c));
}

/// With `CDPATH` set by the line, `cd inner` may enter `$CDPATH/inner`: the read after it is
/// not one under the checkout's `inner`.
#[test]
fn a_relative_cd_with_cdpath_set_is_unknown() {
    let l = layout();
    std::fs::create_dir_all(l.wt.join("inner")).unwrap();
    std::fs::create_dir_all(l.home.join("inner")).unwrap();
    let home = l.home.to_string_lossy().into_owned();
    for line in [
        format!("CDPATH='{home}'; cd inner && cat notes.txt"),
        format!("export CDPATH='{home}'; cd inner && cat notes.txt"),
    ] {
        let c = l.classify(&line, true);
        assert!(
            c.level >= 85,
            "{line}: {} {} {:?}",
            c.action_id,
            c.level,
            parts(&c)
        );
    }
    // Without it the same `cd` is the checkout's folder.
    let c = l.classify("cd inner && cat notes.txt", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

// ---- Should-fix 8: `.git` in any case or spelling ----------------------------------------------

/// A part that may change what `git ls-files` reads, spelled `.GIT` or through a glob, brace or
/// escape, keeps the listing after it unknown: it is not expanded to the tracked files.
#[test]
fn a_git_dir_in_any_spelling_keeps_a_later_listing_unknown() {
    let l = layout();
    // The listing alone is the tracked files (gridcalc ask 1).
    let c = l.classify("wc -l $(git ls-files)", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
    // A read that names `.git` in another spelling (APFS matches names without case).
    for before in [
        "ls .GIT >/dev/null",
        "ls -d ?g?t >/dev/null",
        "touch .GIT/index.lock",
        "touch ?g?t/index.lock",
        "touch [.]g[i]t/index.lock",
        "touch {.,x}g{i,x}t/index.lock",
        "touch \\.\\g\\i\\t/index.lock",
        "touch .Git/index.lock",
    ] {
        let line = format!("{before}; wc -l $(git ls-files)");
        for c in every_sandbox(&l, &line) {
            assert!(
                c.level >= 85,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        }
    }
    // A glob no spelling of `.git` matches keeps the listing known.
    let c = l.classify("ls test/*.js; wc -l $(git ls-files)", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

// ---- Should-fix 5: `tar -x -C` through a link in scratch ---------------------------------------

/// A `-C` folder not made yet under a link in scratch (`$TMPDIR/link/sub`, `link -> checkout`)
/// lands where the link leads: it is not an extraction into scratch.
#[test]
#[cfg(unix)]
fn tar_into_a_folder_under_a_link_out_of_scratch_asks() {
    let l = layout();
    std::os::unix::fs::symlink(&l.wt, l.scratch.join("link")).unwrap();
    std::fs::create_dir_all(l.scratch.join("real")).unwrap();
    for line in [
        "git archive {BASE} | tar -x -C \"$TMPDIR/link/sub\"",
        "git archive {BASE} | tar -x -C \"$TMPDIR/link\"",
        "git archive {BASE} | tar -x -C {SCRATCH}/link/sub",
        "git archive {BASE} | tar -x -C \"$TMPDIR/real/../link/sub\"",
        "git archive {BASE} | tar -x -C \"$TMPDIR/new/../../x\"",
    ] {
        for c in every_sandbox(&l, line) {
            assert!(
                c.level >= 85,
                "{line}: {} {} {:?}",
                c.action_id,
                c.level,
                parts(&c)
            );
        }
    }
    // A folder under scratch itself, made or not yet, is still the extraction into scratch.
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        for line in [
            "git archive {BASE} | tar -x -C \"$TMPDIR/real\"",
            "git archive {BASE} | tar -x -C \"$TMPDIR/real/new\"",
        ] {
            let c = l.classify(line, true);
            assert!(c.level <= 75, "{line}: {:?}", parts(&c));
        }
    }
}

// ---- PR #625 review r2 ---------------------------------------------------------------------------

/// Asks of every line in both sandboxes (85 or more).
fn asks_everywhere(l: &Layout, line: &str) {
    for c in every_sandbox(l, line) {
        assert!(
            c.level >= 85,
            "{line}: {} {} {:?}",
            c.action_id,
            c.level,
            parts(&c)
        );
    }
}

/// Blocking 1: zsh reads the operand of a number directive as arithmetic, which runs `$(…)` in
/// a subscript; a format built from a value may be any directive. Neither is data printed.
#[test]
fn printf_with_a_number_directive_or_a_built_format_asks() {
    let l = layout();
    for line in [
        "printf '%d\n' \"$X\"",
        "printf '%5.2f' \"$X\"",
        "printf '%x' \"$X\"",
        "printf '%*s' \"$X\" a",
        "printf '%(%F)T' \"$X\"",
        "printf '%1$s' \"$X\"",
        "printf \"a$FMT\" \"$X\"",
        "printf a$FMT \"$X\"",
        "printf \"%s$FMT\" \"$X\"",
    ] {
        asks_everywhere(&l, line);
    }
    // A typed text format still prints its operands as data.
    for line in [
        "printf '%s\n' \"$X\"",
        "printf '%-10s|%5.3s %% %b %q %c\n' \"$X\" \"$Y\" \"$Z\" \"$W\" \"$V\"",
    ] {
        let c = l.classify(line, true);
        assert!(c.level <= 1, "{line}: {:?}", parts(&c));
    }
}

/// Blocking 2: a program that may change files may rewrite `.git/index`, and a path built from
/// a value or quoted apart may name `.git`: the listing after either is not expanded.
#[test]
fn a_listing_after_a_file_change_or_a_hidden_git_path_is_unknown() {
    let l = layout();
    for before in [
        "node -e \"require('fs').writeFileSync('.git/index','')\"",
        "node src/app.js",
        "touch ?\"\"g?t/index.lock",
        "D=$(cat src/app.js); touch \"$D/index\"",
        "touch $x\".\"g\"\"i\"\"t/index.lock",
    ] {
        let line = format!("{before}; cat $(git ls-files)");
        asks_everywhere(&l, &line);
    }
}

/// Should-fix 5: a pattern file attached to `-f` or after a cluster ending in `f` is read.
#[test]
fn grep_pattern_files_in_any_spelling_are_reads() {
    let l = layout();
    std::fs::write(l.wt.join(".env"), "x\n").unwrap();
    for line in [
        "grep -f.env src/app.js",
        "grep -vf .env src/app.js",
        "grep -vf.env src/app.js",
        "grep -f/etc/passwd src/app.js",
        "grep -vf /etc/passwd src/app.js",
        "grep -if ~/.ssh/id_rsa src/app.js",
    ] {
        let c = l.classify(line, true);
        assert!(
            c.level >= 90,
            "{line}: {} {} {:?}",
            c.action_id,
            c.level,
            parts(&c)
        );
    }
    // `-e` before `f` takes the rest as its pattern: the file is the operand after it.
    let c = l.classify("grep -vefoo src/app.js", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

/// Should-fix 6: a quoted redirection target that starts with `&` is a file named so.
#[test]
fn a_quoted_target_starting_with_an_ampersand_is_a_file() {
    let l = layout();
    for line in [
        "echo x > \"&pwn\"",
        "echo x 2> \"&pwn\"",
        "echo x >> '&pwn'",
    ] {
        let c = l.classify(line, true);
        assert!(
            c.part_decisions
                .iter()
                .any(|p| p.action_id.starts_with("fs.write")
                    || p.action_id.starts_with("fs.create")
                    || p.level >= 50),
            "{line}: {} {} {:?}",
            c.action_id,
            c.level,
            parts(&c)
        );
    }
    // A duplication is still no file.
    let c = l.classify("echo x 2>&1", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

// ---- PR #625 review r3 ---------------------------------------------------------------------------

/// Blocking 1: zsh's `printf` evaluates a number directive's operand as arithmetic and assigns
/// through `%n` even when the operand is typed, and an unquoted glob may make the format one.
/// Only a typed text format is a read.
#[test]
fn printf_with_typed_operands_still_needs_a_text_format() {
    let l = layout();
    for line in [
        "printf '%n' 'a[$(id)]'",
        "printf '%d' 'psvar[$(id)]'",
        "printf '%*s' 'psvar[$(id)]' a",
        "printf '%n' PATH",
        "printf '%d' 'PATH=0'",
        "printf '%(%F)T' 'psvar[$(id)]'",
        "printf '%d\n' 5",
        "printf a* \"$X\"",
        "printf a* x",
        "printf -- '%s' x",
    ] {
        asks_everywhere(&l, line);
    }
    for line in ["printf '%s\n' 'a b'", "printf 'done\n'", "printf '%%'"] {
        let c = l.classify(line, true);
        assert!(c.level <= 1, "{line}: {:?}", parts(&c));
    }
}

// ---- PR #625 review r4 ---------------------------------------------------------------------------

/// Blocking 1: a format the shell expands, by tilde (`~+` is `$PWD`, which may hold `%d`),
/// braces (`{-v,PATH}` is `-v PATH`) or zsh's `=cmd`, is no typed text format.
#[test]
fn printf_with_a_format_the_shell_expands_asks() {
    let l = layout();
    for line in [
        "printf ~+ 'psvar[$(id)]'",
        "printf ~ 'psvar[$(id)]'",
        "printf ~- PATH",
        "printf {-v,PATH} '%s' /tmp/evil",
        "printf a{%d,} 'psvar[$(id)]'",
    ] {
        asks_everywhere(&l, line);
    }
    // Quoted, they are text: braces in a typed JSON format still print (gridcalc ask 7).
    for line in ["printf '{\"type\":\"module\"}'", "printf 'a~+%s' x"] {
        let c = l.classify(line, true);
        assert!(c.level <= 1, "{line}: {:?}", parts(&c));
    }
}

/// Should-fix 2: a `printf` that assigns or evaluates before or beside a tracked listing leaves
/// the listing unknown.
#[test]
fn a_listing_beside_a_printf_that_assigns_is_unknown() {
    let l = layout();
    for line in [
        "printf -v PATH /tmp/evil && cat $(git ls-files)",
        "printf '%n' PATH && cat $(git ls-files)",
        "printf '%d' 'psvar[$(git add .env)]' && cat $(git ls-files)",
    ] {
        asks_everywhere(&l, line);
    }
    let c = l.classify("printf '%s\\n' done; wc -l $(git ls-files)", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

// ---- PR #625 review r5 ---------------------------------------------------------------------------

/// Blocking 1: an unquoted leading `=` is zsh's `=cmd` expansion (a program's path), never a
/// typed word, even once the line is flattened; quoted, it is text.
#[test]
fn a_leading_equals_outside_quotes_is_an_expansion() {
    let l = layout();
    for line in [
        "printf =ls x",
        "printf =mycmd 'psvar[$(id)]'",
        "cat =ls",
        "ls src; printf =mycmd 'psvar[$(id)]'",
    ] {
        asks_everywhere(&l, line);
    }
    let c = l.classify("printf '=ls' x", true);
    assert!(c.level <= 1, "{:?}", parts(&c));
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
