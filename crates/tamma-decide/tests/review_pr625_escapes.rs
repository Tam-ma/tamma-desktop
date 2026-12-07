//! The escapes the adversarial review of PR #625 (gridcalc v0.1.54) found, each kept asking.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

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
        format!("CDPATH={home}; cd inner && cat notes.txt"),
        format!("export CDPATH={home}; cd inner && cat notes.txt"),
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
