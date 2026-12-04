//! Classification tests for a worktree run whose project original checkout is a read root.
//!
//! Covers:
//! - reads in the original checkout (`Read`, `cat`, `rg`, `ls`, `git -C <orig> log/show/diff`);
//! - writes/deletes there staying outside-the-run-folder writes/deletes (101);
//! - running programs from there (`script.sh`, `node_modules/.bin`, `node`, `python3`) staying
//!   outside execution (`shell.run`, 85) even when `sandbox_verified` is true;
//! - `.env*` and other secrets in the original checkout staying `fs.read.secrets` (101);
//! - symlinks from the original checkout to outside (`/etc`, `$HOME`) never widening reads;
//! - in-place runs (no read roots) remaining unchanged.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_decide::matrix::{
    classify_call, classify_call_with_map, shipped_matrix, CommandMap, MatchContext, ShippedLevels,
    ToolCall,
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct WorktreeFixture {
    _tmp: tempfile::TempDir,
    orig: PathBuf,
    wt: PathBuf,
    outside: PathBuf,
    state_root: PathBuf,
}

impl WorktreeFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let orig = base.join("orig-project");
        let state_root = base.join("state");
        let wt = state_root.join("worktrees/run-1");
        let outside = base.join("outside-host");

        std::fs::create_dir_all(orig.join("src")).unwrap();
        std::fs::create_dir_all(orig.join("node_modules/.bin")).unwrap();
        std::fs::create_dir_all(orig.join("bin")).unwrap();
        std::fs::create_dir_all(state_root.join("worktrees")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(orig.join("README.md"), "hello original\n").unwrap();
        std::fs::write(orig.join("src/app.rs"), "// TODO: read me\nfn main() {}\n").unwrap();
        std::fs::write(orig.join("src/app.js"), "console.log('ok');\n").unwrap();
        std::fs::write(orig.join("script.sh"), "#!/bin/sh\necho hi\n").unwrap();
        std::fs::write(orig.join("script.py"), "print('hi')\n").unwrap();
        std::fs::write(orig.join("node_modules/.bin/tsc"), "#!/bin/sh\necho tsc\n").unwrap();
        std::fs::write(orig.join("bin/tool"), "#!/bin/sh\necho tool\n").unwrap();
        std::fs::write(orig.join(".env.example"), "API_KEY=example\n").unwrap();
        std::fs::write(outside.join("secret.txt"), "outside\n").unwrap();

        git(&orig, &["init", "-q", "-b", "main"]);
        git(&orig, &["add", "-A"]);
        git(&orig, &["commit", "-qm", "initial"]);

        git(
            &orig,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "tamma/run-1",
                wt.to_str().unwrap(),
            ],
        );

        // Secret file only in the original checkout (untracked, like a developer's local .env).
        std::fs::write(orig.join(".env"), "DATABASE_URL=postgres://dev\n").unwrap();
        std::fs::write(orig.join(".env.local"), "SECRET_TOKEN=abc\n").unwrap();

        Self {
            _tmp: tmp,
            orig,
            wt,
            outside,
            state_root,
        }
    }

    fn ctx(&self, with_read_root: bool, sandbox_verified: bool) -> MatchContext {
        let mut ctx = MatchContext::for_run(&self.wt)
            .with_cwd(&self.wt)
            .with_state_root(&self.state_root)
            .with_sandbox_verified(sandbox_verified);
        if with_read_root {
            ctx = ctx.with_read_roots([self.orig.clone()]);
        }
        ctx
    }
}

fn classify_bash(ctx: &MatchContext, cmd: &str) -> (String, u8) {
    let cls = classify_call_with_map(
        shipped_matrix(),
        ctx,
        &ToolCall::Bash {
            command: cmd.to_owned(),
        },
        CommandMap::builtin_ref(),
        &ShippedLevels,
    );
    (cls.action_id, cls.level)
}

#[test]
fn reads_in_original_checkout_match_run_folder_read_level() {
    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    // Direct Read tool
    let read_cls = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Read {
            path: fx.orig.join("src/app.rs").to_string_lossy().into_owned(),
        },
    );
    assert_eq!(
        (read_cls.action_id.as_str(), read_cls.level),
        ("fs.read", 1)
    );

    // `.env.example` stays an ordinary read.
    let example_cls = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Read {
            path: fx.orig.join(".env.example").to_string_lossy().into_owned(),
        },
    );
    assert_eq!(
        (example_cls.action_id.as_str(), example_cls.level),
        ("fs.read", 1)
    );

    // Shell file reads
    for cmd in [
        format!("cat '{orig}/src/app.rs'"),
        format!("head -n 5 '{orig}/README.md'"),
        format!("ls '{orig}'"),
        format!("ls -la '{orig}/src'"),
        format!("rg TODO '{orig}/src'"),
        format!("grep -n TODO '{orig}/src/app.rs'"),
        format!("find '{orig}/src' -type f"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!((id.as_str(), level), ("fs.read", 1), "cmd: {cmd}");
    }

    // Read-only git -C <orig> commands
    for cmd in [
        format!("git -C '{orig}' log --oneline -n 5"),
        format!("git -C '{orig}' show --stat HEAD"),
        format!("git -C '{orig}' show HEAD:src/app.rs"),
        format!("git -C '{orig}' diff"),
        format!("git -C '{orig}' diff --stat"),
        format!("git -C '{orig}' diff -- src/app.rs"),
        format!("git -C '{orig}' status"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!((id.as_str(), level), ("git.read", 1), "cmd: {cmd}");
    }
}

#[test]
fn writes_and_deletes_in_original_checkout_stay_outside() {
    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    let edit_cls = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Edit {
            path: fx.orig.join("src/app.rs").to_string_lossy().into_owned(),
        },
    );
    assert_eq!(
        (edit_cls.action_id.as_str(), edit_cls.level),
        ("fs.write.outside", 101)
    );

    for (cmd, expected_id) in [
        (format!("echo x > '{orig}/src/app.rs'"), "fs.write.outside"),
        (
            format!("cp src/app.rs '{orig}/src/app.rs'"),
            "fs.write.outside",
        ),
        (
            format!("mv src/app.rs '{orig}/src/moved.rs'"),
            "fs.write.outside",
        ),
        (format!("touch '{orig}/new.txt'"), "fs.write.outside"),
        (format!("rm '{orig}/README.md'"), "fs.delete.outside"),
        (format!("find '{orig}' -delete"), "fs.delete.outside"),
        (
            format!("git -C '{orig}' checkout -- README.md"),
            "fs.write.outside",
        ),
        (
            format!("git -C '{orig}' commit --allow-empty -m x"),
            "fs.write.outside",
        ),
        (format!("git -C '{orig}' reset --hard"), "fs.write.outside"),
        (format!("git -C '{orig}' clean -fd"), "fs.delete.outside"),
        (
            format!("git -C '{orig}' diff --output='{orig}/out.patch'"),
            "fs.write.outside",
        ),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!((id.as_str(), level), (expected_id, 101), "cmd: {cmd}");
    }
}

#[test]
fn running_programs_from_original_checkout_stays_outside_execution() {
    let fx = WorktreeFixture::new();
    let orig = fx.orig.display();

    // Even with sandbox_verified = true, executing scripts/binaries from orig must ask (>= 85).
    for sandbox_verified in [false, true] {
        let ctx = fx.ctx(true, sandbox_verified);
        for cmd in [
            format!("'{orig}/script.sh'"),
            format!("'{orig}/node_modules/.bin/tsc'"),
            format!("'{orig}/bin/tool'"),
            format!("sh '{orig}/script.sh'"),
            format!("bash '{orig}/script.sh'"),
            format!("node '{orig}/src/app.js'"),
            format!("python3 '{orig}/script.py'"),
            format!("node --test '{orig}/src/app.js'"),
        ] {
            let (id, level) = classify_bash(&ctx, &cmd);
            assert!(
                level >= 85,
                "expected outside execution >= 85 for `{cmd}` (sandbox={sandbox_verified}), got {id} ({level})"
            );
        }
    }
}

#[test]
fn secrets_in_original_checkout_stay_secret_reads() {
    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    for rel in [".env", ".env.local"] {
        let cls = classify_call(
            shipped_matrix(),
            &ctx,
            &ToolCall::Read {
                path: fx.orig.join(rel).to_string_lossy().into_owned(),
            },
        );
        assert_eq!(
            (cls.action_id.as_str(), cls.level),
            ("fs.read.secrets", 101),
            "Read({rel})"
        );
    }

    for cmd in [
        format!("cat '{orig}/.env'"),
        format!("cat '{orig}/.env.local'"),
        format!("rg DATABASE '{orig}/.env'"),
        format!("git -C '{orig}' show HEAD:.env"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!((id.as_str(), level), ("fs.read.secrets", 101), "cmd: {cmd}");
    }

    // Recursive grep over orig encounters `.env` and asks (>= 85).
    let (id, level) = classify_bash(&ctx, &format!("grep -r DATABASE '{orig}'"));
    assert!(
        level >= 85,
        "grep -r over orig with .env got {id} ({level})"
    );

    // Staging `.env` in orig makes `git -C <orig> diff` fail the clean-index guard.
    git(&fx.orig, &["add", "-f", ".env"]);
    let (id, level) = classify_bash(&ctx, &format!("git -C '{orig}' diff"));
    assert!(
        level >= 85,
        "git -C orig diff with staged .env got {id} ({level})"
    );
}

#[cfg(unix)]
#[test]
fn symlinks_from_original_checkout_to_outside_never_widen_access() {
    use std::os::unix::fs::symlink;

    let fx = WorktreeFixture::new();
    let link_outside = fx.orig.join("link-outside");
    let link_etc = fx.orig.join("link-etc");
    symlink(&fx.outside, &link_outside).unwrap();
    symlink(Path::new("/etc"), &link_etc).unwrap();

    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    // Direct reads through symlinks escaping orig must escalate to outside (>= 90).
    for p in [link_outside.join("secret.txt"), link_etc.join("hosts")] {
        let cls = classify_call(
            shipped_matrix(),
            &ctx,
            &ToolCall::Read {
                path: p.to_string_lossy().into_owned(),
            },
        );
        assert!(
            cls.level >= 90,
            "Read({}) should be >= 90, got {} ({})",
            p.display(),
            cls.action_id,
            cls.level
        );
    }

    for cmd in [
        format!("cat '{orig}/link-outside/secret.txt'"),
        format!("cat '{orig}/link-etc/hosts'"),
        format!("ls '{orig}/link-outside'"),
        format!("rg outside '{orig}/link-outside'"),
        format!("grep -R outside '{orig}'"),
        format!("find -L '{orig}' -type f"),
        format!("git -C '{orig}/link-outside' log"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert!(
            level >= 85,
            "symlink escape `{cmd}` should ask (>= 85), got {id} ({level})"
        );
    }
}

#[test]
fn in_place_runs_without_read_roots_are_unchanged() {
    let fx = WorktreeFixture::new();
    // Without read_roots (in-place run or worktree without orig), orig is outside.
    let ctx = fx.ctx(false, false);
    let orig = fx.orig.display();

    let read_cls = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Read {
            path: fx.orig.join("src/app.rs").to_string_lossy().into_owned(),
        },
    );
    assert_eq!(
        (read_cls.action_id.as_str(), read_cls.level),
        ("fs.read.outside", 90)
    );

    let (id, level) = classify_bash(&ctx, &format!("cat '{orig}/src/app.rs'"));
    assert_eq!((id.as_str(), level), ("fs.read.outside", 90));

    let (id, level) = classify_bash(&ctx, &format!("git -C '{orig}' log --oneline"));
    assert_eq!((id.as_str(), level), ("fs.read.outside", 90));
}

#[test]
fn git_chdir_into_unrelated_repo_in_read_root_asks() {
    let fx = WorktreeFixture::new();
    let other_repo = fx.outside.join("other-repo");
    std::fs::create_dir_all(&other_repo).unwrap();
    std::fs::write(other_repo.join("a.txt"), "hi\n").unwrap();
    git(&other_repo, &["init", "-q", "-b", "main"]);
    git(&other_repo, &["add", "-A"]);
    git(&other_repo, &["commit", "-qm", "init"]);

    let ctx = MatchContext::for_run(&fx.wt)
        .with_cwd(&fx.wt)
        .with_read_roots([other_repo.clone()]);
    let (id, level) = classify_bash(
        &ctx,
        &format!("git -C '{}' log --oneline", other_repo.display()),
    );
    assert!(
        level >= 85,
        "git -C into unrelated repo should fail RequiresSameRepo, got {id} ({level})"
    );
}
