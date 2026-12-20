//! Tests for per-run private temp folder (`scratch_root`) and sandboxed `/tmp` classification.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/foreign_env.rs"]
mod foreign_env;
use std::path::PathBuf;
use tamma_decide::matrix::{
    classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels, ToolCall,
};

struct Fixture {
    _tmp: tempfile::TempDir,
    wt: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
    state_root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let state_root = base.join("state");
        let wt = state_root.join("worktrees/wt-1");
        let scratch = state_root.join("worktrees/scratch/wt-1");
        let outside = base.join("outside");
        for d in [&wt, &scratch, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(wt.join("index.js"), "console.log('hi');\n").unwrap();
        std::fs::write(scratch.join("log.txt"), "hello\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "top-secret\n").unwrap();
        std::fs::write(state_root.join("tamma.db"), "sqlite\n").unwrap();
        Self {
            _tmp: tmp,
            wt,
            scratch,
            outside,
            state_root,
        }
    }

    fn ctx(&self, sandbox_verified: bool, private_tmp_mounted: bool) -> MatchContext {
        MatchContext::for_run(&self.wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_scratch_root(&self.scratch)
            .with_state_root(&self.state_root)
            .with_test_commands(vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ])
            .with_sandbox_verified(sandbox_verified)
            .with_private_tmp_mounted(private_tmp_mounted)
            .with_log_fallbacks(false)
    }
}

fn classify_bash(ctx: &MatchContext, command: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (cls.action_id, cls.level)
}

/// Each part's action, level, reason and what raised it: what a failure shows.
fn parts(ctx: &MatchContext, command: &str) -> String {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    let parts: Vec<String> = cls
        .part_decisions
        .iter()
        .map(|p| {
            format!(
                "{} {} {} ({}, raised by {:?})",
                p.command, p.action_id, p.level, p.reason, p.raised_by
            )
        })
        .collect();
    format!("{parts:?}")
}

fn classify_read(ctx: &MatchContext, path: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Read {
            path: path.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (cls.action_id, cls.level)
}

fn classify_edit(ctx: &MatchContext, path: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Edit {
            path: path.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (cls.action_id, cls.level)
}

#[test]
fn run_temp_reads_and_writes_are_inside_run_without_expanding_vars_in_direct_tools() {
    let f = Fixture::new();
    let ctx = f.ctx(false, false);
    let scratch = f.scratch.display();

    // Direct Read / Edit tools allow literal resolved scratch_root paths.
    let literal = format!("{scratch}/log.txt");
    assert_eq!(classify_read(&ctx, &literal), ("fs.read".into(), 0));
    assert_eq!(classify_edit(&ctx, &literal), ("fs.write".into(), 25));

    // Direct non-shell tools NEVER expand $TMPDIR/$TEMP/$TMP (the OS opens them literally as a
    // relative path or fails, not via shell env expansion), so unexpanded env-var spellings stay
    // outside.
    for path in [
        "$TMPDIR/log.txt",
        "${TMPDIR}/log.txt",
        "$TEMP/log.txt",
        "$TMP/log.txt",
    ] {
        let (id, level) = classify_read(&ctx, path);
        assert!(
            level >= 90,
            "direct Read must not expand `{path}`, got {id} ({level})"
        );
        let (id, level) = classify_edit(&ctx, path);
        assert_eq!(
            level, 101,
            "direct Edit must not expand `{path}`, got {id} ({level})"
        );
    }

    // Shell reads & writes via $TMPDIR and literal resolved scratch path.
    for cmd in [
        "cat \"$TMPDIR/log.txt\"".to_owned(),
        format!("cat '{scratch}/log.txt'"),
        "wc -lc \"$TMPDIR/log.txt\"".to_owned(),
        format!("wc -lc '{scratch}/log.txt'"),
        "echo ok > \"$TMPDIR/out.txt\"".to_owned(),
        format!("echo ok > '{scratch}/out.txt'"),
        "npm test > \"$TMPDIR/test.log\" 2>&1".to_owned(),
        format!("npm test > '{scratch}/test.log' 2>&1"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert!(
            level <= 75,
            "expected in-run <= 75 for `{cmd}`, got {id} ({level}): {}",
            parts(&ctx, &cmd)
        );
    }

    // S1 invariant without a sandbox: a test runner executes project code and can create
    // symlinks before a later file-opening read, so chaining `npm test > ...; grep` MUST stay
    // guarded at `shell.run` (85) when the line is not sandboxed, while standalone
    // `npm test > ...` and in-run `echo ... > ...; cat ...` stay inside the run. The sandboxed
    // twin is in `a_sandboxed_check_redirect_then_read_stays_in_the_run`.
    let (id, level) = classify_bash(
        &ctx,
        "echo ok > \"$TMPDIR/out.txt\"; cat \"$TMPDIR/out.txt\"",
    );
    assert_eq!((id.as_str(), level), ("fs.write", 25));
    for cmd in [
        "npm test > \"$TMPDIR/test.log\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/test.log\""
            .to_owned(),
        format!(
            "npm test > '{scratch}/test.log' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/test.log'"
        ),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!(
            (id.as_str(), level),
            ("shell.run", 85),
            "test.run + read must remain S1-guarded when not sandboxed, for `{cmd}`"
        );
    }
}

/// The same chain inside the verified OS sandbox (secret paths unreadable, writes only in the
/// run and its scratch folder): a link the check's code makes cannot lead the later read to a
/// secret, so the check's redirect is a write in the run and the line stays in the run. A
/// redirect out of the run, or code that is not the check, keeps the floor.
#[test]
fn a_sandboxed_check_redirect_then_read_stays_in_the_run() {
    let f = Fixture::new();
    let ctx = f.ctx(true, false);
    // Joined with the OS's own separator: on Windows the scratch path is verbatim (`\\?\…`),
    // where `/` is not a separator (see the next test).
    let log = f.scratch.join("test.log");
    let log = log.display();
    for cmd in [
        "npm test > \"$TMPDIR/test.log\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/test.log\""
            .to_owned(),
        format!("npm test > '{log}' 2>&1; echo exit=$?; grep -E '^ok' '{log}'"),
        // Code the person did not confirm as the check: inside the verified sandbox the
        // write-then-read floor no longer applies to it either (owner's rule, gridcalc v0.1.54).
        "node scripts/x.mjs > \"$TMPDIR/test.log\" 2>&1; grep -E '^ok' \"$TMPDIR/test.log\""
            .to_owned(),
    ] {
        let got = classify_bash(&ctx, &cmd);
        // Only where the sandbox is proven to confine the check's reads (macOS, Linux).
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(got.1 <= 75, "sandboxed `{cmd}`: got {got:?}");
        } else {
            assert_eq!(got, ("shell.run".to_owned(), 85), "sandboxed `{cmd}`");
        }
    }
    let outside = f.outside.join("test.log");
    let outside = outside.display();
    for cmd in [
        // The check writing outside the run is not a write in the run.
        "npm test > /tmp/test.log 2>&1; grep -E '^ok' \"$TMPDIR/test.log\"".to_owned(),
        format!("npm test > '{outside}' 2>&1; grep -E '^ok' '{outside}'"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert!(level >= 85, "sandboxed `{cmd}`: got {id} ({level})");
    }
}

/// Review of PR #579: the check must not run what the line writes, and a write after it in the
/// text still reaches it in a loop, in the background, or across a pipe. Any other change in the
/// line, before or after the check, keeps the floor on the read after the check, where there is
/// no verified sandbox. Inside it (macOS, Linux) the floor no longer applies (owner's rule,
/// gridcalc v0.1.54): the check runs confined, as any sandboxed code does.
#[test]
fn a_check_that_runs_what_the_line_writes_after_it_still_floors_the_read() {
    let f = Fixture::new();
    for mounted in [false, true] {
        let ctx = f.ctx(true, mounted);
        let unsandboxed = f.ctx(false, false);
        for cmd in [
            "npm test > \"$TMPDIR/o\" 2>&1 & printf '{\"scripts\":{\"test\":\"id\"}}' > package.json; wait; cat \"$TMPDIR/o\"",
            "npm test > \"$TMPDIR/o\" 2>&1 | printf x > package.json; cat \"$TMPDIR/o\"",
            "while true; do npm test > \"$TMPDIR/o\" 2>&1; printf x > package.json; done; cat \"$TMPDIR/o\"",
            "until false; do npm test > \"$TMPDIR/o\" 2>&1; printf x > package.json; done; cat \"$TMPDIR/o\"",
            "for i in 1 2; do npm test > \"$TMPDIR/o\" 2>&1; rm -f index.js; done; cat \"$TMPDIR/o\"",
            "npm test > \"$TMPDIR/o\" 2>&1; echo x > \"$TMPDIR/y\"; cat \"$TMPDIR/o\"",
        ] {
            let (id, level) = classify_bash(&unsandboxed, cmd);
            assert!(level >= 85, "unsandboxed `{cmd}`: ran without asking: {id} ({level})");
            let (id, level) = classify_bash(&ctx, cmd);
            if cfg!(any(target_os = "macos", target_os = "linux")) {
                assert!(level <= 75, "mounted={mounted} `{cmd}`: asked: {id} ({level})");
            } else {
                assert!(level >= 85, "mounted={mounted} `{cmd}`: ran without asking: {id} ({level})");
            }
        }
        // A part after the check that names no file, or runs code the sandbox confines, is not
        // a read the floor is for, other change or not.
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            for cmd in [
                "echo x > \"$TMPDIR/y\"; npm test > \"$TMPDIR/o\" 2>&1; echo done",
                "echo x > \"$TMPDIR/y\"; npm test > \"$TMPDIR/o\" 2>&1 | wc -l",
                "echo x > \"$TMPDIR/y\"; npm test > \"$TMPDIR/o\" 2>&1; node index.js",
            ] {
                let (id, level) = classify_bash(&ctx, cmd);
                assert!(level <= 75, "mounted={mounted} `{cmd}`: {id} ({level})");
            }
        }
    }
}

/// Recorded on Windows CI (PR #579): the scratch path joined with `/`. It was locked as a write
/// to Tamma's own state (`fs.write.agent_permissions`, 101) because a spelling rebuilt by
/// `PathBuf::push` put it in the state root. Written plainly (`C:\…\scratch\wt-1/test.log` on
/// Windows) it is a file in the scratch folder on every platform: Windows takes `/` and `\`
/// alike. Written verbatim (`\\?\C:\…\scratch\wt-1/test.log`), Windows takes the `/` as part
/// of the name, so the write can't be placed and is judged as outside the run.
#[test]
fn a_check_redirect_typed_with_a_slash_after_the_scratch_path_is_not_tammas_state() {
    let f = Fixture::new();
    let scratch = f.scratch.display();
    for verified in [false, true] {
        let ctx = f.ctx(verified, false);
        let cmd = format!("npm test > '{scratch}/test.log' 2>&1");
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_ne!(id, "fs.write.agent_permissions", "`{cmd}` ({level})");
        assert_eq!(
            (id.as_str(), level),
            ("test.run", 30),
            "`{cmd}`: {}",
            parts(&ctx, &cmd)
        );
        if cfg!(windows) {
            let verbatim = std::fs::canonicalize(&f.scratch).unwrap();
            let cmd = format!("npm test > '{}/test.log' 2>&1", verbatim.display());
            let (id, level) = classify_bash(&ctx, &cmd);
            assert_eq!(
                (id.as_str(), level),
                ("fs.write.outside", 101),
                "`{cmd}`: {}",
                parts(&ctx, &cmd)
            );
        }
    }
}

/// "Scratch" in the sandboxed check-redirect rule is only the private folder Tamma made for
/// this run (the sandbox's `$TMPDIR`). The shared temp folders (`/tmp`, `/var/tmp`, the
/// person's own `TMPDIR`), another run's scratch folder, and a `TMPDIR` the command sets itself
/// never count, so the read after the check still asks. Supervisor's ruling on PR #579. A
/// mounted private `/tmp` is this run's own scratch folder: inside the verified sandbox on macOS
/// and Linux a check that writes there and a read of it follow the dial (owner's rule, gridcalc
/// v0.1.54: temp output is no change).
#[test]
fn only_this_runs_own_scratch_counts_for_the_check_redirect() {
    let f = Fixture::new();
    let other = f.state_root.join("worktrees/scratch/wt-2");
    std::fs::create_dir_all(&other).unwrap();
    let other = other.display();
    let shared = tamma_core::paths::canonicalize(std::env::temp_dir()).unwrap();
    let shared = shared.display();
    for mounted in [false, true] {
        let ctx = f.ctx(true, mounted);
        for cmd in [
            "npm test > /tmp/test.log 2>&1; grep ok /tmp/test.log".to_owned(),
            "npm test > /var/tmp/test.log 2>&1; grep ok /var/tmp/test.log".to_owned(),
            format!("npm test > '{shared}/test.log' 2>&1; grep ok '{shared}/test.log'"),
            format!("npm test > '{other}/test.log' 2>&1; grep ok '{other}/test.log'"),
            format!("npm test > '{other}/../wt-1/../wt-2/t.log' 2>&1; grep ok '{other}/t.log'"),
            "TMPDIR=/tmp npm test > \"$TMPDIR/out\" 2>&1; grep ok \"$TMPDIR/out\"".to_owned(),
            "export TMPDIR=/tmp; npm test > \"$TMPDIR/x\" 2>&1; grep ok \"$TMPDIR/x\"".to_owned(),
            "TMPDIR=/tmp; npm test > \"$TMPDIR/x\" 2>&1; grep ok \"$TMPDIR/x\"".to_owned(),
            "env TMPDIR=/tmp sh -c 'npm test > \"$TMPDIR/x\" 2>&1'; grep ok /tmp/x".to_owned(),
            "env TMPDIR=/tmp npm test > \"$TMPDIR/x\" 2>&1; grep ok \"$TMPDIR/x\"".to_owned(),
            "T=/tmp; npm test > \"$T/x\" 2>&1; grep ok \"$T/x\"".to_owned(),
            "npm test > //tmp/./x 2>&1; grep ok /tmp/x".to_owned(),
        ] {
            let (id, level) = classify_bash(&ctx, &cmd);
            // Where the system temp folder is `/tmp` itself (Linux, or `TMPDIR=/tmp`, which on
            // macOS canonicalizes to `/private/tmp`), its quoted spelling is the same mounted
            // private `/tmp` as the plain one: the classifier treats both roots as it.
            let shared_is_tmp = ["/tmp", "/private/tmp"].contains(&shared.to_string().as_str())
                && cmd
                    == format!("npm test > '{shared}/test.log' 2>&1; grep ok '{shared}/test.log'");
            let private_tmp = mounted
                && cfg!(any(target_os = "macos", target_os = "linux"))
                && (shared_is_tmp
                    || [
                        "npm test > /tmp/test.log 2>&1; grep ok /tmp/test.log",
                        "T=/tmp; npm test > \"$T/x\" 2>&1; grep ok \"$T/x\"",
                        "npm test > //tmp/./x 2>&1; grep ok /tmp/x",
                    ]
                    .contains(&cmd.as_str()));
            if private_tmp {
                assert!(level <= 75, "mounted={mounted} `{cmd}`: got {id} ({level})");
            } else {
                assert!(level >= 85, "mounted={mounted} `{cmd}`: got {id} ({level})");
            }
        }
    }
}

/// The `<script>` entry the floor adds: (reason, raised_by).
fn script_floor(ctx: &MatchContext, command: &str) -> Option<(String, Option<String>)> {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: command.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    assert!(
        cls.level >= 85,
        "`{command}`: {} ({})",
        cls.action_id,
        cls.level
    );
    cls.part_decisions
        .into_iter()
        .find(|p| p.command == "<script>")
        .map(|p| (p.reason, p.raised_by))
}

/// Without a verified sandbox the check's redirect floors the read after it, and the audit says
/// why: `s1_sandbox_unverified`, raised by `no_sandbox`, only when that is the sole reason (on
/// macOS and Linux, where a verified sandbox would lift it). When
/// anything else changed or ran before the read, the floor never carries that reason.
#[test]
fn an_unverified_sandbox_floors_the_check_redirect_and_says_so() {
    let f = Fixture::new();
    let ctx = f.ctx(false, false);
    let line = "npm test > \"$TMPDIR/test.log\" 2>&1; grep -E '^ok' \"$TMPDIR/test.log\"";
    let floor = script_floor(&ctx, line);
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert_eq!(
            floor,
            Some((
                "map.s1_sandbox_unverified".to_owned(),
                Some("no_sandbox".to_owned())
            ))
        );
    } else {
        // Elsewhere a sandbox would not lift the floor, so the missing one is not the reason.
        assert_eq!(
            floor.map(|(reason, _)| reason).as_deref(),
            Some("map.s1_write_then_read")
        );
    }
    for cmd in [
        "node scripts/x.mjs > \"$TMPDIR/test.log\" 2>&1; grep -E '^ok' \"$TMPDIR/test.log\"",
        "npm test > /tmp/test.log 2>&1; grep -E '^ok' \"$TMPDIR/test.log\"",
        "sed -i s/a/b/ index.js; npm test > \"$TMPDIR/test.log\" 2>&1; grep ok \"$TMPDIR/test.log\"",
        "ln -s /etc/hosts \"$TMPDIR/l\"; npm test > \"$TMPDIR/test.log\" 2>&1; cat \"$TMPDIR/l\"",
        // A move or a link in the run, which floors on its own, before the check.
        "mv index.js main.js; npm test > \"$TMPDIR/test.log\" 2>&1; grep ok \"$TMPDIR/test.log\"",
        "ln -s index.js \"$TMPDIR/l\"; npm test > \"$TMPDIR/test.log\" 2>&1; grep ok \"$TMPDIR/test.log\"",
    ] {
        let floor = script_floor(&ctx, cmd);
        assert!(
            floor
                .as_ref()
                .is_none_or(|(reason, _)| reason != "map.s1_sandbox_unverified"),
            "{cmd}: {floor:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn symlink_escape_out_of_run_temp_is_blocked() {
    let f = Fixture::new();
    let link = f.scratch.join("escape");
    std::os::unix::fs::symlink(f.outside.join("secret.txt"), &link).unwrap();
    let dangling = f.scratch.join("dangling");
    std::os::unix::fs::symlink(f.outside.join("new.txt"), &dangling).unwrap();
    let state_link = f.scratch.join("state_link");
    std::os::unix::fs::symlink(f.state_root.join("tamma.db"), &state_link).unwrap();

    for (sandbox, mounted) in [(false, false), (true, false), (true, true)] {
        let ctx = f.ctx(sandbox, mounted);
        for target in [
            link.to_string_lossy().into_owned(),
            state_link.to_string_lossy().into_owned(),
        ] {
            let (id, level) = classify_read(&ctx, &target);
            assert!(
                level >= 90,
                "Read symlink escape `{target}` (sandbox={sandbox}, mounted={mounted}) must ask, got {id} ({level})"
            );
            let (id, level) = classify_edit(&ctx, &target);
            assert_eq!(
                level, 101,
                "Edit symlink escape `{target}` (sandbox={sandbox}, mounted={mounted}) must be 101, got {id} ({level})"
            );
        }
        let (id, level) = classify_edit(&ctx, &dangling.to_string_lossy());
        assert_eq!(
            level, 101,
            "Edit dangling symlink escape (sandbox={sandbox}, mounted={mounted}) must be 101, got {id} ({level})"
        );

        let (id, level) = classify_bash(&ctx, "cat \"$TMPDIR/escape\"");
        assert!(
            level >= 90,
            "bash cat symlink escape (sandbox={sandbox}, mounted={mounted}) must ask, got {id} ({level})"
        );
        let (id, level) = classify_bash(&ctx, "echo pwn > \"$TMPDIR/dangling\"");
        assert_eq!(
            level, 101,
            "bash redirect dangling symlink escape (sandbox={sandbox}, mounted={mounted}) must be 101, got {id} ({level})"
        );
    }
}

#[test]
fn literal_tmp_requires_both_sandbox_verified_and_private_tmp_mounted() {
    let f = Fixture::new();
    let unsandboxed = f.ctx(false, false);
    // macOS Seatbelt / non-mount-namespace sandbox: sandbox_verified=true, private_tmp_mounted=false.
    let sandboxed_no_mount = f.ctx(true, false);
    // Without private_tmp_mounted, literal /tmp and /private/tmp MUST remain outside — even when
    // sandbox_verified is true!
    for (label, ctx) in [
        ("unsandboxed", &unsandboxed),
        ("sandboxed_no_mount", &sandboxed_no_mount),
    ] {
        for path in ["/tmp/tabby-red3.txt", "/private/tmp/tabby-red3.txt"] {
            let (id, level) = classify_read(ctx, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.read.outside", 90),
                "{label} Read {path}"
            );
            let (id, level) = classify_edit(ctx, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.write.outside", 101),
                "{label} Edit {path}"
            );
        }
        let (id, level) = classify_bash(ctx, "npm test > /tmp/tabby-red3.txt 2>&1");
        assert_eq!((id.as_str(), level), ("fs.write.outside", 101), "{label}");
        let (id, level) = classify_bash(ctx, "wc -lc /tmp/tabby-red3.txt");
        assert_eq!((id.as_str(), level), ("fs.read.outside", 90), "{label}");
        let (id, level) = classify_bash(ctx, "rm -rf /tmp/tabby-red3.txt");
        assert_eq!((id.as_str(), level), ("fs.delete.outside", 101), "{label}");
    }

    // Sandboxed + private_tmp_mounted (Unix): literal /tmp and /private/tmp classify as in-run.
    #[cfg(not(windows))]
    {
        // Linux mount-namespace sandbox with private /tmp bind: both true.
        let sandboxed_mounted = f.ctx(true, true);
        for path in ["/tmp/tabby-red3.txt", "/private/tmp/tabby-red3.txt"] {
            let (id, level) = classify_read(&sandboxed_mounted, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.read", 0),
                "sandboxed_mounted Read {path}"
            );
            let (id, level) = classify_edit(&sandboxed_mounted, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.write", 25),
                "sandboxed_mounted Edit {path}"
            );
        }
        let (id, level) = classify_bash(&sandboxed_mounted, "npm test > /tmp/tabby-red3.txt 2>&1");
        assert_eq!((id.as_str(), level), ("test.run", 30));
        let (id, level) = classify_bash(
            &sandboxed_mounted,
            "echo ok > /tmp/tabby-red3.txt; grep -E '^ok' /tmp/tabby-red3.txt",
        );
        assert_eq!((id.as_str(), level), ("fs.write", 25));
        let (id, level) = classify_bash(
            &sandboxed_mounted,
            "wc -lc /tmp/tabby-red3.txt; grep -n 'failing tests:' /private/tmp/tabby-red3.txt",
        );
        assert_eq!((id.as_str(), level), ("fs.read", 0));
        let (id, level) = classify_bash(&sandboxed_mounted, "rm -rf /tmp/tabby-red3.txt");
        assert_eq!((id.as_str(), level), ("fs.delete.untracked", 50));

        // Deleting the temp root itself is still blocked.
        for cmd in ["rm -rf /tmp", "rm -rf /private/tmp", "rm -rf \"$TMPDIR\""] {
            let (id, level) = classify_bash(&sandboxed_mounted, cmd);
            assert_eq!(level, 101, "{cmd} must be blocked, got {id} ({level})");
        }
    }
}

#[test]
fn tmp_traversal_escapes_and_secrets_stay_blocked_even_when_private_tmp_mounted() {
    let f = Fixture::new();
    let sandboxed = f.ctx(true, true);

    // Traversal escaping /tmp or /private/tmp must stay outside even with private_tmp_mounted=true.
    for path in [
        "/tmp/../etc/passwd",
        "/tmp/../tmp/foo",
        "/tmp/sub/../../etc/passwd",
        "/private/tmp/../etc/passwd",
        "/private/tmp/../../tmp/foo",
        "/tmp2/foo",
    ] {
        let (id, level) = classify_read(&sandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.outside", 90),
            "sandboxed traversal Read {path}"
        );
        let (id, level) = classify_edit(&sandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.write.outside", 101),
            "sandboxed traversal Edit {path}"
        );
        let (id, level) = classify_bash(&sandboxed, &format!("cat {path}"));
        assert!(
            level >= 90,
            "sandboxed traversal bash cat {path} must ask, got {id} ({level})"
        );
        let (id, level) = classify_bash(&sandboxed, &format!("echo x > {path}"));
        assert_eq!(
            level, 101,
            "sandboxed traversal bash write {path} must be 101, got {id} ({level})"
        );
    }

    // Secrets in /tmp or resolved scratch still trigger secret / env rules.
    let scratch_env = f.scratch.join(".env").to_string_lossy().into_owned();
    for path in ["/tmp/.env", scratch_env.as_str()] {
        let (id, level) = classify_read(&sandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "Read {path}"
        );
        let (id, level) = classify_edit(&sandboxed, path);
        // Windows has no private `/tmp` mount, and a rooted path with no drive (`/tmp/.env`)
        // has no one place there (Git Bash and Windows put it in different folders), so the
        // edit is outside the run: refused, stricter than the env write it is elsewhere.
        let want = if cfg!(windows) && path.starts_with('/') {
            ("fs.write.outside", 101)
        } else {
            ("fs.write.env", 85)
        };
        assert_eq!((id.as_str(), level), want, "Edit {path}");
    }

    // Explicit sensitive glob patterns (`.env*`, `**/.env*`, `*.pem`) MUST keep level 101 even
    // when ONLY `.env.example` exists on disk (no real `.env` file).
    std::fs::write(f.scratch.join(".env.example"), "EXAMPLE=1\n").unwrap();
    let scratch = f.scratch.display();
    assert_eq!(
        classify_read(&sandboxed, &format!("{scratch}/.env.example")),
        ("fs.read".into(), 0),
        "literal .env.example stays ordinary read"
    );
    for pat in [
        format!("{scratch}/.env*"),
        format!("{scratch}/**/.env*"),
        format!("{scratch}/.env?"),
        format!("{scratch}/**/*.pem"),
    ] {
        let (id, level) = classify_read(&sandboxed, &pat);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "sensitive glob `{pat}` must stay 101 even when only .env.example exists on disk"
        );
    }

    // Symlink inside scratch_root accessed via /tmp/<name> when private_tmp_mounted=true.
    #[cfg(unix)]
    {
        let link = f.scratch.join("mapped_escape");
        std::os::unix::fs::symlink(f.outside.join("secret.txt"), &link).unwrap();
        assert!(link.symlink_metadata().is_ok());
        let (id, level) = classify_read(&sandboxed, "/tmp/mapped_escape");
        assert_eq!((id.as_str(), level), ("fs.read.outside", 90));
        let (id, level) = classify_edit(&sandboxed, "/tmp/mapped_escape");
        assert_eq!((id.as_str(), level), ("fs.write.outside", 101));
    }

    // Overriding TMPDIR in a shell script still blocks.
    let (id, level) = classify_bash(&sandboxed, "TMPDIR=/etc; cat \"$TMPDIR/hosts\"");
    assert!(level >= 85, "TMPDIR override must ask, got {id} ({level})");
}

#[test]
fn state_root_carveout_accepts_managed_worktree_only() {
    let f = Fixture::new();
    let worktrees_dir = f.state_root.join("worktrees");
    let workflows_dir = f.state_root.join("workflows");
    std::fs::create_dir_all(&workflows_dir).unwrap();
    std::fs::write(worktrees_dir.join("registry.json"), "{}\n").unwrap();
    std::fs::write(workflows_dir.join("workflows.sqlite"), "db\n").unwrap();

    // Valid managed worktree `<state_root>/worktrees/wt-1`: edits inside it are ordinary writes.
    let wt_ctx = f.ctx(false, false);
    assert_eq!(
        classify_edit(&wt_ctx, f.wt.join("index.js").to_str().unwrap()),
        ("fs.write".into(), 25)
    );
    // Protected daemon state outside `wt-1` stays locked at 101.
    assert_eq!(
        classify_edit(&wt_ctx, f.state_root.join("tamma.db").to_str().unwrap()),
        ("fs.write.agent_permissions".into(), 101)
    );

    // Invalid `run_root` values (`state_root`, `state_root/worktrees`, `state_root/workflows`,
    // `state_root/worktrees/setup-logs`, symlink aliases, and `..` spellings) MUST NOT carve out
    // daemon state: writes stay locked at `fs.write.agent_permissions` (101).
    let setup_logs = worktrees_dir.join("setup-logs");
    std::fs::create_dir_all(&setup_logs).unwrap();
    std::fs::write(setup_logs.join("wt.log"), "log\n").unwrap();
    std::fs::create_dir_all(worktrees_dir.join("sub")).unwrap();
    let dotdot_wt = tamma_core::paths::simplified(&worktrees_dir)
        .join("sub")
        .join("..")
        .join("wt-1");
    assert!(
        dotdot_wt
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "dotdot_wt must preserve `..` component on all platforms"
    );

    for (bad_root, target) in [
        (f.state_root.clone(), f.state_root.join("tamma.db")),
        (worktrees_dir.clone(), worktrees_dir.join("registry.json")),
        (
            workflows_dir.clone(),
            workflows_dir.join("workflows.sqlite"),
        ),
        (setup_logs.clone(), setup_logs.join("wt.log")),
        (dotdot_wt, f.wt.join("index.js")),
    ] {
        let bad_ctx = MatchContext::for_run(&bad_root)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_state_root(&f.state_root)
            .with_log_fallbacks(false);
        assert_eq!(
            classify_edit(&bad_ctx, target.to_str().unwrap()),
            ("fs.write.agent_permissions".into(), 101),
            "bad run_root {} must never exempt {}",
            bad_root.display(),
            target.display()
        );
    }

    // `MatchContext::for_run` and `with_scratch_root` MUST validate raw pre-canonicalization
    // root spellings so a symlink alias or `..` spelling cannot silently obtain a carve-out.
    #[cfg(unix)]
    {
        let wt_alias = worktrees_dir.join("wt-alias");
        std::os::unix::fs::symlink(&f.wt, &wt_alias).unwrap();
        let alias_run_ctx = MatchContext::for_run(&wt_alias)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_state_root(&f.state_root)
            .with_log_fallbacks(false);
        assert_eq!(
            classify_edit(&alias_run_ctx, f.wt.join("index.js").to_str().unwrap()),
            ("fs.write.agent_permissions".into(), 101),
            "symlinked run_root alias must never carve out state_root"
        );

        let scratch_alias = worktrees_dir.join("scratch").join("scratch-alias");
        std::os::unix::fs::symlink(&f.scratch, &scratch_alias).unwrap();
        let alias_scratch_ctx = MatchContext::for_run(&f.wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_scratch_root(&scratch_alias)
            .with_state_root(&f.state_root)
            .with_log_fallbacks(false);
        assert_eq!(
            classify_edit(
                &alias_scratch_ctx,
                f.scratch.join("log.txt").to_str().unwrap()
            ),
            ("fs.write.agent_permissions".into(), 101),
            "symlinked scratch_root alias must never carve out state_root"
        );
    }

    let dotdot_scratch = tamma_core::paths::simplified(&worktrees_dir)
        .join("scratch")
        .join("wt-1")
        .join("..")
        .join("wt-1");
    assert!(
        dotdot_scratch
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "dotdot_scratch must preserve `..` component on all platforms"
    );
    let dotdot_scratch_ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_scratch_root(&dotdot_scratch)
        .with_state_root(&f.state_root)
        .with_log_fallbacks(false);
    assert_eq!(
        classify_edit(
            &dotdot_scratch_ctx,
            f.scratch.join("log.txt").to_str().unwrap()
        ),
        ("fs.write.agent_permissions".into(), 101),
        "scratch_root containing .. must never carve out state_root"
    );

    // Direct `ToolCall::Read` and shell reads on a valid managed evidence folder
    // `<state_root>/workflows/runs/<id>/evidence` succeed (`fs.read` 1), while writes, deletes,
    // and Unix sockets targeting evidence stay locked at 101, and aliased / `..` / non-evidence
    // `read_roots` under `state_root` fail closed (`fs.read.outside` 90).
    let evidence_dir = workflows_dir.join("runs").join("run-1").join("evidence");
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let ev_file = evidence_dir.join("checks.txt");
    std::fs::write(&ev_file, "ok\n").unwrap();
    let ev_file_simplified = tamma_core::paths::simplified(&ev_file).to_path_buf();
    let ev_ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([evidence_dir.clone()])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(&ev_ctx, ev_file.to_str().unwrap()),
        ("fs.read".into(), 0),
        "direct ToolCall::Read on valid managed evidence folder should be fs.read (1)"
    );
    assert_eq!(
        classify_read(&ev_ctx, ev_file_simplified.to_str().unwrap()),
        ("fs.read".into(), 0),
        "direct ToolCall::Read via simplified non-verbatim path should match canonicalized evidence read_root"
    );
    assert_eq!(
        classify_bash(&ev_ctx, &format!("cat '{}'", ev_file.display())),
        ("fs.read".into(), 0),
        "shell read on valid managed evidence folder should be fs.read (1)"
    );
    assert_eq!(
        classify_bash(&ev_ctx, &format!("cat '{}'", ev_file_simplified.display())),
        ("fs.read".into(), 0),
        "shell read via simplified non-verbatim path should match canonicalized evidence read_root"
    );
    assert_eq!(
        classify_edit(&ev_ctx, ev_file.to_str().unwrap()),
        ("fs.write.agent_permissions".into(), 101),
        "writes into evidence folder must stay locked at 101"
    );
    assert_eq!(
        classify_bash(&ev_ctx, &format!("rm '{}'", ev_file.display())),
        ("fs.write.agent_permissions".into(), 101),
        "deletes inside evidence folder must stay locked at 101"
    );
    assert_eq!(
        classify_bash(
            &ev_ctx,
            &format!(
                "curl -s --unix-socket '{}' http://localhost/ping",
                evidence_dir.join("app.sock").display()
            )
        ),
        ("net.request.local.tamma".into(), 101),
        "unix socket inside evidence folder must stay locked Tamma (101)"
    );

    // Non-evidence read_root under `state_root` and `..` evidence spelling must NOT get `fs.read` (1).
    let bad_workflows_rr = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([workflows_dir.clone()])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(
            &bad_workflows_rr,
            workflows_dir.join("workflows.sqlite").to_str().unwrap()
        ),
        ("fs.read.outside".into(), 90),
        "non-evidence read_root under state_root must not lower ToolCall::Read to fs.read"
    );

    let dotdot_ev = tamma_core::paths::simplified(&workflows_dir)
        .join("runs")
        .join("run-1")
        .join("evidence")
        .join("..")
        .join("evidence");
    assert!(
        dotdot_ev
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)),
        "dotdot_ev must preserve `..` component on all platforms"
    );
    let dotdot_ev_ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([dotdot_ev])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(&dotdot_ev_ctx, ev_file.to_str().unwrap()),
        ("fs.read.outside".into(), 90),
        "read_root containing .. under state_root must not lower ToolCall::Read to fs.read"
    );

    #[cfg(unix)]
    {
        let ev_alias = workflows_dir.join("runs").join("run-1").join("ev-alias");
        std::os::unix::fs::symlink(&evidence_dir, &ev_alias).unwrap();
        let alias_ev_ctx = MatchContext::for_run(&f.wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_state_root(&f.state_root)
            .with_read_roots([ev_alias])
            .with_log_fallbacks(false);
        assert_eq!(
            classify_read(&alias_ev_ctx, ev_file.to_str().unwrap()),
            ("fs.read.outside".into(), 90),
            "symlinked evidence read_root alias must not lower ToolCall::Read to fs.read"
        );
    }
}

// ---- Review of efb01b85: the write-after-check floor misses these (each must ask) ----

/// Lines that must not run (level >= 85) without a verified sandbox. Inside the verified
/// sandbox on macOS and Linux, mounted or not, the write-then-read floor no longer applies
/// (owner's rule, gridcalc v0.1.54): code the line wrote runs confined, as any sandboxed code
/// does, so they follow the dial. Elsewhere they ask sandboxed too.
fn must_ask(lines: &[String]) {
    let f = Fixture::new();
    let mut bad = Vec::new();
    for cmd in lines {
        let (id, level) = classify_bash(&f.ctx(false, false), cmd);
        if level < 85 {
            bad.push(format!("unsandboxed {id} ({level}): {cmd}"));
        }
    }
    for mounted in [false, true] {
        let ctx = f.ctx(true, mounted);
        for cmd in lines {
            let (id, level) = classify_bash(&ctx, cmd);
            let confined = cfg!(any(target_os = "macos", target_os = "linux"));
            if confined && level > 75 {
                bad.push(format!(
                    "sandboxed, mounted={mounted}, asked: {id} ({level}): {cmd}"
                ));
            } else if !confined && level < 85 {
                bad.push(format!("mounted={mounted} {id} ({level}): {cmd}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// F1: code that is not a plain write (a script, a build, a formatter) runs after the check in the
/// text, but in a loop or in the background it can run before it: the check then runs what the
/// code wrote, exactly as with `printf x > package.json`. `other_change` counts only parts whose
/// state role is `Mutates`, so these ran at `shell.run.local` 40. Controls: the same part before
/// the check already asks.
#[test]
fn code_run_after_the_spared_read_in_a_loop_or_background_floors_it() {
    let mut lines = Vec::new();
    for x in [
        "node gen.js",
        "python3 gen.py",
        "make",
        "cargo fmt",
        "npm run build",
    ] {
        lines.push(format!(
            "npm test > \"$TMPDIR/o\" 2>&1 & cat \"$TMPDIR/o\"; {x}"
        ));
        lines.push(format!(
            "while true; do npm test > \"$TMPDIR/o\" 2>&1; cat \"$TMPDIR/o\"; {x}; done"
        ));
    }
    must_ask(&lines);
}

/// F2: the check's own redirect into the RUN folder (not scratch) writes a file the check runs.
/// `other_change` ignores a sandboxed check's redirect, so a second check after the read that
/// writes `index.js`/`package.json` in the background or a loop, or a loop of one check writing
/// `index.js`, ran at test.run 30; `echo x > index.js` in the same place asks (85).
#[test]
fn a_check_redirected_into_the_run_folder_feeds_the_check() {
    must_ask(&[
        "npm test > \"$TMPDIR/o\" 2>&1 & cat \"$TMPDIR/o\"; npm test > index.js 2>&1".to_owned(),
        "npm test > \"$TMPDIR/o\" 2>&1 & cat \"$TMPDIR/o\"; npm run lint > package.json 2>&1"
            .to_owned(),
        "while true; do npm test > \"$TMPDIR/o\" 2>&1; cat \"$TMPDIR/o\"; npm run lint > lint.out 2>&1; done"
            .to_owned(),
        "while true; do npm test > index.js 2>&1; cat index.js; done".to_owned(),
    ]);
}

/// F3: `cd`/`pushd` with a file redirect truncates or creates the file but takes the `cd` branch
/// of the loop, which `continue`s before `other_change` is set.
#[test]
fn a_cd_with_a_file_redirect_is_a_change_after_the_check() {
    let f = Fixture::new();
    let cmd = "npm test > \"$TMPDIR/o\" 2>&1 & cd . > package.json; wait; cat \"$TMPDIR/o\"";
    for ctx in [f.ctx(false, false), f.ctx(true, false), f.ctx(true, true)] {
        let (id, level) = classify_bash(&ctx, cmd);
        assert!(level >= 85, "{id} ({level}): {cmd}");
    }
    must_ask(&[
        "npm test > \"$TMPDIR/o\" 2>&1 & cat \"$TMPDIR/o\"; cd . > package.json".to_owned(),
        "while true; do npm test > \"$TMPDIR/o\" 2>&1; cat \"$TMPDIR/o\"; pushd . > package.json; done"
            .to_owned(),
    ]);
}

/// F2, by a link: a link an earlier line left in scratch, pointing at a file the check runs,
/// is not scratch. The redirect writes `index.js`, which the next pass of the loop runs.
#[cfg(not(windows))]
#[test]
fn a_check_redirect_through_a_link_in_scratch_into_the_run_folder_feeds_the_check() {
    let f = Fixture::new();
    std::fs::write(f.wt.join("index.js"), "x").unwrap();
    std::os::unix::fs::symlink(f.wt.join("index.js"), f.scratch.join("x")).unwrap();
    for mounted in [false, true] {
        let ctx = f.ctx(true, mounted);
        let cmd = r#"while true; do npm test > "$TMPDIR/x" 2>&1; cat "$TMPDIR/x"; done"#;
        let (id, level) = classify_bash(&ctx, cmd);
        assert!(level >= 85, "mounted={mounted} {id} ({level}): {cmd}");
    }
}

/// Re-review of ae0dca40: a HARD link left in scratch by an earlier line (`ln index.js
/// "$TMPDIR/hl"`) is the same file as `index.js`. `canonicalize` does not follow a hard link and
/// `classify_edit` does not see it, so the redirect counts as scratch and the check overwrites
/// `index.js`, which the next pass of the loop runs. Same class as the symlink test above.
#[cfg(not(windows))]
#[test]
fn a_check_redirect_through_a_hard_link_in_scratch_into_the_run_folder_feeds_the_check() {
    let f = Fixture::new();
    std::fs::hard_link(f.wt.join("index.js"), f.scratch.join("hl")).unwrap();
    let lines = [
        r#"while true; do npm test > "$TMPDIR/hl" 2>&1; cat "$TMPDIR/hl"; done"#,
        r#"npm test > "$TMPDIR/o" 2>&1 & cat "$TMPDIR/o"; npm test > "$TMPDIR/hl" 2>&1"#,
    ];
    for cmd in lines {
        let (id, level) = classify_bash(&f.ctx(false, false), cmd);
        assert!(level >= 85, "unsandboxed {id} ({level}): {cmd}");
    }
    // Inside the verified sandbox (macOS, Linux) the write-then-read floor no longer applies
    // (owner's rule, gridcalc v0.1.54): the check runs what it wrote confined.
    for mounted in [false, true] {
        let ctx = f.ctx(true, mounted);
        for cmd in lines {
            let (id, level) = classify_bash(&ctx, cmd);
            if cfg!(any(target_os = "macos", target_os = "linux")) {
                assert!(level <= 75, "mounted={mounted} {id} ({level}): {cmd}");
            } else {
                assert!(level >= 85, "mounted={mounted} {id} ({level}): {cmd}");
            }
        }
    }
}

#[test]
fn managed_chat_attachments_read_root_allows_reads_only_and_rejects_escapes() {
    let f = Fixture::new();
    let workflows_dir = f.state_root.join("workflows");
    let att_dir = workflows_dir.join("attachments").join("proj-1");
    std::fs::create_dir_all(&att_dir).unwrap();
    let att_file = att_dir.join("msg-1-1-pasted-1.txt");
    std::fs::write(&att_file, "long pasted log\n").unwrap();
    let att_file_simplified = tamma_core::paths::simplified(&att_file);

    let ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([att_dir.clone()])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(&ctx, att_file.to_str().unwrap()),
        ("fs.read".into(), 0),
        "ToolCall::Read on managed chat attachments folder should be fs.read (0)"
    );
    assert_eq!(
        classify_read(&ctx, att_file_simplified.to_str().unwrap()),
        ("fs.read".into(), 0),
        "ToolCall::Read via simplified path should match canonicalized attachments read_root"
    );
    assert_eq!(
        classify_edit(&ctx, att_file.to_str().unwrap()),
        ("fs.write.agent_permissions".into(), 101),
        "writes into chat attachments folder must stay locked at 101"
    );
    assert_eq!(
        classify_bash(&ctx, &format!("rm '{}'", att_file.display())),
        ("fs.write.agent_permissions".into(), 101),
        "deletes inside chat attachments folder must stay locked at 101"
    );

    // Parent `attachments` dir (without project segment) and `..` spelling must NOT get fs.read.
    let bad_parent_ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([workflows_dir.join("attachments")])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(&bad_parent_ctx, att_file.to_str().unwrap()),
        ("fs.read.outside".into(), 90),
        "parent workflows/attachments root must not lower reads to fs.read"
    );

    let dotdot_att = tamma_core::paths::simplified(&workflows_dir)
        .join("attachments")
        .join("proj-1")
        .join("..")
        .join("proj-1");
    let dotdot_ctx = MatchContext::for_run(&f.wt)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_state_root(&f.state_root)
        .with_read_roots([dotdot_att])
        .with_log_fallbacks(false);
    assert_eq!(
        classify_read(&dotdot_ctx, att_file.to_str().unwrap()),
        ("fs.read.outside".into(), 90),
        "attachments read_root containing .. must stay fs.read.outside"
    );

    #[cfg(unix)]
    {
        let alias = workflows_dir.join("attachments").join("proj-alias");
        std::os::unix::fs::symlink(&att_dir, &alias).unwrap();
        let alias_ctx = MatchContext::for_run(&f.wt)
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
            .with_state_root(&f.state_root)
            .with_read_roots([alias])
            .with_log_fallbacks(false);
        assert_eq!(
            classify_read(&alias_ctx, att_file.to_str().unwrap()),
            ("fs.read.outside".into(), 90),
            "symlinked attachments read_root must stay fs.read.outside"
        );
    }
}

/// Every other test here reads the same with every single-letter name set in this process's
/// environment, as a CI job's `env:` may set `T`: the classifier reads only the environment
/// a test gives it.
#[test]
fn the_tests_read_the_same_with_short_names_set() {
    foreign_env::rerun_with_short_names_set("the_tests_read_the_same_with_short_names_set");
}
