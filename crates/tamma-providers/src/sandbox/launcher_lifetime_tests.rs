use super::*;

#[test]
fn launcher_markers_are_readable_until_drop_and_only_its_own_files_are_removed() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let script_path = file("launcher");
    let config_path = file("config");
    let failure_marker = file("failure");
    let seen_marker = file("seen");
    let pgids_dir = file("groups");
    std::fs::create_dir(&pgids_dir).unwrap();
    let claude_tmpdir = file("claude-tmp");
    std::fs::create_dir(&claude_tmpdir).unwrap();
    std::fs::write(claude_tmpdir.join("claude-1-cwd"), b"/x\n").unwrap();
    // The turn's scratch folder belongs to the policy, not the launcher.
    let scratch = file("scratch");
    std::fs::create_dir(&scratch).unwrap();
    write_private_file_atomic(&script_path, b"fixture", 0o700).unwrap();
    write_private_file_atomic(&config_path, b"{}", 0o600).unwrap();
    let failure_marker_id =
        marker_identity(&write_private_file(&failure_marker, b"", 0o600).unwrap());
    let seen_marker_id = marker_identity(&write_private_file(&seen_marker, b"", 0o600).unwrap());
    std::fs::write(file("next-turn"), b"keep").unwrap();
    {
        let guard = LauncherGuard {
            script_path,
            config_path,
            failure_marker,
            failure_marker_id,
            seen_marker,
            seen_marker_id,
            seen_nonce: random_hex(32).unwrap(),
            pgids_dir,
            scratch: scratch.clone(),
            claude_tmpdir,
            state_root: PathBuf::new(),
            mount_cleanup_folders: Vec::new(),
            local_servers: LocalServers::Off,
            local_servers_unavailable: None,
            _tamma_ports: None,
            _network: None,
        };
        assert_eq!(guard.scratch(), scratch.as_path());
        assert_eq!(std::fs::read(guard.script_path()).unwrap(), b"fixture");
        assert!(matches!(
            inspect_failure_marker(guard.failure_marker(), Some(guard.failure_marker_id())),
            MarkerCheck::Clean(_)
        ));
        write_verified_seen_marker(
            guard.seen_marker(),
            guard.seen_marker_id(),
            guard.seen_nonce(),
        )
        .unwrap();
        assert!(verify_seen_marker_file(
            guard.seen_marker(),
            Some(guard.seen_marker_id()),
            guard.seen_nonce()
        ));
        guard.pgid_cleanup_handle()();
        assert!(guard.pgids_dir().is_dir());
    }
    for name in [
        "launcher",
        "config",
        "failure",
        "seen",
        "groups",
        "claude-tmp",
    ] {
        assert!(!file(name).exists(), "{name}");
    }
    assert_eq!(std::fs::read(file("next-turn")).unwrap(), b"keep");
    assert!(
        scratch.is_dir(),
        "dropping the launcher must not remove the scratch folder"
    );
}

#[test]
fn linked_worktrees_supply_distinct_git_metadata_roots_to_the_read_policy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let work = root.join("checkout");
    let shared = root.join("repo");
    let admin = shared.join("worktrees").join("topic");
    let home = root.join("home");
    let state = root.join("state");
    for dir in [&work, &admin, &home, &state] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let roots = || worktree_git_read_roots(&work, &home, &state);
    let pointer = work.join(".git");
    let common = admin.join("commondir");
    assert!(roots().is_empty());
    for invalid in ["not a pointer", "gitdir: ../missing"] {
        std::fs::write(&pointer, invalid).unwrap();
        assert!(roots().is_empty());
    }
    for gitdir in [
        String::from("../repo/worktrees/topic"),
        admin.display().to_string(),
    ] {
        std::fs::write(&pointer, format!("gitdir: {gitdir}\n")).unwrap();
        for (value, includes_common) in [
            ("../..".to_owned(), true),
            (shared.display().to_string(), true),
            (".".to_owned(), false),
            (String::new(), false),
            ("missing".to_owned(), false),
        ] {
            std::fs::write(&common, value).unwrap();
            let mut expected = vec![admin.clone()];
            if includes_common {
                expected.push(shared.clone());
            }
            assert_eq!(roots(), expected);
        }
    }
}
