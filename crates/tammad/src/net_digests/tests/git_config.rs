use super::{git_emails, parse_git_emails};

#[test]
#[ignore = "BUG: a custom Git section beginning with user contributes an unrelated email to the identity digests"]
fn only_the_exact_git_user_section_supplies_identity_emails() {
    let config =
        "[user]\nemail = author@example.invalid\n[userinterface]\nemail = service@example.invalid";
    assert_eq!(parse_git_emails(config), ["author@example.invalid"]);
}

#[test]
fn identity_emails_are_sorted_and_deduplicated_across_git_configs() {
    const FIXTURE: &str = "TAMMA_TEST_GIT_EMAIL_HOME";
    if let Some(home) = std::env::var_os(FIXTURE) {
        assert_eq!(
            git_emails(Some(std::path::Path::new(&home))),
            ["a@example.invalid", "b@example.invalid"]
        );
        assert_eq!(git_emails(None), ["b@example.invalid"]);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let xdg = dir.path().join("isolated");
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    std::fs::write(xdg.join("git/config"), "[USER]\nEMAIL = b@example.invalid").unwrap();
    std::fs::write(
        dir.path().join(".gitconfig"),
        "[user]\nemail = b@example.invalid\nemail = \"a@example.invalid\"",
    )
    .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact","net_digests::git_config_tests::identity_emails_are_sorted_and_deduplicated_across_git_configs","--nocapture"])
        .env(FIXTURE,dir.path()).env("XDG_CONFIG_HOME",xdg).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn an_interrupted_digest_writer_preserves_pending_and_persisted_matches() {
    use super::{DigestKind, MemoryVault, NetDigests};
    use crate::test_support::poison;
    use std::sync::Arc;
    let vault = Arc::new(MemoryVault::default());
    let digests = NetDigests::new(vault.clone());
    poison(&vault.0);
    poison(&digests.pending);
    digests.register(DigestKind::Username, "before-load");
    digests.load();
    digests.register(DigestKind::Username, "after-load");
    let reopened = NetDigests::new(vault);
    reopened.load();
    for value in ["before-load", "after-load"] {
        assert_eq!(reopened.digests().lookup(value), Some(DigestKind::Username));
    }
}
