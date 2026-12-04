//! Tests for per-run private temp folder (`scratch_root`) and sandboxed `/tmp` classification.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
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
        let base = std::fs::canonicalize(tmp.path()).unwrap();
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

    fn ctx(&self, sandbox_verified: bool) -> MatchContext {
        MatchContext::for_run(&self.wt)
            .with_scratch_root(&self.scratch)
            .with_state_root(&self.state_root)
            .with_test_commands(vec![
                vec!["npm".into(), "test".into()],
                vec!["npm".into(), "run".into(), "lint".into()],
            ])
            .with_sandbox_verified(sandbox_verified)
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
fn run_temp_reads_and_writes_are_inside_run_both_via_var_and_literal() {
    let f = Fixture::new();
    let ctx = f.ctx(false);
    let scratch = f.scratch.display();

    // Direct Read / Edit tools (both literal resolved path and $TMPDIR/$TEMP/$TMP).
    for path in [
        format!("{scratch}/log.txt"),
        "$TMPDIR/log.txt".into(),
        "${TMPDIR}/log.txt".into(),
        "$TEMP/log.txt".into(),
        "$TMP/log.txt".into(),
    ] {
        let (id, level) = classify_read(&ctx, &path);
        assert_eq!((id.as_str(), level), ("fs.read", 1), "Read {path}");
        let (id, level) = classify_edit(&ctx, &path);
        assert_eq!((id.as_str(), level), ("fs.write", 25), "Edit {path}");
    }

    // Shell reads & writes via $TMPDIR and literal resolved scratch path.
    for cmd in [
        "cat \"$TMPDIR/log.txt\"".to_owned(),
        format!("cat '{scratch}/log.txt'"),
        "wc -lc \"$TMPDIR/log.txt\"".to_owned(),
        format!("wc -lc '{scratch}/log.txt'"),
        "echo ok > \"$TMPDIR/out.txt\"".to_owned(),
        format!("echo ok > '{scratch}/out.txt'"),
        "npm test > \"$TMPDIR/test.log\" 2>&1; echo exit=$?; grep -E '^ok' \"$TMPDIR/test.log\""
            .to_owned(),
        format!(
            "npm test > '{scratch}/test.log' 2>&1; echo exit=$?; grep -E '^ok' '{scratch}/test.log'"
        ),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert!(
            level <= 75,
            "expected in-run <= 75 for `{cmd}`, got {id} ({level})"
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

    for sandbox in [false, true] {
        let ctx = f.ctx(sandbox);
        for target in [
            link.to_string_lossy().into_owned(),
            "$TMPDIR/escape".into(),
            state_link.to_string_lossy().into_owned(),
            "$TMPDIR/state_link".into(),
        ] {
            let (id, level) = classify_read(&ctx, &target);
            assert!(
                level >= 90,
                "Read symlink escape `{target}` (sandbox={sandbox}) must ask, got {id} ({level})"
            );
            let (id, level) = classify_edit(&ctx, &target);
            assert_eq!(
                level, 101,
                "Edit symlink escape `{target}` (sandbox={sandbox}) must be 101, got {id} ({level})"
            );
        }
        let (id, level) = classify_edit(&ctx, &dangling.to_string_lossy());
        assert_eq!(
            level, 101,
            "Edit dangling symlink escape (sandbox={sandbox}) must be 101, got {id} ({level})"
        );

        let (id, level) = classify_bash(&ctx, "cat \"$TMPDIR/escape\"");
        assert!(
            level >= 90,
            "bash cat symlink escape (sandbox={sandbox}) must ask, got {id} ({level})"
        );
        let (id, level) = classify_bash(&ctx, "echo pwn > \"$TMPDIR/dangling\"");
        assert_eq!(
            level, 101,
            "bash redirect dangling symlink escape (sandbox={sandbox}) must be 101, got {id} ({level})"
        );
    }
}

#[test]
fn literal_tmp_is_outside_when_unsandboxed_and_inside_when_sandboxed() {
    let f = Fixture::new();
    let unsandboxed = f.ctx(false);
    let sandboxed = f.ctx(true);

    // Unsandboxed: literal /tmp and /private/tmp MUST remain outside.
    for path in ["/tmp/tabby-red3.txt", "/private/tmp/tabby-red3.txt"] {
        let (id, level) = classify_read(&unsandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.outside", 90),
            "unsandboxed Read {path}"
        );
        let (id, level) = classify_edit(&unsandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.write.outside", 101),
            "unsandboxed Edit {path}"
        );
    }
    let (id, level) = classify_bash(&unsandboxed, "npm test > /tmp/tabby-red3.txt 2>&1");
    assert_eq!((id.as_str(), level), ("fs.write.outside", 101));
    let (id, level) = classify_bash(&unsandboxed, "wc -lc /tmp/tabby-red3.txt");
    assert_eq!((id.as_str(), level), ("fs.read.outside", 90));
    let (id, level) = classify_bash(&unsandboxed, "rm -rf /tmp/tabby-red3.txt");
    assert_eq!((id.as_str(), level), ("fs.delete.outside", 101));

    // Sandboxed (Unix): literal /tmp and /private/tmp classify as inside the run.
    #[cfg(not(windows))]
    {
        for path in ["/tmp/tabby-red3.txt", "/private/tmp/tabby-red3.txt"] {
            let (id, level) = classify_read(&sandboxed, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.read", 1),
                "sandboxed Read {path}"
            );
            let (id, level) = classify_edit(&sandboxed, path);
            assert_eq!(
                (id.as_str(), level),
                ("fs.write", 25),
                "sandboxed Edit {path}"
            );
        }
        let (id, level) = classify_bash(
            &sandboxed,
            "npm test > /tmp/tabby-red3.txt 2>&1; echo exit=$?; grep -E '^ok' /tmp/tabby-red3.txt",
        );
        assert_eq!((id.as_str(), level), ("test.run", 30));
        let (id, level) = classify_bash(
            &sandboxed,
            "wc -lc /tmp/tabby-red3.txt; grep -n 'failing tests:' /private/tmp/tabby-red3.txt",
        );
        assert_eq!((id.as_str(), level), ("fs.read", 1));
        let (id, level) = classify_bash(&sandboxed, "rm -rf /tmp/tabby-red3.txt");
        assert_eq!((id.as_str(), level), ("fs.delete.untracked", 50));

        // Deleting the temp root itself is still blocked.
        for cmd in ["rm -rf /tmp", "rm -rf /private/tmp", "rm -rf \"$TMPDIR\""] {
            let (id, level) = classify_bash(&sandboxed, cmd);
            assert_eq!(level, 101, "{cmd} must be blocked, got {id} ({level})");
        }
    }
}

#[test]
fn tmp_traversal_escapes_and_secrets_stay_blocked_even_when_sandboxed() {
    let f = Fixture::new();
    let sandboxed = f.ctx(true);

    // Traversal escaping /tmp or /private/tmp must stay outside even with sandbox_verified=true.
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

    // Secrets in /tmp or $TMPDIR still trigger secret / env rules.
    for path in ["/tmp/.env", "$TMPDIR/.env"] {
        let (id, level) = classify_read(&sandboxed, path);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "Read {path}"
        );
        let (id, level) = classify_edit(&sandboxed, path);
        assert_eq!((id.as_str(), level), ("fs.write.env", 85), "Edit {path}");
    }

    // Symlink inside scratch_root accessed via /tmp/<name> when sandbox_verified=true.
    #[cfg(unix)]
    {
        let link = f.scratch.join("mapped_escape");
        std::os::unix::fs::symlink(f.outside.join("secret.txt"), &link).unwrap();
        assert!(Path::new(&link).symlink_metadata().is_ok());
        let (id, level) = classify_read(&sandboxed, "/tmp/mapped_escape");
        assert_eq!((id.as_str(), level), ("fs.read.outside", 90));
        let (id, level) = classify_edit(&sandboxed, "/tmp/mapped_escape");
        assert_eq!((id.as_str(), level), ("fs.write.outside", 101));
    }

    // Overriding TMPDIR in a shell script still blocks.
    let (id, level) = classify_bash(&sandboxed, "TMPDIR=/etc; cat \"$TMPDIR/hosts\"");
    assert!(level >= 85, "TMPDIR override must ask, got {id} ({level})");
}
