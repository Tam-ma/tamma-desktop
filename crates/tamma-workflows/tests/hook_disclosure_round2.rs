//! Local pre-commit configuration as disclosed on a workflow's confirmation card.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use std::path::Path;
use tamma_workflows::hook_commands::{resolve_with_cli, HookInput, HookOp, HookReport};
fn hook_report(repo: &Path, script: &str) -> HookReport {
    let git = tamma_git::Git::system().unwrap();
    let hooks = tamma_git::hook_setup::hooks_dir(&git, repo).unwrap();
    let dirs = tamma_git::hook_setup::git_dirs(&git, repo).unwrap();
    let file = hooks.join("pre-commit");
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    resolve_with_cli(
        &HookInput {
            top: repo,
            hooks_dir: &hooks,
            git_dirs: &dirs,
            op: HookOp::Commit,
            staged: &["src/invoice.rs".into()],
            home: Some(repo.to_owned()),
            xdg_config: None,
            sandbox_verified: false,
        },
        None,
    )
}

#[test]
fn the_card_shows_the_selected_stage_and_expanded_arguments_of_local_hooks() {
    let (_h, repo) = Harness::new().with_git();
    let config = r#"default_stages: [pre-commit]
repos:
  - repo: local
    hooks:
      - id: local-check
        name: Check
        entry: check.sh
        language: script
        args: [report, 4]
        pass_filenames: false
      - id: push-check
        name: Push check
        entry: echo on-push
        language: system
        stages: [pre-push]
        pass_filenames: false
"#;
    std::fs::write(repo.join(".pre-commit-config.yaml"), config).unwrap();
    std::fs::write(repo.join("check.sh"), "#!/bin/sh\necho checked\n").unwrap();
    for (stage, expect, absent) in [
        ("pre-commit", "echo checked", "echo on-push"),
        ("pre-push", "echo on-push", "echo checked"),
    ] {
        let report = hook_report(&repo, &format!("pre-commit run --hook-stage={stage}"));
        let card = report.card();
        let rows = card["commands"].as_array().unwrap();
        assert!(rows.iter().any(|r| r["command"] == expect), "{card}");
        assert!(!rows.iter().any(|r| r["command"] == absent));
        if stage == "pre-commit" {
            assert!(
                rows.iter().any(|r| r["command"]
                    .as_str()
                    .is_some_and(|s| s.contains("check.sh report 4"))),
                "{card}"
            );
        }
        assert_eq!(report.summary()["commands"], rows.len());
    }
}

#[test]
fn the_lint_staged_card_reads_only_the_manifest_configuration_selected_by_the_hook() {
    let (_h, repo) = Harness::new().with_git();
    let dir = repo.join("ui");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        repo.join("package.json"),
        r#"{"lint-staged":{"*":"echo root"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("package.json"),
        r#"{"lint-staged":{"*.ts":["echo format","echo lint"]}}"#,
    )
    .unwrap();
    let script = "lint-staged --config ui/package.json";
    let first = hook_report(&repo, script);
    let card = first.card();
    let rows = card["commands"].as_array().unwrap();
    for check in ["echo format staged-file", "echo lint staged-file"] {
        let row = rows.iter().find(|r| r["command"] == check).unwrap();
        assert!(row.to_string().contains("ui/package.json"));
    }
    assert!(!rows.iter().any(|r| r["command"] == "echo root staged-file"));
    std::fs::write(
        dir.join("package.json"),
        r#"{"lint-staged":{"*.ts":"echo check"}}"#,
    )
    .unwrap();
    let edited = hook_report(&repo, script).card();
    assert_ne!(card, edited);
    let rows = edited["commands"].as_array().unwrap();
    assert!(rows
        .iter()
        .any(|r| r["command"] == "echo check staged-file"));
    assert!(!rows
        .iter()
        .any(|r| r["command"] == "echo format staged-file"));
}

#[test]
fn a_husky_hook_with_a_shebang_discloses_its_command_to_the_commit_card() {
    let (h, repo) = Harness::new().with_git();
    let hooks = repo.join(".husky/_");
    std::fs::create_dir_all(&hooks).unwrap();
    common::git(&repo, &["config", "core.hooksPath", ".husky/_"]);
    std::fs::write(hooks.join("h"), include_bytes!("fixtures/husky/h-9.1.7")).unwrap();
    std::fs::write(
        repo.join(".husky/pre-commit"),
        "#!/usr/bin/env sh\necho checking-invoices\n",
    )
    .unwrap();
    let shim = hooks.join("pre-commit");
    std::fs::write(&shim, "#!/usr/bin/env sh\n. \"${0%/*}/h\"\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let git = tamma_git::Git::system().unwrap();
    let dirs = tamma_git::hook_setup::git_dirs(&git, &repo).unwrap();
    let card = resolve_with_cli(
        &HookInput {
            top: &repo,
            hooks_dir: &hooks,
            git_dirs: &dirs,
            op: HookOp::Commit,
            staged: &[],
            home: Some(h.base.clone()),
            xdg_config: None,
            sandbox_verified: false,
        },
        None,
    )
    .card();
    assert!(
        card["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["command"] == "echo checking-invoices"),
        "{card}"
    );
}
