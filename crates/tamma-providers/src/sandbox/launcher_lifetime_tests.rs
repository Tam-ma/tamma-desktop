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
fn a_ticket_is_redeemed_once_only_when_fresh_written_by_tamma_and_for_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let files = LocalServerFiles {
        tickets_dir: dir.path().join("tickets"),
        refused_marker: dir.path().join("listen-refused"),
    };
    std::fs::create_dir(&files.tickets_dir).unwrap();
    let mint = |command: &str| {
        let nonce = random_hex(16).unwrap();
        write_ticket(&files.tickets_dir.join(&nonce), &command_digest(command)).unwrap();
        nonce
    };
    // Claude Code's shape (2.1.x): the approved command in `eval '…'`, each `'` written as
    // `'"'"'`.
    let shaped = |inner: &str| {
        let inner = inner.replace('\'', r#"'"'"'"#);
        vec![OsString::from(format!(
            "source snap 2>/dev/null || true && eval '{inner}' < /dev/null && pwd -P >| cwd"
        ))]
    };
    let nonce = mint("npm test");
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
    // A nonce must be 32 lowercase hex characters: not a path out of the tickets folder, not a
    // name a little off. Each names a file that would otherwise pass: the right digest, fresh.
    let outside = format!("../{}", &random_hex(16).unwrap()[..29]);
    let near = format!("{}.", &random_hex(16).unwrap()[..31]);
    let upper = random_hex(16).unwrap().to_uppercase();
    for bad in [&outside, &near, &upper] {
        assert_eq!(bad.len(), 32);
        let path = files.tickets_dir.join(bad);
        write_ticket(&path, &command_digest("npm test")).unwrap();
        assert!(
            !redeem_ticket(&files, &shaped(&with_local_server_ticket("npm test", bad))),
            "{bad}"
        );
        assert!(path.exists(), "{bad} is never claimed");
    }
    // The ticket Tamma wrote works once, inside Claude Code's command shape.
    let with = shaped(&with_local_server_ticket("npm test", &nonce));
    assert_eq!(
        ticket_in(&with),
        Some((nonce.clone(), "npm test".to_owned()))
    );
    assert!(redeem_ticket(&files, &with));
    assert!(!redeem_ticket(&files, &with));
    // A valid ticket on any other command is spent and refused: appended, altered, quoted
    // inside a second command, or anywhere but the front of what Claude Code evaluates.
    for other_command in [
        format!(
            "{} ; node server.js",
            with_local_server_ticket("npm test", "N")
        ),
        with_local_server_ticket("npm test -- --grep x", "N"),
        format!(
            "echo {} ; node server.js",
            with_local_server_ticket("npm test", "N")
        ),
        format!("eval '{}'", with_local_server_ticket("npm test", "N")),
    ] {
        let nonce = mint("npm test");
        let path = files.tickets_dir.join(&nonce);
        let command = other_command.replace("=N ", &format!("={nonce} "));
        assert!(!redeem_ticket(&files, &shaped(&command)), "{command}");
        // One that names its ticket where Tamma puts it is spent, so it can't be tried again.
        if command.starts_with(LOCAL_SERVER_TICKET_ENV) {
            assert!(!path.exists(), "{command}");
        }
    }
    // Text outside Claude Code's `eval '…'` is never read for a ticket.
    let nonce = mint("npm test");
    assert!(!redeem_ticket(
        &files,
        &[OsString::from(with_local_server_ticket("npm test", &nonce))]
    ));
    // A command with a quote is read only up to it, so even a ticket minted for it fails its
    // digest (a confirmed test command never has one) and is spent.
    let quoted = "npm test -- --grep 'it works'";
    let nonce = mint(quoted);
    assert!(!redeem_ticket(
        &files,
        &shaped(&with_local_server_ticket(quoted, &nonce))
    ));
    assert!(!files.tickets_dir.join(&nonce).exists());
    // An old ticket is spent but not honoured.
    let stale = mint("npm test");
    let path = files.tickets_dir.join(&stale);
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
        &shaped(&with_local_server_ticket("npm test", &stale))
    ));
    assert!(!path.exists());
    // A link in place of a ticket is not one.
    let linked = random_hex(16).unwrap();
    std::os::unix::fs::symlink(dir.path(), files.tickets_dir.join(&linked)).unwrap();
    assert!(!redeem_ticket(
        &files,
        &shaped(&with_local_server_ticket("npm test", &linked))
    ));
    // Nor is a link to a file that would pass as one: fresh, this user's, the right digest.
    let target = dir.path().join("looks-like-a-ticket");
    write_ticket(&target, &command_digest("npm test")).unwrap();
    let linked = random_hex(16).unwrap();
    std::os::unix::fs::symlink(&target, files.tickets_dir.join(&linked)).unwrap();
    assert!(!redeem_ticket(
        &files,
        &shaped(&with_local_server_ticket("npm test", &linked))
    ));
    assert!(target.exists(), "only the link is removed");
}

#[cfg(unix)]
#[test]
fn of_two_commands_racing_for_one_ticket_exactly_one_wins() {
    let dir = tempfile::tempdir().unwrap();
    let files = LocalServerFiles {
        tickets_dir: dir.path().join("tickets"),
        refused_marker: dir.path().join("listen-refused"),
    };
    std::fs::create_dir(&files.tickets_dir).unwrap();
    for _ in 0..20 {
        let nonce = random_hex(16).unwrap();
        write_ticket(&files.tickets_dir.join(&nonce), &command_digest("npm test")).unwrap();
        let args = vec![OsString::from(format!(
            "eval '{}' < /dev/null",
            with_local_server_ticket("npm test", &nonce)
        ))];
        let start = std::sync::Barrier::new(2);
        let won = std::thread::scope(|s| {
            let racers: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        redeem_ticket(&files, &args)
                    })
                })
                .collect();
            racers
                .into_iter()
                .map(|r| r.join().unwrap())
                .filter(|&w| w)
                .count()
        });
        assert_eq!(won, 1);
    }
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
    assert!(!ctl.mint_local_server_ticket("r1", "npm test"));
    assert!(!ctl.listen_refused_seen());
    ctl.active.store(true, Ordering::SeqCst);
    ctl.arm_local_server(files.clone());
    assert!(!ctl.listen_refused_seen());
    std::fs::write(&files.refused_marker, b"1").unwrap();
    assert!(ctl.listen_refused_seen());
    assert!(ctl.mint_local_server_ticket("r1", "npm test"));
    assert!(
        ctl.mint_local_server_ticket("r1", "npm test"),
        "a second call keeps the first ticket"
    );
    assert_eq!(std::fs::read_dir(&files.tickets_dir).unwrap().count(), 1);
    // The driver gets the approved command with its ticket in front; the ticket holds that
    // command's digest.
    let ticketed = ctl.take_local_server_ticket("r1", true).unwrap();
    let nonce = ticketed
        .strip_prefix(&format!("{LOCAL_SERVER_TICKET_ENV}="))
        .and_then(|rest| rest.strip_suffix(" npm test"))
        .unwrap()
        .to_owned();
    assert_eq!(
        std::fs::read(files.tickets_dir.join(&nonce)).unwrap(),
        command_digest("npm test").as_bytes()
    );
    assert_eq!(ctl.take_local_server_ticket("r1", true), None);
    // Not redeemed yet, then redeemed: asked once.
    assert_eq!(ctl.local_server_ticket_spent("r1"), Some(false));
    assert_eq!(ctl.local_server_ticket_spent("r1"), None);
    assert!(ctl.mint_local_server_ticket("r2", "npm test"));
    assert_eq!(ctl.take_local_server_ticket("r2", false), None);
    assert_eq!(std::fs::read_dir(&files.tickets_dir).unwrap().count(), 1);
    assert_eq!(ctl.local_server_ticket_spent("r2"), None);
    assert!(ctl.mint_local_server_ticket("r4", "npm test"));
    ctl.take_local_server_ticket("r4", true).unwrap();
    std::fs::remove_dir_all(&files.tickets_dir).unwrap();
    assert_eq!(ctl.local_server_ticket_spent("r4"), Some(true));
    // A reset forgets the files.
    ctl.reset_for_attempt();
    assert!(!ctl.mint_local_server_ticket("r3", "npm test"));
    assert!(!ctl.local_server_armed());
}
