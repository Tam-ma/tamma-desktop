//! Name-only hygiene scan against real system Git.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use tamma_git::hygiene::{scan, CheckOutcome, Findings, Report, Scope};
use tamma_git::Git;
use tamma_sensitive_paths::Category;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(dir: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

fn commit_all(dir: &Path, msg: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "--no-verify", "-m", msg]);
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    repo: PathBuf,
}

impl Fx {
    fn new() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = tamma_core::paths::canonicalize(tmp.path()).unwrap();
        let repo = base.join("repo");
        std::fs::create_dir(&repo).unwrap();
        init(&repo);
        write(&repo, "README.md", "hello\n");
        commit_all(&repo, "init");
        Fx {
            _tmp: tmp,
            base,
            repo,
        }
    }

    fn scan(&self) -> (Report, Findings) {
        scan(&Git::system().unwrap(), &self.repo, Scope::Full).unwrap()
    }
}

fn init(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    // Files keep the bytes the test wrote, whatever the machine's core.autocrlf.
    git(repo, &["config", "core.autocrlf", "false"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@example.invalid"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
    // Keep the developer's global excludes out of the test.
    git(repo, &["config", "core.excludesFile", "/dev/null"]);
}

fn paths(f: &Findings) -> Vec<String> {
    let mut v: Vec<String> = f.items.iter().map(|i| i.path.clone()).collect();
    v.sort();
    v
}

#[test]
fn clean_repo_is_clean() {
    let fx = Fx::new();
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::Clean);
    assert_eq!(r.counts.total(), 0);
    assert!(f.items.is_empty());
}

#[test]
fn untracked_and_tracked_secrets() {
    let fx = Fx::new();
    write(&fx.repo, "config/prod.pem", "x");
    commit_all(&fx.repo, "oops");
    write(&fx.repo, ".env", "x");
    write(&fx.repo, ".env.example", "x");
    write(&fx.repo, "keys/deploy.pub", "x");
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::SecretTracked);
    assert_eq!(r.counts.secret, 2);
    assert_eq!(r.tracked_secret, 1);
    assert_eq!(paths(&f), vec![".env", "config/prod.pem"]);
    let tracked: Vec<_> = f.items.iter().filter(|i| i.tracked).collect();
    assert_eq!(tracked.len(), 1);
    assert_eq!(tracked[0].category, Category::Secret);
}

#[test]
fn ignored_files_are_not_gaps() {
    let fx = Fx::new();
    write(&fx.repo, ".gitignore", "node_modules/\r\n.env\r\n");
    commit_all(&fx.repo, "ignore");
    write(&fx.repo, "node_modules/a/index.js", "x");
    write(&fx.repo, ".env", "x");
    // `.git/info/exclude` and a repo-config `core.excludesFile` are honoured too.
    write(&fx.repo, ".git/info/exclude", "*.log\n");
    write(&fx.repo, "debug.log", "x");
    write(&fx.base, "excludes", ".DS_Store\n");
    let excludes = fx.base.join("excludes");
    git(
        &fx.repo,
        &["config", "core.excludesFile", excludes.to_str().unwrap()],
    );
    write(&fx.repo, ".DS_Store", "x");
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::Clean, "{:?}", paths(&f));
}

#[test]
fn untracked_folders_collapse_and_new_folders_are_searched() {
    let fx = Fx::new();
    for i in 0..50 {
        write(&fx.repo, &format!("node_modules/p{i}/index.js"), "x");
    }
    write(&fx.repo, "app/new/.env.local", "x");
    write(&fx.repo, "app/new/web/node_modules/x/i.js", "x");
    write(&fx.repo, "app/new/web/node_modules/y/i.js", "x");
    write(&fx.repo, "app/new/main.rs", "x");
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::GapsFound);
    assert_eq!(r.counts.generated, 2);
    assert_eq!(r.counts.secret, 1);
    assert_eq!(
        paths(&f),
        vec![
            "app/new/.env.local",
            "app/new/web/node_modules/",
            "node_modules/"
        ]
    );
}

#[test]
fn nested_repos_submodules_and_worktrees_are_skipped() {
    let fx = Fx::new();
    // A nested repository with its own secret.
    let nested = fx.repo.join("vendor/inner");
    std::fs::create_dir_all(&nested).unwrap();
    init(&nested);
    write(&nested, ".env", "x");
    write(&nested, "a.txt", "x");
    commit_all(&nested, "inner");
    // A nested repo inside a brand-new folder (found on the second pass).
    let deeper = fx.repo.join("tools/sub/repo2");
    std::fs::create_dir_all(&deeper).unwrap();
    init(&deeper);
    write(&deeper, "id_rsa", "x");
    write(&fx.repo, "tools/readme.txt", "x");
    // A submodule.
    let sub_src = fx.base.join("subsrc");
    std::fs::create_dir_all(&sub_src).unwrap();
    init(&sub_src);
    write(&sub_src, "server.key", "x");
    commit_all(&sub_src, "s");
    git(
        &fx.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_src.to_str().unwrap(),
            "deps/sub",
        ],
    );
    git(&fx.repo, &["commit", "-q", "--no-verify", "-m", "sub"]);
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::Clean, "{:?}", paths(&f));
    assert!(f.skipped_nested >= 3, "{}", f.skipped_nested);

    // A linked worktree is scanned in its own checkout.
    let wt = fx.base.join("wt");
    git(
        &fx.repo,
        &["worktree", "add", "-q", wt.to_str().unwrap(), "-b", "side"],
    );
    write(&wt, "secrets.json", "x");
    let (r, _) = scan(&Git::system().unwrap(), &wt, Scope::Full).unwrap();
    assert_eq!(r.counts.secret, 1);
    assert_eq!(fx.scan().0.counts.secret, 0);
}

#[test]
fn names_with_spaces_and_unicode() {
    let fx = Fx::new();
    write(&fx.repo, "my dir/.env", "x");
    write(&fx.repo, "مجلد/خادم.pem", "x");
    write(&fx.repo, "été/notes.md", "x");
    let (r, f) = fx.scan();
    assert_eq!(r.counts.secret, 2);
    assert_eq!(paths(&f), vec!["my dir/.env", "مجلد/خادم.pem"]);
}

#[cfg(unix)]
#[test]
fn secret_files_are_never_read() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    write(&fx.repo, "tracked.key", "x");
    commit_all(&fx.repo, "k");
    write(&fx.repo, ".env", "x");
    write(&fx.repo, "new/.env.prod", "x");
    for p in ["tracked.key", ".env", "new/.env.prod"] {
        std::fs::set_permissions(fx.repo.join(p), std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let (r, f) = fx.scan();
    for p in ["tracked.key", ".env", "new/.env.prod"] {
        std::fs::set_permissions(fx.repo.join(p), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert_eq!(r.outcome, CheckOutcome::SecretTracked);
    assert_eq!(r.counts.secret, 3);
    assert_eq!(paths(&f), vec![".env", "new/.env.prod", "tracked.key"]);
}

#[test]
fn report_serializes_counts_only() {
    let fx = Fx::new();
    write(&fx.repo, "CANARY_HYG_7Q.env", "x");
    write(&fx.repo, "canary_dir_7Q/.DS_Store", "x");
    let (r, _) = fx.scan();
    let json = serde_json::to_string(&r).unwrap();
    assert!(
        !json.contains("CANARY") && !json.contains("canary"),
        "{json}"
    );
    assert!(json.contains("\"outcome\":\"gaps-found\""), "{json}");
}

#[test]
fn many_new_folders_are_searched_in_chunks() {
    let fx = Fx::new();
    let long = "x".repeat(80);
    for i in 0..300 {
        write(&fx.repo, &format!("new_{i}_{long}/.env"), "x");
    }
    let (r, _) = fx.scan();
    assert_eq!(r.counts.secret, 300);
}

// ---- Proposals and apply ----

use tamma_git::hygiene::{apply, fingerprint, propose, with_rules, BLOCK_END, BLOCK_START};

#[test]
fn the_tamma_block_keeps_the_persons_lines_and_line_endings() {
    let crlf = "# mine\r\nbuild-out/\r\n";
    let out = with_rules(crlf, &["*.pem".into()]);
    assert_eq!(
        out,
        format!("# mine\r\nbuild-out/\r\n{BLOCK_START}\r\n*.pem\r\n{BLOCK_END}\r\n")
    );
    // A later run changes only lines inside the markers.
    let again = with_rules(&format!("{out}after\r\n"), &["*.pem".into(), ".env".into()]);
    assert_eq!(
        again,
        format!(
            "# mine\r\nbuild-out/\r\n{BLOCK_START}\r\n*.pem\r\n.env\r\n{BLOCK_END}\r\nafter\r\n"
        )
    );
    // No trailing newline: one is added before the block, nothing else changes.
    assert_eq!(
        with_rules("a\nb", &["x/".into()]),
        format!("a\nb\n{BLOCK_START}\nx/\n{BLOCK_END}\n")
    );
    assert_eq!(
        with_rules("", &["x/".into()]),
        format!("{BLOCK_START}\nx/\n{BLOCK_END}\n")
    );
}

#[test]
fn propose_and_apply_untrack_and_ignore_without_committing() {
    let fx = Fx::new();
    write(&fx.repo, ".gitignore", "# mine\n");
    write(&fx.repo, ".env", "x");
    write(&fx.repo, "web/node_modules/a/i.js", "x");
    commit_all(&fx.repo, "oops");
    write(&fx.repo, "certs/new.pem", "x");
    write(&fx.repo, ".env.example", "x");
    let head = git(&fx.repo, &["rev-parse", "HEAD"]);
    let g = Git::system().unwrap();
    let (_, f) = fx.scan();
    let p = propose(&g, &fx.repo, &f.items).unwrap();
    assert_eq!(p.untrack, vec![".env", "web/node_modules/"]);
    assert_eq!(p.rules, vec![".env", "node_modules/", "*.pem"]);

    let fp = fingerprint(&g, &fx.repo, &p).unwrap();
    assert_eq!(fp, fingerprint(&g, &fx.repo, &p).unwrap());
    // Changing a file being untracked changes the fingerprint.
    write(&fx.repo, ".env", "y");
    git(&fx.repo, &["add", ".env"]);
    let fp2 = fingerprint(&g, &fx.repo, &p).unwrap();
    assert_ne!(fp, fp2);

    apply(&g, &fx.repo, &p).unwrap();
    assert_eq!(
        git(&fx.repo, &["rev-parse", "HEAD"]),
        head,
        "nothing is committed"
    );
    assert!(fx.repo.join(".env").exists() && fx.repo.join("web/node_modules/a/i.js").exists());
    let tracked = git(&fx.repo, &["ls-files"]);
    assert!(
        !tracked.contains(".env\n") && !tracked.contains("node_modules"),
        "{tracked}"
    );
    let gi = std::fs::read_to_string(fx.repo.join(".gitignore")).unwrap();
    assert!(
        gi.starts_with("# mine\n") && gi.contains(BLOCK_START),
        "{gi}"
    );
    // The repo is clean afterwards; the template stays visible.
    let (r, f) = fx.scan();
    assert_eq!(r.outcome, CheckOutcome::Clean, "{:?}", paths(&f));
    assert!(!git(&fx.repo, &["status", "--porcelain", "--", ".env.example"]).is_empty());
}

#[test]
fn already_ignored_tracked_files_are_untracked_without_a_new_rule() {
    let fx = Fx::new();
    write(&fx.repo, "a.log", "x");
    commit_all(&fx.repo, "log");
    write(&fx.repo, ".gitignore", "*.log\n");
    commit_all(&fx.repo, "ignore");
    let g = Git::system().unwrap();
    let (_, f) = fx.scan();
    let p = propose(&g, &fx.repo, &f.items).unwrap();
    assert_eq!(p.untrack, vec!["a.log"]);
    assert!(p.rules.is_empty(), "{:?}", p.rules);
}

#[cfg(unix)]
#[test]
fn a_symlinked_gitignore_is_refused() {
    let fx = Fx::new();
    write(&fx.base, "elsewhere", "x\n");
    std::os::unix::fs::symlink(fx.base.join("elsewhere"), fx.repo.join(".gitignore")).unwrap();
    write(&fx.repo, "k.pem", "x");
    let g = Git::system().unwrap();
    let (_, f) = fx.scan();
    assert!(propose(&g, &fx.repo, &f.items).is_err());
    let p = tamma_git::hygiene::Proposal {
        rules: vec!["*.pem".into()],
        untrack: vec![],
    };
    assert!(apply(&g, &fx.repo, &p).is_err());
    assert_eq!(
        std::fs::read_to_string(fx.base.join("elsewhere")).unwrap(),
        "x\n"
    );
}

#[test]
fn paths_are_literal_so_a_kept_bracket_folder_is_not_untracked() {
    use tamma_git::hygiene::scan_with;
    let fx = Fx::new();
    write(&fx.repo, "routes/[id]/.env", "x");
    write(&fx.repo, "routes/i/.env", "x");
    commit_all(&fx.repo, "oops");
    let g = Git::system().unwrap();
    // The person keeps `routes/i/.env`; only `routes/[id]/.env` is untracked.
    let (_, f) = scan_with(&g, &fx.repo, Scope::Full, &|p| p == "routes/i/.env").unwrap();
    assert_eq!(paths(&f), vec!["routes/[id]/.env"]);
    let p = propose(&g, &fx.repo, &f.items).unwrap();
    assert_eq!(p.untrack, vec!["routes/[id]/.env"]);
    apply(&g, &fx.repo, &p).unwrap();
    let tracked = git(&fx.repo, &["ls-files"]);
    assert!(tracked.contains("routes/i/.env"), "{tracked}");
    assert!(!tracked.contains("routes/[id]/.env"), "{tracked}");
    // The fingerprint sees only the literal path too.
    let only = tamma_git::hygiene::Proposal {
        rules: vec![],
        untrack: vec!["routes/[id]/.env".into()],
    };
    let before = fingerprint(&g, &fx.repo, &only).unwrap();
    write(&fx.repo, "routes/i/.env", "changed");
    git(&fx.repo, &["add", "routes/i/.env"]);
    assert_eq!(before, fingerprint(&g, &fx.repo, &only).unwrap());
}

#[test]
fn a_kept_build_folder_stays_kept() {
    use tamma_git::hygiene::scan_with;
    let fx = Fx::new();
    write(&fx.repo, "web/node_modules/a/i.js", "x");
    write(&fx.repo, "web/node_modules/b/j.js", "x");
    commit_all(&fx.repo, "deps");
    let g = Git::system().unwrap();
    let (_, f) = fx.scan();
    assert_eq!(paths(&f), vec!["web/node_modules/"]);
    let (r, f) = scan_with(&g, &fx.repo, Scope::Full, &|p| p == "web/node_modules/").unwrap();
    assert!(f.items.is_empty(), "{:?}", paths(&f));
    assert_eq!(r.outcome, CheckOutcome::Clean);
}

fn check_finding_rule(path: &str) {
    let fx = Fx::new();
    git(&fx.repo, &["config", "core.ignoreCase", "false"]);
    let rules = tamma_sensitive_paths::gitignore_rules(path);
    write(&fx.repo, path, "fixture");
    let visible = || {
        git(
            &fx.repo,
            &[
                "--literal-pathspecs",
                "ls-files",
                "--others",
                "--exclude-standard",
                "--",
                path,
            ],
        )
    };
    assert_eq!(visible(), path);
    write(&fx.repo, ".gitignore", rules.join("\n") + "\n");
    assert!(visible().is_empty(), "{path} with {rules:?}");
}

#[test]
fn proposed_rules_hide_literal_glob_names_and_local_build_output() {
    for path in [
        "docs/[draft] notes",
        "nested/dist/index.js",
        "logs/build.log",
    ] {
        check_finding_rule(path);
    }
}

#[test]
#[ignore = "BUG: shared lowercase ignore rules miss mixed-case findings on case-sensitive Git"]
fn proposed_rules_hide_mixed_case_local_file_findings() {
    check_finding_rule("logs/build.LOG");
}

#[test]
fn commit_candidates_include_edits_as_well_as_staged_files() {
    use tamma_git::{hygiene, repo_guard};
    let fx = Fx::new();
    let git = Git::system().unwrap();
    assert!(!repo_guard::own_checkout_drivers(&git, &fx.repo).unwrap());
    let guarded = repo_guard::for_checks(&git, &fx.repo, false).unwrap();
    assert!(hygiene::propose(&guarded, &fx.repo, &[])
        .unwrap()
        .is_empty());
    write(&fx.repo, "draft.txt", "staged");
    guarded
        .cmd(&fx.repo)
        .args(["add", "draft.txt"])
        .run()
        .unwrap();
    write(&fx.repo, "README.md", "edited");
    let set = hygiene::commit_candidates(&guarded, &fx.repo).unwrap();
    let paths: Vec<_> = set.entries.iter().map(|p| p.path.as_str()).collect();
    assert!(
        paths.contains(&"README.md") && paths.contains(&"draft.txt"),
        "{paths:?}"
    );
    git.cmd(&fx.repo)
        .args(["config", "merge.fixture.driver", "true"])
        .run()
        .unwrap();
    assert!(repo_guard::own_checkout_drivers(&git, &fx.repo).unwrap());
}
