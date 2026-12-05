#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_core::{command::Boundary, EventFilter, EventType, NewEvent, Seq, Tag};

#[test]
fn boundary_validates_each_selector_at_the_wire_limits() {
    let ty = EventType::parse("THREAD.START.COMPLETED").unwrap();
    let tag = Tag::new("projectId", "p").unwrap();
    let max = EventFilter {
        types: vec![ty.clone(); 64],
        tags: vec![tag.clone(); 16],
    };
    let boundary = |selectors| Boundary {
        selectors,
        after_seq: Seq::MAX,
    };
    assert!(boundary(vec![max.clone(); 16]).validate().is_ok());
    assert!(boundary(vec![]).validate().is_err());
    assert!(boundary(vec![max.clone(); 17]).validate().is_err());
    for invalid in [
        EventFilter {
            types: vec![ty; 65],
            ..max.clone()
        },
        EventFilter {
            tags: vec![tag; 17],
            ..max.clone()
        },
        serde_json::from_value(json!({"tags":[{"key":"","value":"p"}]})).unwrap(),
    ] {
        assert!(boundary(vec![max.clone(), invalid]).validate().is_err());
    }
}

#[test]
#[ignore = "BUG: validating too many unique tags erases them and lets a retry succeed"]
fn invalid_event_remains_invalid_when_validation_is_retried() {
    let mut event = NewEvent::new(
        EventType::parse("THREAD.START.COMPLETED").unwrap(),
        json!({}),
    );
    for i in 0..=tamma_core::event::MAX_TAGS_PER_EVENT {
        event.tags.push(Tag::new("scope", i.to_string()).unwrap());
    }
    assert!(event.validate().is_err());
    assert!(event.validate().is_err());
}

#[test]
fn sql_and_wire_cursors_round_trip_at_the_signed_limit() {
    for n in [0, 1, 9_007_199_254_740_993, i64::MAX] {
        let cursor = Seq::from_sql(n).unwrap();
        let encoded = serde_json::to_value(cursor).unwrap();
        assert_eq!(cursor.to_string(), n.to_string());
        assert_eq!(encoded, json!(n.to_string()));
        assert_eq!(serde_json::from_value::<Seq>(encoded).unwrap().as_sql(), n);
    }
}

#[test]
fn advertised_server_capabilities_accept_a_deserialized_desktop_hello() {
    use tamma_core::{Capabilities, Hello, UserSessionAuth};
    let hello = Hello::new("desktop", "test").with_user_session(UserSessionAuth::Capability {
        secret: "fixture".into(),
    });
    let decoded: Hello = serde_json::from_value(serde_json::to_value(&hello).unwrap()).unwrap();
    assert_eq!(decoded, hello);
    assert!(!format!("{:?}", decoded.user_session).contains("fixture"));
    let negotiated = tamma_core::protocol::negotiate(&decoded).unwrap();
    let version = tamma_core::protocol::PROTOCOL_VERSION;
    assert_eq!(
        version.to_string(),
        format!("{}.{}", version.major, version.minor)
    );
    let caps = Capabilities::server();
    assert!(caps.encodings.contains(&negotiated.encoding));
    assert_eq!(caps.max_frame_bytes, tamma_core::MAX_FRAME_BYTES);
    assert_eq!(caps.replay_window, tamma_core::REPLAY_WINDOW);
}

#[test]
fn experimental_flags_accept_both_cli_forms_and_merge_with_environment() {
    use tamma_core::experimental::parse_experimental_flags;
    assert_eq!(
        parse_experimental_flags(
            [
                "--experimental=a,B",
                "--experimental",
                " b, feature-2, 💡, a_b",
                "--other",
                "--experimental"
            ],
            Some("C,b,A")
        ),
        ["a", "a_b", "b", "c", "feature-2"]
    );
    assert!(parse_experimental_flags(["--unused"], None).is_empty());
}

#[test]
fn path_confirmation_selects_only_existing_repo_files_named_by_arguments() {
    use tamma_core::check_definitions::named_files;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("run"), "").unwrap();
    std::fs::write(dir.path().join("unrelated"), "").unwrap();
    let args = ["./run", "missing", "../unrelated", ".", "--verbose", ""].map(str::to_owned);
    assert_eq!(named_files(&repo, &args), ["run"]);
    assert!(named_files(&repo.join("absent"), &args).is_empty());
}

#[test]
fn registered_pid_is_visible_to_other_registry_handles_for_the_guard_lifetime() {
    let registry = tamma_core::agent_pids::AgentPidRegistry::new();
    let reader = registry.clone();
    let pid = 41234;
    let first = registry.register(pid);
    let second = registry.register(pid);
    assert!(format!("{reader:?}").contains(&pid.to_string()));
    assert_eq!(first.pid(), pid);
    drop(first);
    assert!(reader.contains(pid) && reader.snapshot().contains(&pid));
    drop(second);
    assert!(!reader.contains(pid));
}

#[test]
fn root_paths_and_ipc_identity_follow_the_canonical_data_folder() {
    use tamma_core::StateRoot;
    let dir = tempfile::tempdir().unwrap();
    let first = StateRoot::resolve_from(Some(dir.path().join("one"))).unwrap();
    let second = StateRoot::open(&dir.path().join("two")).unwrap();
    assert_eq!(first.lock_path(), first.path().join("daemon.lock"));
    assert_eq!(first.pid_path(), first.path().join("daemon.pid"));
    assert_eq!(first.log_path(), first.logs_dir().join("tammad.jsonl"));
    assert_eq!(
        first.pipe_name(),
        StateRoot::open(first.path()).unwrap().pipe_name()
    );
    assert_ne!(first.pipe_name(), second.pipe_name());
    #[cfg(unix)]
    {
        let long = StateRoot::open(&dir.path().join("a".repeat(104))).unwrap();
        assert_eq!(long.socket_path(), long.path().join("daemon.sock"));
        assert!(long.check_socket_path().is_err());
    }
}

#[test]
fn unattended_folder_keeps_its_origin_after_setup_is_sealed() {
    use tamma_core::unattended::{check, init, is_default_home, origin, seal, Refusal};
    let dir = tempfile::tempdir().unwrap();
    let root = init(Some(&dir.path().join("kit"))).unwrap();
    assert!(!is_default_home(&root));
    check(&root).unwrap();
    assert!(origin(&root));
    seal(&root).unwrap();
    let refusal = check(&root).unwrap_err();
    assert_eq!(refusal, Refusal::Sealed);
    assert!(refusal.to_string().contains("setup is closed"));
    assert!(origin(&root));
}

#[test]
fn windows_components_can_be_split_and_rejoined_at_any_depth() {
    use tamma_core::win_path::WinPath;
    let full = WinPath::parse("C:/Work/src/main.rs").unwrap();
    for n in 0..=full.parts().len() {
        let prefix = full.prefix(n);
        let suffix: Vec<_> = full.parts()[n..].iter().map(String::as_str).collect();
        assert_eq!(prefix.join(&suffix).unwrap(), full);
    }
    assert_eq!(full.prefix(usize::MAX), full);
}

#[test]
fn state_root_resolve_uses_the_explicit_process_override() {
    const CHILD: &str = "TAMMA_TEST_EXPLICIT_STATE_ROOT";
    if let Some(path) = std::env::var_os(CHILD) {
        assert_eq!(
            tamma_core::StateRoot::resolve().unwrap().path(),
            std::fs::canonicalize(path).unwrap()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("state");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "state_root_resolve_uses_the_explicit_process_override",
        ])
        .env(CHILD, &path)
        .env(tamma_core::paths::TAMMA_HOME_ENV, &path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn digest_read_from_storage_compares_equal_to_the_original_request() {
    use tamma_core::RequestDigest;
    let digest = RequestDigest::compute("thread.create", &json!({"project":"test"}));
    assert_eq!(RequestDigest::from_hex(digest.as_str()), digest);
    assert!(EventFilter::all().is_unfiltered());
    assert!(!EventFilter::tagged("project", "test")
        .unwrap()
        .is_unfiltered());
}

#[test]
fn local_home_scrubber_replaces_the_home_prefix_in_log_and_request_text() {
    use tamma_core::homes::{local_homes, Homes, Rules};
    for home in local_homes() {
        let text = format!("{home}/sample/file.txt");
        for rules in [Rules::Request, Rules::Logs] {
            let scrubbed = Homes::local().scrub(&text, rules);
            assert!(!scrubbed.contains(&home), "home should be removed");
            assert!(scrubbed.ends_with("/sample/file.txt"));
        }
    }
}
