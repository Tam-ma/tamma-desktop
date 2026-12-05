//! What the commit card can disclose from a Husky hook using its v8 source line.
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
