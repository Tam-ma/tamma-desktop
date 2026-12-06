//! `GIT_EXTERNAL_DIFF` in Tamma's own environment: git would start that program for every
//! diff, so a diff of the run's commits needs `--no-ext-diff --no-textconv` again. Its own test
//! binary, since the variable is process-wide.

#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use tamma_providers::approvals::ReadPolicy;
use tamma_providers::driver::ApprovalRequest;

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.email=t@e", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn an_external_diff_in_the_environment_needs_the_flags() {
    let state = tempfile::tempdir().unwrap();
    tamma_decide::env_floor::set_state_root(
        &tamma_core::paths::canonicalize(state.path()).unwrap(),
    );
    let tmp = tempfile::tempdir().unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path()).unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("a.txt"), "b\n").unwrap();
    git(&repo, &["commit", "-qam", "head"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let policy = ReadPolicy {
        dial: 75,
        revisions: vec![base.clone(), head.clone()],
        ..Default::default()
    };
    let runs = |command: String| {
        let req = ApprovalRequest {
            request_id: "env".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": command }),
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        };
        policy.allows(Some(&repo), &req)
    };
    let plain = format!("git diff {base} {head}");
    let flagged = format!("git diff --no-ext-diff --no-textconv {base} {head}");
    assert!(runs(plain.clone()));
    std::env::set_var("GIT_EXTERNAL_DIFF", "false");
    assert!(!runs(plain));
    assert!(!runs(format!("git diff --no-ext-diff {base} {head}")));
    assert!(runs(flagged));
}
