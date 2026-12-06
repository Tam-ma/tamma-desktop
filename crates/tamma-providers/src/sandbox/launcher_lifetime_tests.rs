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
    // The turn's scratch folder belongs to the policy, not the launcher.
    let scratch = file("scratch");
    std::fs::create_dir(&scratch).unwrap();
    write_private_file_atomic(&script_path, b"fixture", 0o700).unwrap();
    write_private_file_atomic(&config_path, b"{}", 0o600).unwrap();
    let failure_marker_id =
        marker_identity(&write_private_file(&failure_marker, b"", 0o600).unwrap());
    let seen_marker_id = marker_identity(&write_private_file(&seen_marker, b"", 0o600).unwrap());
    std::fs::write(file("next-turn"), b"keep").unwrap();
    let local_server = LocalServerFiles {
        tickets_dir: file("tickets"),
        refused_marker: file("listen-refused"),
    };
    std::fs::create_dir(&local_server.tickets_dir).unwrap();
    std::fs::write(local_server.tickets_dir.join("t"), b"").unwrap();
    std::fs::write(&local_server.refused_marker, b"1").unwrap();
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
            local_server: Some(local_server.clone()),
        };
        assert_eq!(guard.local_server(), Some(&local_server));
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
        "tickets",
        "listen-refused",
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

#[cfg(unix)]
#[test]
fn a_ticket_is_redeemed_once_only_when_fresh_and_written_by_tamma() {
    let dir = tempfile::tempdir().unwrap();
    let files = LocalServerFiles {
        tickets_dir: dir.path().join("tickets"),
        refused_marker: dir.path().join("listen-refused"),
    };
    std::fs::create_dir(&files.tickets_dir).unwrap();
    let nonce = random_hex(16).unwrap();
    write_ticket(&files.tickets_dir.join(&nonce)).unwrap();
    let cmd = |text: String| vec![OsString::from(text)];
    let shaped = |inner: &str| {
        cmd(format!(
            "source snap 2>/dev/null || true && eval '{inner}' < /dev/null && pwd -P >| cwd"
        ))
    };
    // No ticket, a malformed one, someone else's: nothing.
    assert!(!redeem_ticket(&files, &shaped("npm test")));
    assert!(!redeem_ticket(
        &files,
        &shaped(&format!(
            "{LOCAL_SERVER_TICKET_ENV}={} npm test",
            &nonce[..31]
        ))
    ));
    let other = random_hex(16).unwrap();
    assert!(!redeem_ticket(
        &files,
        &shaped(&with_local_server_ticket("npm test", &other))
    ));
    // The ticket Tamma wrote works once, inside Claude Code's command shape.
    let with = shaped(&with_local_server_ticket("npm test", &nonce));
    assert_eq!(ticket_in(&with).as_deref(), Some(nonce.as_str()));
    assert!(redeem_ticket(&files, &with));
    assert!(!redeem_ticket(&files, &with));
    // An old ticket is spent but not honoured.
    let stale = random_hex(16).unwrap();
    let path = files.tickets_dir.join(&stale);
    write_ticket(&path).unwrap();
    let old =
        std::time::SystemTime::now() - LOCAL_SERVER_TICKET_TTL - std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(!redeem_ticket(
        &files,
        &cmd(with_local_server_ticket("npm test", &stale))
    ));
    assert!(!path.exists());
    // A link in place of a ticket is not one.
    let linked = random_hex(16).unwrap();
    std::os::unix::fs::symlink(dir.path(), files.tickets_dir.join(&linked)).unwrap();
    assert!(!redeem_ticket(
        &files,
        &cmd(with_local_server_ticket("npm test", &linked))
    ));
}

#[cfg(unix)]
#[test]
fn a_refused_listen_is_spotted_in_node_go_and_python_output_only() {
    let spot = |chunks: &[&str]| {
        let mut r = ListenRefusal::default();
        for c in chunks {
            r.feed(c.as_bytes());
        }
        r.finish()
    };
    assert!(spot(&[
        "Error: listen EPERM: operation not permitted 0.0.0.0:0\n"
    ]));
    // Split across reads, no final newline.
    assert!(spot(&[
        "Error: listen EP",
        "ERM: operation not permitted ::"
    ]));
    assert!(spot(&[
        "listen tcp 127.0.0.1:0: bind: operation not permitted\r\n"
    ]));
    assert!(spot(&[
        "PermissionError: [Errno 1] Operation not permitted\n"
    ]));
    // Ordinary failures, and a file permission error (it names a path), are not a listen.
    assert!(!spot(&["test failed: expected 2, got 3\n"]));
    assert!(!spot(&[
        "PermissionError: [Errno 1] Operation not permitted: '/etc/x'\n"
    ]));
    assert!(!spot(&["rm: x: Operation not permitted\n"]));
}

#[test]
fn tickets_are_minted_only_for_an_armed_turn_and_destroyed_when_refused() {
    let dir = tempfile::tempdir().unwrap();
    let files = LocalServerFiles {
        tickets_dir: dir.path().join("tickets"),
        refused_marker: dir.path().join("listen-refused"),
    };
    std::fs::create_dir(&files.tickets_dir).unwrap();
    let ctl = TurnSandboxController::new();
    // Not active: arming does nothing, so no ticket.
    ctl.arm_local_server(files.clone());
    assert!(!ctl.mint_local_server_ticket("r1"));
    assert!(!ctl.listen_refused_seen());
    ctl.active.store(true, Ordering::SeqCst);
    ctl.arm_local_server(files.clone());
    assert!(!ctl.listen_refused_seen());
    std::fs::write(&files.refused_marker, b"1").unwrap();
    assert!(ctl.listen_refused_seen());
    assert!(ctl.mint_local_server_ticket("r1"));
    assert!(
        ctl.mint_local_server_ticket("r1"),
        "a second call keeps the first ticket"
    );
    assert_eq!(std::fs::read_dir(&files.tickets_dir).unwrap().count(), 1);
    let ticket = ctl.take_local_server_ticket("r1", true).unwrap();
    assert!(files.tickets_dir.join(&ticket).is_file());
    assert_eq!(ctl.take_local_server_ticket("r1", true), None);
    assert!(ctl.mint_local_server_ticket("r2"));
    assert_eq!(ctl.take_local_server_ticket("r2", false), None);
    assert_eq!(std::fs::read_dir(&files.tickets_dir).unwrap().count(), 1);
    // A reset forgets the files.
    ctl.reset_for_attempt();
    assert!(!ctl.mint_local_server_ticket("r3"));
    assert!(!ctl.local_server_armed());
}
