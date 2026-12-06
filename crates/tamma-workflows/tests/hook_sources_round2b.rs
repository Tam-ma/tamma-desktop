//! What the commit card can disclose from a Husky hook using its v8 source line.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
use tamma_workflows::hook_commands::{resolve_with_cli, HookInput, HookOp};

#[test]
fn configured_hook_helper_determines_the_commands_disclosed_for_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let hooks = tmp.path().join(".husky");
    let dir = hooks.join("_");
    std::fs::create_dir_all(&dir).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        "#!/usr/bin/env sh\n. \"$(dirname -- \"$0\")/_/husky.sh\"\necho check-invoices\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let home = tmp.path().join("home");
    let git_dirs = [tmp.path().join("uncreated-git-dir")];
    let input = HookInput {
        top: tmp.path(),
        hooks_dir: &hooks,
        git_dirs: &git_dirs,
        op: HookOp::Commit,
        staged: &[],
        home: Some(home),
        xdg_config: None,
        sandbox_verified: false,
    };
    // The deprecation helper is the file emitted by Husky 9.1.7's installer.
    for (contents, known) in [
        (
            include_bytes!("fixtures/husky/husky-9.1.7-deprecation").as_slice(),
            true,
        ),
        (b"echo local helper\n".as_slice(), false),
    ] {
        std::fs::write(dir.join("husky.sh"), contents).unwrap();
        let report = resolve_with_cli(&input, None);
        let card = report.card();
        assert_eq!(
            card["commands"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["command"] == "echo check-invoices"),
            known,
            "{card}"
        );
        assert_eq!(
            report.summary()["opaque_codes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "unsupported"),
            !known,
            "{card}"
        );
    }
}

#[test]
fn a_generated_pre_commit_hook_discloses_its_command_and_classifies_the_configured_python() {
    let temp = tempfile::tempdir().unwrap();
    let top = temp.path().join("project");
    let hooks = top.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(top.join(".pre-commit-config.yaml"),"repos:\n  - repo: local\n    hooks:\n      - id: invoices\n        name: Invoices\n        entry: echo invoice-check\n        language: system\n        pass_filenames: false\n").unwrap();
    let outside = temp.path().join("runtime/python3");
    let inside = top.join("venv/python3");
    for python in [&outside, &inside] {
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(python, "fixture pathname").unwrap();
        let path = tamma_core::paths::canonicalize(python).unwrap();
        let generated = include_str!("fixtures/pre-commit.generated")
            .replace("@INSTALL_PYTHON@", path.to_str().unwrap());
        std::fs::write(hooks.join("pre-commit"), generated).unwrap();
        let report = resolve_with_cli(
            &HookInput {
                top: &top,
                hooks_dir: &hooks,
                git_dirs: &[top.join(".git")],
                op: HookOp::Commit,
                staged: &[],
                home: Some(temp.path().join("home")),
                xdg_config: None,
                sandbox_verified: false,
            },
            None,
        );
        assert_eq!(
            report.summary()["opaque_codes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "unsupported"),
            python == &inside
        );
        assert!(report.card()["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["command"] == "echo invoice-check"));
    }
}

#[test]
fn a_shared_husky_runner_labels_an_external_script_without_disclosing_its_directory() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("checkout");
    let shared = temp.path().join("shared-runner");
    let hooks = shared.join("hooks");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(hooks.join("h"), include_bytes!("fixtures/husky/h-9.1.7")).unwrap();
    std::fs::write(
        hooks.join("pre-commit"),
        r#"#!/usr/bin/env sh
. "$(dirname "$0")/h"
"#,
    )
    .unwrap();
    std::fs::write(shared.join("pre-commit"), "echo external invoice notes").unwrap();
    let report = resolve_with_cli(
        &HookInput {
            top: &project,
            hooks_dir: &hooks,
            git_dirs: std::slice::from_ref(&hooks),
            op: HookOp::Commit,
            staged: &[],
            home: Some(temp.path().join("home")),
            xdg_config: None,
            sandbox_verified: false,
        },
        None,
    );
    let card = report.card();
    assert_eq!(card["opaque"][0]["code"], "outside", "{card}");
    assert_eq!(
        card["opaque"][0]["via"],
        serde_json::json!([".git/pre-commit", "pre-commit"])
    );
    assert!(report.commands.is_empty());
}
