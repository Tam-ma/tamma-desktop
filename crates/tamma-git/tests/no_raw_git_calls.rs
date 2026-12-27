//! Guard against raw `git` process invocations in production Rust sources and verify
//! `repo_guard::for_checks` disables external monitors, diff/textconv drivers, hooks, and
//! embedded bare repositories.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::repo_guard;
use tamma_git::runner::Git;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if p.is_dir() {
            if matches!(name_s.as_ref(), "tests" | "target") {
                continue;
            }
            walk_rs(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs")
            && !name_s.ends_with("_tests.rs")
            && name_s != "tests.rs"
        {
            out.push(p);
        }
    }
}

/// Scans production code outside `#[cfg(test)]` blocks for raw `Command::new("git")`,
/// `Cmd::new("git")`, or `&["git", ...]` passed to `run_bounded`.
#[test]
fn no_raw_git_invocations_in_production_sources() {
    let root = workspace_root();
    let crates_dir = root.join("crates");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates_dir).unwrap().flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            walk_rs(&src, &mut files);
        }
    }

    let mut violations = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // Only tamma-git's runner may spawn the git binary directly; store_smoke is a test-only module.
        if matches!(
            rel.as_str(),
            "crates/tamma-git/src/runner.rs" | "crates/tammad/src/store_smoke.rs"
        ) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            // Stop at the top-level unit-test module at the bottom of a source file
            // (allowing intermediate `#[allow(...)]` or doc-comment lines before `mod `).
            if !line.starts_with(' ')
                && !line.starts_with('\t')
                && (trimmed == "#[cfg(test)]" || trimmed.starts_with("#[cfg(all(test,"))
                && lines
                    .iter()
                    .skip(idx + 1)
                    .take(5)
                    .any(|next| next.trim_start().starts_with("mod "))
            {
                break;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains("Command::new(\"git\")")
                || trimmed.contains("Cmd::new(\"git\")")
                || (trimmed.contains("run_bounded") && trimmed.contains("\"git\""))
            {
                violations.push(format!("{rel}:{}: {trimmed}", idx + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "raw git invocations found in production code (route through tamma_git::repo_guard::for_checks):\n{}",
        violations.join("\n")
    );
}

#[cfg(unix)]
#[test]
fn for_checks_blocks_fsmonitor_textconv_and_embedded_bare_repo() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let markers = tmp.path().join("markers");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&markers).unwrap();

    let plain = |dir: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@e")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@e")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };

    plain(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.bin"), "v1\n").unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.bin diff=evil\n").unwrap();
    plain(&repo, &["add", "-A"]);
    plain(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);

    let fsm = tmp.path().join("fsm.sh");
    std::fs::write(
        &fsm,
        format!(
            "#!/bin/sh\necho hit > {}/fsm\nprintf '\\0'\nexit 0\n",
            markers.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fsm, std::fs::Permissions::from_mode(0o755)).unwrap();

    let tc = tmp.path().join("tc.sh");
    std::fs::write(
        &tc,
        format!(
            "#!/bin/sh\necho hit > {}/tc\ncat \"$1\"\n",
            markers.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tc, std::fs::Permissions::from_mode(0o755)).unwrap();

    plain(&repo, &["config", "core.fsmonitor", fsm.to_str().unwrap()]);
    plain(
        &repo,
        &["config", "diff.evil.textconv", tc.to_str().unwrap()],
    );
    std::fs::write(repo.join("a.bin"), "v2\n").unwrap();

    let git = Git::system().unwrap();
    let guarded = repo_guard::for_checks(&git, &repo, false).unwrap();
    guarded
        .cmd(&repo)
        .args(["status", "--porcelain"])
        .run()
        .unwrap();
    // Run diff WITHOUT --no-textconv to prove `filters_off` alone disables `diff.evil.textconv`.
    guarded.cmd(&repo).args(["diff", "--stat"]).run().unwrap();

    assert!(
        !markers.join("fsm").exists(),
        "for_checks must not run core.fsmonitor"
    );
    assert!(
        !markers.join("tc").exists(),
        "for_checks must not run diff.*.textconv"
    );

    // Embedded bare repository inside the project must be refused by `safe.bareRepository=explicit`.
    let bare = repo.join("embedded.git");
    std::fs::create_dir_all(&bare).unwrap();
    plain(&bare, &["init", "--bare", "-q"]);
    let bare_out = guarded
        .cmd(&bare)
        .args(["status"])
        .run_allow_fail()
        .unwrap();
    assert_ne!(
        bare_out.code,
        Some(0),
        "safe.bareRepository=explicit must reject running git inside an embedded bare repo"
    );
}
