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
#![allow(clippy::disallowed_types)]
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
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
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
            .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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
        ("fs.read", 0)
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
        ("fs.read", 0)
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
        assert_eq!((id.as_str(), level), ("fs.read", 0), "cmd: {cmd}");
    }

    // Read-only git -C <orig> commands (index-refreshing `status` / working-tree `diff` require
    // `--no-optional-locks` on a read root so `.git/index` in the original checkout is never written).
    for cmd in [
        format!("git -C '{orig}' log --oneline -n 5"),
        format!("git -C '{orig}' show --stat HEAD"),
        format!("git -C '{orig}' show HEAD:src/app.rs"),
        format!("git --no-optional-locks -C '{orig}' diff"),
        format!("git --no-optional-locks -C '{orig}' diff --stat"),
        format!("git --no-optional-locks -C '{orig}' diff -- src/app.rs"),
        format!("git -C '{orig}' diff --cached"),
        format!("git --no-optional-locks -C '{orig}' status"),
        format!("git --no-optional-locks -c core.fsmonitor=false -C '{orig}' status"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!((id.as_str(), level), ("git.read", 0), "cmd: {cmd}");
    }

    // Plain `git -C <orig> status` and working-tree `git -C <orig> diff` without
    // `--no-optional-locks` can rewrite `<orig>/.git/index` and must classify as outside writes.
    for cmd in [
        format!("git -C '{orig}' status"),
        format!("git -C '{orig}' diff"),
        format!("git -C '{orig}' diff --stat"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!(
            (id.as_str(), level),
            ("fs.write.outside", 101),
            "index-refreshing git read without --no-optional-locks must be 101: {cmd}"
        );
    }
}

#[test]
fn writes_and_deletes_in_original_checkout_stay_outside() {
    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    for rel in ["src/app.rs", ".env", "src/a.js"] {
        let edit_cls = classify_call(
            shipped_matrix(),
            &ctx,
            &ToolCall::Edit {
                path: fx.orig.join(rel).to_string_lossy().into_owned(),
            },
        );
        assert_eq!(
            (edit_cls.action_id.as_str(), edit_cls.level),
            ("fs.write.outside", 101),
            "Edit({rel}) in orig must be fs.write.outside (101)"
        );
    }

    for (cmd, expected_id) in [
        (format!("echo x > '{orig}/src/app.rs'"), "fs.write.outside"),
        (format!("echo x > '{orig}/src/a.js'"), "fs.write.outside"),
        (format!("echo x > '{orig}/.env'"), "fs.write.outside"),
        (format!("echo x >> '{orig}/.env'"), "fs.write.outside"),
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

    // Recursive search over orig encountering `.env` MUST stay `fs.read.secrets` (101), never 85.
    for cmd in [
        format!("grep -r DATABASE '{orig}'"),
        format!("grep -rn DATABASE '{orig}'"),
        format!("rg --hidden DATABASE '{orig}'"),
        format!("rg -uu DATABASE '{orig}'"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "recursive search over orig with .env must be 101: {cmd}"
        );
    }

    // Staging `.env` in orig makes `git --no-optional-locks -C <orig> diff` fail the clean-index guard.
    git(&fx.orig, &["add", "-f", ".env"]);
    let (id, level) = classify_bash(&ctx, &format!("git --no-optional-locks -C '{orig}' diff"));
    assert!(
        level >= 85,
        "git --no-optional-locks -C orig diff with staged .env got {id} ({level})"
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

    // `.env.example` symlinked to `.env` must NEVER suppress `fs.read.secrets` (101).
    std::fs::remove_file(fx.orig.join(".env.example")).unwrap();
    symlink(fx.orig.join(".env"), fx.orig.join(".env.example")).unwrap();

    // Hard link inside orig pointing to an outside file must be rejected at 101.
    let hardlink_outside = fx.orig.join("src/hardlinked.rs");
    std::fs::hard_link(fx.outside.join("secret.txt"), &hardlink_outside).unwrap();

    let ctx = fx.ctx(true, false);
    let orig = fx.orig.display();

    // `.env.example -> .env` alias stays `fs.read.secrets` (101) for both Read and shell cat.
    let alias_cls = classify_call(
        shipped_matrix(),
        &ctx,
        &ToolCall::Read {
            path: fx.orig.join(".env.example").to_string_lossy().into_owned(),
        },
    );
    assert_eq!(
        (alias_cls.action_id.as_str(), alias_cls.level),
        ("fs.read.secrets", 101),
        ".env.example -> .env must stay fs.read.secrets (101)"
    );
    let (id, level) = classify_bash(&ctx, &format!("cat '{orig}/.env.example'"));
    assert_eq!((id.as_str(), level), ("fs.read.secrets", 101));

    // Direct reads through symlinks escaping orig or hard links inside orig must fail closed at 101.
    for p in [
        link_outside.join("secret.txt"),
        link_etc.join("hosts"),
        hardlink_outside.clone(),
    ] {
        let cls = classify_call(
            shipped_matrix(),
            &ctx,
            &ToolCall::Read {
                path: p.to_string_lossy().into_owned(),
            },
        );
        assert_eq!(
            cls.level,
            101,
            "Read({}) should be 101, got {} ({})",
            p.display(),
            cls.action_id,
            cls.level
        );
    }

    for cmd in [
        format!("cat '{orig}/link-outside/secret.txt'"),
        format!("cat '{orig}/link-etc/hosts'"),
        format!("cat '{orig}/src/hardlinked.rs'"),
        format!("ls '{orig}/link-outside'"),
        format!("rg outside '{orig}/link-outside'"),
        format!("rg outside '{orig}/src'"),
        format!("grep -R outside '{orig}'"),
        format!("find -L '{orig}' -type f"),
        format!("git -C '{orig}/link-outside' log"),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert!(
            level >= 85,
            "symlink/hardlink escape `{cmd}` should ask (>= 85), got {id} ({level})"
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
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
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

#[cfg(unix)]
#[test]
fn recursive_search_via_symlink_alias_and_git_hardlink_stay_at_101() {
    use std::os::unix::fs::symlink;

    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false);

    // 1. A symlink alias pointing into the read root (both from outside and from inside the
    //    worktree) must still run the read-root secret scan and classify as `fs.read.secrets` (101).
    let alias_outside = fx.outside.join("alias-to-orig");
    let alias_in_wt = fx.wt.join("alias-to-orig");
    symlink(&fx.orig, &alias_outside).unwrap();
    symlink(&fx.orig, &alias_in_wt).unwrap();

    for cmd in [
        format!("grep -r DATABASE '{}'", alias_outside.display()),
        format!("rg --hidden DATABASE '{}'", alias_outside.display()),
        format!("grep -r DATABASE '{}'", alias_in_wt.display()),
        format!("rg --hidden DATABASE '{}'", alias_in_wt.display()),
    ] {
        let (id, level) = classify_bash(&ctx, &cmd);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "recursive search via symlink alias into read root must be 101: {cmd}"
        );
    }

    // 2. Even when `.env`/`.env.local` are removed from `orig`, a hard link planted inside
    //    `orig/.git/` must be caught by dotfile-traversing recursive searches and classify at 101
    //    (never exempted as a `.git` descendant).
    std::fs::remove_file(fx.orig.join(".env")).unwrap();
    std::fs::remove_file(fx.orig.join(".env.local")).unwrap();
    let git_hl = fx.orig.join(".git/hardlinked-leak");
    std::fs::hard_link(fx.outside.join("secret.txt"), &git_hl).unwrap();

    // Fresh context so tree-walk cache reflects the updated directory state.
    let ctx_fresh = fx.ctx(true, false);
    for cmd in [
        format!("grep -r secret '{}'", fx.orig.display()),
        format!("rg --hidden secret '{}'", fx.orig.display()),
    ] {
        let (id, level) = classify_bash(&ctx_fresh, &cmd);
        assert_eq!(
            (id.as_str(), level),
            ("fs.read.secrets", 101),
            "hard link inside orig/.git must be caught at 101: {cmd}"
        );
    }
    let scan = tamma_decide::matrix::scan_search_dir_for_protection(
        shipped_matrix(),
        &ctx_fresh,
        &fx.orig,
    )
    .expect("scan_search_dir_for_protection must catch hard link inside orig/.git");
    assert_eq!(
        (scan.action_id.as_str(), scan.level),
        ("fs.read.secrets", 101)
    );
}

#[test]
fn reads_run_from_inside_the_original_checkout_are_reads() {
    let fx = WorktreeFixture::new();
    let ctx = fx.ctx(true, false).with_project_root(&fx.wt);
    let o = fx.orig.display();
    for (cmd, action, level) in [
        (format!("cd '{o}' && ls"), "fs.read", 0),
        (format!("cd '{o}' && ls && cat README.md"), "fs.read", 0),
        (format!("cd '{o}'; ls -la src"), "fs.read", 0),
        (format!("cd '{o}' && rg TODO"), "fs.read", 0),
        (format!("cd '{o}' && git log --oneline -5"), "git.read", 0),
        (
            format!("cd '{o}' && git --no-optional-locks status"),
            "git.read",
            0,
        ),
        // `git status` may rewrite the person's index, as with `git -C`.
        (format!("cd '{o}' && git status"), "fs.write.outside", 101),
        (
            format!("cd '{o}' && git commit -m x"),
            "fs.write.outside",
            101,
        ),
        (format!("cd '{o}' && touch x"), "fs.write.outside", 101),
        (
            format!("cd '{o}' && {} README.md", "rm"),
            "fs.delete.outside",
            101,
        ),
        (format!("cd '{o}' && echo x > y"), "fs.write.outside", 101),
        (format!("cd '{o}' && cat .env"), "fs.read.secrets", 101),
        (format!("cd '{o}' && npm test"), "shell.run", 85),
        (format!("cd '{o}' && ./script.sh"), "shell.run", 85),
    ] {
        let got = classify_bash(&ctx, &cmd);
        assert_eq!(got, (action.to_owned(), level), "{cmd}");
    }
    // Escaping out of the read root stays outside.
    assert!(
        classify_bash(
            &ctx,
            &format!("cd '{o}' && cat '../outside-host/secret.txt'")
        )
        .1 >= 85
    );
    // Without the read root the same reads stay outside.
    let in_place = fx.ctx(false, false).with_project_root(&fx.wt);
    assert!(classify_bash(&in_place, &format!("cd '{o}' && ls")).1 >= 85);
}
