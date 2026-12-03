//! `tamma unattended …` (benchmark kits): a new, empty data folder is marked, signed in with a
//! seat token and given the Fast-decisions key and consent without Tamma Desktop. Refused on
//! the default home and on any unmarked folder; secrets never come from argv and never reach
//! output, logs, events or any file but the seat session Desktop also keeps.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_connectors::http::HttpResponse;
use tamma_connectors::testing::Scripted;
use tamma_connectors::vault::{MemoryVault, SecretRef, SecretVault};
use tamma_core::unattended::MARKER_FILE;
use tamma_core::StateRoot;

const REFUSED: i32 = 9;
const BAD_SECRET: i32 = 4;
const NETWORK: i32 = 13;
const KEYCHAIN: i32 = 14;
const USAGE: i32 = 2;
const NOT_FOUND: i32 = 6;

/// The #216 setup commands (each allowed only while setup is open).
const SETUP: [&[&str]; 6] = [
    &["automation-level", "90"],
    &["ranking", "--accept-suggested"],
    &["tutorial", "--complete"],
    &["brain-configure", "--tamma-ai", "on"],
    &["workflow-consent"],
    &["decisions-consent"],
];

/// Answering what waits for a person (allowed after sealing too).
const ANSWERING: [&[&str]; 2] = [
    &["approvals", "list"],
    &["approvals", "answer", "task-missing", "allow"],
];

/// `tamma unattended …` with `HOME` pointed at `fake_home` (so the default `~/.tamma` is a
/// throwaway folder) and `--home` only when given.
fn cmd(fake_home: &Path, home: Option<&Path>, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tamma"));
    if let Some(home) = home {
        c.arg("--home").arg(home);
    }
    c.arg("--json")
        .arg("unattended")
        .args(args)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .env_remove("TAMMA_HOME")
        .env_remove("TAMMA_JEV_KEY")
        .env_remove("TAMMA_DAEMON_BIN")
        .env_remove(tamma_core::AGENT_SESSION_ENV)
        .env("TAMMA_NO_BOOTSTRAP", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

async fn run(mut c: Command, stdin: Option<String>) -> Output {
    tokio::task::spawn_blocking(move || {
        let mut child = c.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(s) = stdin {
            input.write_all(s.as_bytes()).unwrap();
        }
        drop(input);
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn expect(out: &Output, want: i32) -> Value {
    assert_eq!(code(out), want, "{}", text(out));
    stdout_json(out)
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            files_under(&path, out);
        } else if meta.is_file() {
            out.push(path);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_on_the_default_home_and_on_unmarked_folders() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let default = fake_home.join(".tamma");

    // No --home / TAMMA_HOME means the default home: refused, and nothing is created.
    expect(&run(cmd(&fake_home, None, &["init"]), None).await, REFUSED);
    expect(
        &run(cmd(&fake_home, Some(&default), &["init"]), None).await,
        REFUSED,
    );
    assert!(!default.exists());
    // Nor through `..` (refused outright) or a symlink to it.
    let via = fake_home.join("x").join("..").join(".tamma");
    expect(
        &run(cmd(&fake_home, Some(&via), &["init"]), None).await,
        REFUSED,
    );
    assert!(!default.exists() && !fake_home.join("x").exists());
    #[cfg(unix)]
    {
        std::fs::create_dir(&default).unwrap();
        let link = tmp.path().join("kit");
        std::os::unix::fs::symlink(&default, &link).unwrap();
        expect(
            &run(cmd(&fake_home, Some(&link), &["init"]), None).await,
            REFUSED,
        );
        assert!(!default.join(MARKER_FILE).exists());
        std::fs::remove_dir(&default).unwrap();
    }

    // Even a marker placed by hand in the default home does not count.
    std::fs::create_dir(&default).unwrap();
    let canonical = std::fs::canonicalize(&default).unwrap();
    std::fs::write(
        default.join(MARKER_FILE),
        serde_json::to_vec(&json!({"v": 1, "home": canonical, "created_at": "x"})).unwrap(),
    )
    .unwrap();
    expect(
        &run(
            cmd(&fake_home, Some(&default), &["decisions-consent"]),
            None,
        )
        .await,
        REFUSED,
    );
    expect(
        &run(cmd(&fake_home, None, &["decisions-consent"]), None).await,
        REFUSED,
    );

    // A folder that already holds state can't be marked, and its commands are refused before
    // any secret is read or the daemon is reached.
    let used = tmp.path().join("used");
    std::fs::create_dir(&used).unwrap();
    std::fs::write(used.join("tamma.db"), b"state").unwrap();
    expect(
        &run(cmd(&fake_home, Some(&used), &["init"]), None).await,
        REFUSED,
    );
    assert!(!used.join(MARKER_FILE).exists());
    let out = run(
        cmd(&fake_home, Some(&used), &["signin", "--token-stdin"]),
        Some("test-seat-token.e30.sig\n".into()),
    )
    .await;
    expect(&out, REFUSED);
    let out = run(
        cmd(&fake_home, Some(&used), &["decisions-key", "--key-stdin"]),
        Some("test-jev-key-unmarked\n".into()),
    )
    .await;
    expect(&out, REFUSED);
    assert!(!text(&out).contains("test-jev-key-unmarked"));
    // A secret on the command line is a usage error even here, and is not echoed.
    for args in [
        &["signin", "test-seat-token-argv"][..],
        &["signin", "--token", "test-seat-token-argv"][..],
        &["decisions-key", "--key=test-seat-token-argv"][..],
        // A value glued to a flag that takes none fails inside clap: still not echoed.
        &["signin", "--token-stdin=test-seat-token-argv"][..],
        &["decisions-key", "--key-stdin=test-seat-token-argv"][..],
        &["decisions-key", "--no-verify=test-seat-token-argv"][..],
    ] {
        let out = run(cmd(&fake_home, Some(&used), args), None).await;
        expect(&out, USAGE);
        assert!(
            !text(&out).contains("test-seat-token-argv"),
            "{}",
            text(&out)
        );
    }

    // A missing folder is not created by a refused command.
    let missing = tmp.path().join("missing");
    expect(
        &run(
            cmd(&fake_home, Some(&missing), &["decisions-consent"]),
            None,
        )
        .await,
        REFUSED,
    );
    assert!(!missing.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_desktop_opens_is_no_longer_unattended() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    let cfg = tammad::DaemonConfig::new(StateRoot::open(&home).unwrap())
        .with_user_session_secret(Some(tammad::UserSessionSecret::generate()));
    let daemon = tammad::start(cfg).await.unwrap();
    assert!(!home.join(MARKER_FILE).exists());
    assert!(!tamma_core::unattended::origin(&home));
    expect(
        &run(cmd(&fake_home, Some(&home), &["decisions-consent"]), None).await,
        REFUSED,
    );
    // And the daemon keeps Desktop's gate for plain clients.
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let err = raw
        .call("decision.key.set", json!({"key": "test-jev-key-desktop"}))
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    daemon.shutdown().await;

    // A Desktop launch also removes the seal of a folder whose runs already started.
    let ran = tmp.path().join("r");
    expect(&run(cmd(&fake_home, Some(&ran), &["init"]), None).await, 0);
    tamma_core::unattended::seal(&ran).unwrap();
    assert!(tamma_core::unattended::origin(&ran));
    let cfg = tammad::DaemonConfig::new(StateRoot::open(&ran).unwrap())
        .with_user_session_secret(Some(tammad::UserSessionSecret::generate()));
    tammad::start(cfg).await.unwrap().shutdown().await;
    assert!(!ran.join(tamma_core::unattended::SEALED_FILE).exists());
    assert!(!tamma_core::unattended::origin(&ran));

    // A Desktop launch that cannot remove the marker does not start.
    let stuck = tmp.path().join("s");
    expect(
        &run(cmd(&fake_home, Some(&stuck), &["init"]), None).await,
        0,
    );
    std::fs::remove_file(stuck.join(MARKER_FILE)).unwrap();
    std::fs::create_dir_all(stuck.join(MARKER_FILE).join("x")).unwrap();
    let cfg = tammad::DaemonConfig::new(StateRoot::open(&stuck).unwrap())
        .with_user_session_secret(Some(tammad::UserSessionSecret::generate()));
    assert!(matches!(
        tammad::start(cfg).await,
        Err(tammad::StartError::Unattended(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_never_reach_unattended_setup() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);

    // Inside an agent session every `tamma unattended` command is refused, even `init`.
    let other = tmp.path().join("o");
    for args in [&["init"][..]].into_iter().chain(SETUP).chain(ANSWERING) {
        let target = if args == ["init"] { &other } else { &home };
        let mut c = cmd(&fake_home, Some(target), args);
        c.env(tamma_core::AGENT_SESSION_ENV, "1");
        let v = expect(&run(c, None).await, REFUSED);
        assert_eq!(
            v["error"]["daemonCode"],
            tammad::CODE_AGENT_FORBIDDEN,
            "{v}"
        );
    }
    assert!(!other.exists());

    let vault = Arc::new(MemoryVault::default());
    let mut cfg = tammad::DaemonConfig::new(StateRoot::open(&home).unwrap());
    cfg.connectors.vault = Some(vault.clone());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    // Consent for a repository's file, or with another scope, is not part of setup.
    for params in [
        json!({"path": "decisions.consent", "value": true, "repo_path": tmp.path()}),
        json!({"path": "decisions.consent", "value": true, "scope": "local"}),
    ] {
        let err = raw.call("config.set_local", params).await.unwrap_err();
        assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    }
    // Setup is open before any agent has run…
    raw.call(
        "config.set_local",
        json!({"path": "decisions.consent", "value": true, "scope": "runtime"}),
    )
    .await
    .unwrap();

    // …and sealed for good by the first agent process, even after it exits.
    drop(daemon.agent_pids().register(4_000_777));
    assert!(home.join(tamma_core::unattended::SEALED_FILE).is_file());
    // Sealing removes the marker; the folder keeps its unattended origin.
    assert!(!home.join(MARKER_FILE).exists());
    assert!(tamma_core::unattended::origin(&home));
    let err = raw
        .call("decision.key.set", json!({"key": "test-jev-key-sealed"}))
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    let out = run(
        cmd(&fake_home, Some(&home), &["decisions-key", "--key-stdin"]),
        Some("test-jev-key-sealed".into()),
    )
    .await;
    expect(&out, REFUSED);
    assert!(text(&out).contains("has already run"), "{}", text(&out));
    assert!(vault.generations("jev").is_empty());
    daemon.shutdown().await;
    // A restarted daemon stays sealed.
    let daemon = tammad::start(tammad::DaemonConfig::new(StateRoot::open(&home).unwrap()))
        .await
        .unwrap();
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let err = raw
        .call("decision.key.verify", json!({}))
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    daemon.shutdown().await;

    // Deleting the seal and restarting reopens nothing: the marker is gone, and the folder
    // holds the daemon's state, so it can't be marked again.
    std::fs::remove_file(home.join(tamma_core::unattended::SEALED_FILE)).unwrap();
    let daemon = tammad::start(tammad::DaemonConfig::new(StateRoot::open(&home).unwrap()))
        .await
        .unwrap();
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let err = raw
        .call(
            "config.set_local",
            json!({"path": "decisions.consent", "value": true}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    expect(
        &run(cmd(&fake_home, Some(&home), &["decisions-consent"]), None).await,
        REFUSED,
    );
    daemon.shutdown().await;
    expect(
        &run(cmd(&fake_home, Some(&home), &["init"]), None).await,
        REFUSED,
    );
    assert!(!home.join(MARKER_FILE).exists());
}

/// An agent's process (or anything it starts) cannot store a seat sign-in, in any folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_descendant_cannot_sign_in() {
    let home = Home::new();
    let daemon = home.start().await;
    // This test process plays the agent: the `tamma` it starts is its descendant.
    let _agent = daemon.agent_pids().register(std::process::id());
    let out = tokio::task::spawn_blocking({
        let p = home.path().to_path_buf();
        move || {
            let mut child = tamma_cmd(&p, &["ai", "login", "--token-stdin", "--json"])
                .env_remove("TAMMA_SEAT_JWT")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"test-seat-token.e30.sig\n")
                .unwrap();
            child.wait_with_output().unwrap()
        }
    })
    .await
    .unwrap();
    let v = expect(&out, REFUSED);
    assert_eq!(
        v["error"]["daemonCode"],
        tammad::CODE_AGENT_FORBIDDEN,
        "{v}"
    );
    assert!(!home.path().join("brain").join("session.dat").exists());
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_marked_folder_is_set_up_without_desktop_and_leaks_nothing() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");

    let v = expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    assert_eq!(v["command"], "unattended.init");
    assert!(home.join(MARKER_FILE).is_file());

    // Capture every daemon log line (trace level) in the folder's own log file.
    std::env::set_var("TAMMAD_LOG", "trace");
    let root = StateRoot::open(&home).unwrap();
    tammad::logging::init(&root, false).unwrap();
    let vault = Arc::new(MemoryVault::default());
    let wire = Arc::new(Scripted::new());
    let mut cfg = tammad::DaemonConfig::new(root);
    cfg.connectors.vault = Some(vault.clone());
    cfg.connectors.transport = wire.clone();
    let daemon = tammad::start(cfg).await.unwrap();

    let paid_seat = "test-seat-token.eyJzZWF0X3RpZXIiOiJwcm8ifQ.sig";
    let free_seat = "test-seat-token.e30.sig";
    let keys = [
        "test-jev-key-0001",
        "test-jev-key-0002",
        "test-jev-key-0003",
        "test-jev-key-0004",
    ];
    let argv_secrets = ["test-seat-token-argv", "test-jev-key-argv"];
    let mut outputs = Vec::new();
    let mut step = |out: Output, want: i32| -> Value {
        let v = expect(&out, want);
        outputs.push(text(&out));
        v
    };

    // A secret given on the command line is refused (and not echoed).
    step(
        run(
            cmd(&fake_home, Some(&home), &["signin", argv_secrets[0]]),
            None,
        )
        .await,
        USAGE,
    );
    step(
        run(
            cmd(&fake_home, Some(&home), &["decisions-key", argv_secrets[1]]),
            None,
        )
        .await,
        USAGE,
    );

    // Paid seat from a file, then a free seat from stdin.
    let token_file = tmp.path().join("seat");
    std::fs::write(&token_file, format!("{paid_seat}\n")).unwrap();
    let v = step(
        run(
            cmd(
                &fake_home,
                Some(&home),
                &["signin", "--token-file", token_file.to_str().unwrap()],
            ),
            None,
        )
        .await,
        0,
    );
    assert_eq!(v["signed_in"], true);
    assert_eq!(v["seat_tier"], "pro");
    let v = step(
        run(
            cmd(&fake_home, Some(&home), &["signin", "--token-stdin"]),
            Some(format!("{free_seat}\n")),
        )
        .await,
        0,
    );
    assert_eq!(v["seat_tier"], "free");
    // Stored where Desktop's own sign-in keeps it.
    assert!(home.join("brain").join("session.dat").is_file());
    // A token that is not a seat token is a bad token.
    step(
        run(
            cmd(&fake_home, Some(&home), &["signin", "--token-stdin"]),
            Some("test-seat-token\n".into()),
        )
        .await,
        BAD_SECRET,
    );

    // The Fast-decisions key: stored in the keychain and checked.
    let jev = SecretRef {
        backend: vault.backend().into(),
        account_id: "jev".into(),
        generation: 1,
    };
    wire.on(
        "GET",
        "/v1/models",
        HttpResponse::json(200, &json!({"data": []})),
    );
    let v = step(
        run(
            cmd(&fake_home, Some(&home), &["decisions-key", "--key-stdin"]),
            Some(format!("{}\n", keys[0])),
        )
        .await,
        0,
    );
    assert_eq!(v["status"], "valid");
    assert_eq!(vault.resolve("jev", &jev).unwrap().expose(), keys[0]);

    // Rejected by the service: a bad key (from the environment this time).
    wire.on("GET", "/v1/models", HttpResponse::json(401, &json!({})));
    let mut c = cmd(&fake_home, Some(&home), &["decisions-key"]);
    c.env("TAMMA_JEV_KEY", keys[1]);
    step(run(c, None).await, BAD_SECRET);

    // The service can't be reached: a network error (from a file).
    let key_file = tmp.path().join("key");
    std::fs::write(&key_file, keys[2]).unwrap();
    step(
        run(
            cmd(
                &fake_home,
                Some(&home),
                &["decisions-key", "--key-file", key_file.to_str().unwrap()],
            ),
            None,
        )
        .await,
        NETWORK,
    );

    // The keychain is locked: keychain unavailable.
    vault.set_locked(true);
    step(
        run(
            cmd(&fake_home, Some(&home), &["decisions-key", "--key-stdin"]),
            Some(keys[3].into()),
        )
        .await,
        KEYCHAIN,
    );
    vault.set_locked(false);

    // Consent.
    let v = step(
        run(cmd(&fake_home, Some(&home), &["decisions-consent"]), None).await,
        0,
    );
    assert_eq!(v["consent"], true);
    let mut c = client(&daemon).await;
    let resolved = c
        .call("config.resolve", json!({"section": "decisions.consent"}))
        .await
        .unwrap();
    assert_eq!(resolved["value"], true);

    // Only these Desktop-only calls opened up: everything else still needs Desktop.
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    for (method, params) in [
        ("decision.key.clear", json!({})),
        (
            "config.set_local",
            json!({"path": "decisions.consent", "value": false}),
        ),
        (
            "config.set_local",
            json!({"path": "decisions.act_enabled", "value": true}),
        ),
        (
            "governance.dial.set",
            json!({"value": 100, "document_overrides": []}),
        ),
        (
            "brain.configure",
            json!({"brain_url": "https://elsewhere.example"}),
        ),
    ] {
        let err = raw.call(method, params).await.unwrap_err();
        assert!(
            format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED),
            "{method}: {err:?}"
        );
    }
    daemon.shutdown().await;

    // Nothing secret in any output, log, event or file — the seat only in the session file
    // Desktop's sign-in also writes.
    let mut files = Vec::new();
    files_under(&home, &mut files);
    let log = home.join("logs").join("tammad.jsonl");
    assert!(
        std::fs::metadata(&log).unwrap().len() > 0,
        "the daemon log must have captured something"
    );
    let session = home.join("brain").join("session.dat");
    let seats = [paid_seat, free_seat];
    // Positive control: the scan finds a secret where one is meant to be.
    let stored = std::fs::read(&session).unwrap();
    assert!(stored
        .windows(free_seat.len())
        .any(|w| w == free_seat.as_bytes()));
    // Messages name the secret by its position only, never its value.
    for (n, secret) in keys.iter().chain(&argv_secrets).chain(&seats).enumerate() {
        for out in &outputs {
            assert!(!out.contains(secret), "secret #{n} leaked to CLI output");
        }
        for file in &files {
            if *file == session && seats.contains(secret) {
                continue;
            }
            let bytes = std::fs::read(file).unwrap();
            assert!(
                !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                "secret #{n} leaked into {}",
                file.display()
            );
        }
    }
    // The seat payload (which identifies the seat) is not in the log either.
    let log_text = std::fs::read_to_string(&log).unwrap();
    assert!(!log_text.contains("eyJzZWF0X3RpZXIiOiJwcm8ifQ"));
}

/// #216: automation level, rankings, tutorial, Tamma AI and workflow consent are set while
/// setup is open; once an agent has run, setup is refused but answering still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_runs_while_open_and_answering_outlives_the_seal() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    // Scripted provider drivers: a signed-in account without binaries or network.
    let mut cfg = tammad::DaemonConfig::new(StateRoot::open(&home).unwrap());
    cfg.inject_tamma_mcp = false;
    cfg.providers = tamma_providers::HubConfig {
        providers_dir: home.join("providers"),
        factory: tamma_providers::drivers::ScriptedFactory::new(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    let daemon = tammad::start(cfg).await.unwrap();
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let step = |args: &'static [&'static str]| run(cmd(&fake_home, Some(&home), args), None);

    // Automation level: only the levels the dial allows.
    let v = expect(&step(&["automation-level", "90"]).await, 0);
    assert_eq!(v["value"], 90);
    expect(&step(&["automation-level", "101"]).await, USAGE);
    let dial = kit.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(dial["value"], 90);

    // The tutorial keeps the level just set.
    let v = expect(&step(&["tutorial", "--complete"]).await, 0);
    assert_eq!(v["completed"], true);
    assert_eq!(v["value"], 90);
    let status = kit
        .call("governance.tutorial.status", json!({}))
        .await
        .unwrap();
    assert_eq!(status["completed"], true);

    // Tamma AI on, and the workflow notice accepted.
    let v = expect(&step(&["brain-configure", "--tamma-ai", "on"]).await, 0);
    assert_eq!(v["tamma_ai_enabled"], true);
    let v = expect(&step(&["workflow-consent"]).await, 0);
    assert_eq!(v["accepted"], true);
    let brain = kit.call("brain.status", json!({})).await.unwrap();
    assert_eq!(brain["tamma_ai_enabled"], true);
    assert_eq!(brain["workflow_consent"], true);

    // Rankings: nothing to rank without an account; then the suggested order for every role.
    expect(&step(&["ranking", "--accept-suggested"]).await, 3);
    kit.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account": "work", "models": ["opus"]}),
    )
    .await
    .unwrap();
    let v = expect(&step(&["ranking", "--accept-suggested"]).await, 0);
    assert_eq!(
        v["saved"].as_array().unwrap().len(),
        tamma_providers::roles::WORK_ROLES.len()
    );
    let roles = kit.call("provider.roles.get", json!({})).await.unwrap();
    assert_eq!(roles["needs_ranking"], false);
    let v = expect(&step(&["ranking", "--accept-suggested"]).await, 0);
    assert_eq!(v["saved"], json!([]));

    // Nothing waits yet. An automation-level request is not an approval: never listed.
    kit.call(
        "governance.dial.request",
        json!({"value": 100, "surface": "cli", "command_id": tamma_core::CommandId::generate().to_string()}),
    )
    .await
    .unwrap();
    let v = expect(&step(&["approvals", "list"]).await, 0);
    assert_eq!(v["approvals"], json!([]));

    // An agent runs: the folder is sealed.
    drop(daemon.agent_pids().register(4_000_778));
    assert!(home.join(tamma_core::unattended::SEALED_FILE).is_file());
    for (n, args) in SETUP.iter().enumerate() {
        let out = step(args).await;
        expect(&out, REFUSED);
        assert!(text(&out).contains("has already run"), "setup row #{n}");
    }
    // The daemon refuses setup too, whatever the client.
    let err = kit
        .call("governance.dial.set", json!({"value": 50}))
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    // Answering still works.
    let v = expect(&step(&["approvals", "list"]).await, 0);
    assert_eq!(v["approvals"], json!([]));
    expect(
        &step(&["approvals", "answer", "task-missing", "deny"]).await,
        NOT_FOUND,
    );
    daemon.shutdown().await;
}

/// #216: a folder that is not unattended (an ordinary one, or one Desktop opened) refuses
/// every new command, setup and answering alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_folders_refuse_setup_and_answering() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let ordinary = Home::new();
    let daemon = ordinary.start().await;
    for (n, args) in SETUP.iter().chain(&ANSWERING).enumerate() {
        let out = run(cmd(&fake_home, Some(ordinary.path()), args), None).await;
        let v = expect(&out, REFUSED);
        assert!(v["error"].is_object(), "row #{n}");
    }
    // Nor without --home (the default home).
    for args in SETUP.iter().chain(&ANSWERING) {
        expect(&run(cmd(&fake_home, None, args), None).await, REFUSED);
    }
    // The daemon keeps Desktop's gate for plain clients.
    let mut raw = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    for (n, (method, params)) in [
        ("governance.dial.set", json!({"value": 90, "surface": "cli"})),
        ("brain.configure", json!({"tamma_ai_enabled": true})),
        ("brain.workflow_consent", json!({})),
        (
            "provider.roles.set",
            json!({"roles": [{"role": "chat", "entries": [{"instance_id": "work", "model": "opus"}]}]}),
        ),
        (
            "task.respond",
            json!({"task_id": "task-missing", "expected_revision": 1, "command_id": tamma_core::CommandId::generate().to_string(), "response": "accept"}),
        ),
        (
            "provider.turn.approval.respond",
            json!({"turn_id": "turn-missing", "request_id": "req-1", "decision": "allow_once"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let err = raw.call(method, params).await.unwrap_err();
        assert!(
            format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED),
            "row #{n}"
        );
    }
    daemon.shutdown().await;

    // A folder Desktop opened is no longer unattended, sealed or not.
    let opened = tmp.path().join("d");
    expect(
        &run(cmd(&fake_home, Some(&opened), &["init"]), None).await,
        0,
    );
    tamma_core::unattended::seal(&opened).unwrap();
    let cfg = tammad::DaemonConfig::new(StateRoot::open(&opened).unwrap())
        .with_user_session_secret(Some(tammad::UserSessionSecret::generate()));
    tammad::start(cfg).await.unwrap().shutdown().await;
    for args in SETUP.iter().chain(&ANSWERING) {
        expect(
            &run(cmd(&fake_home, Some(&opened), args), None).await,
            REFUSED,
        );
    }
}
