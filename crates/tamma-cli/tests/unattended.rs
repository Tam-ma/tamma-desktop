//! `tamma unattended …` (benchmark kits): a new, empty data folder is marked, signed in with a
//! seat token and given the Fast-decisions key and consent without Tamma Desktop. Refused on
//! the default home and on any unmarked folder; secrets never come from argv and never reach
//! output, logs, events or any file but the seat session Desktop also keeps.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_brain_client::seat_vault::{DEVICE_SEED_ITEM, SESSION_ITEM};
use tamma_brain_client::SeatVault as _;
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

/// The #216 setup commands, #245's Jev reasoning switch and the paid-seat Tamma AI engine
/// (each allowed only while setup is open).
const SETUP: [&[&str]; 8] = [
    &["automation-level", "90"],
    &["ranking", "--accept-suggested"],
    &["tutorial", "--complete"],
    &["brain-configure", "--tamma-ai", "on"],
    &["workflow-consent"],
    &["decisions-consent"],
    &["jev-reasoning", "--project", "shop", "on"],
    &["engine", "lite"],
];

/// Answering what waits for a person (allowed after sealing too).
const ANSWERING: [&[&str]; 3] = [
    &["approvals", "list"],
    &["approvals", "answer", "task-missing", "allow"],
    &["approve-start", "--project", "p-missing", "m-missing"],
];

/// `tamma unattended …` with `HOME` pointed at `fake_home` (so the default `~/.tamma` is a
/// throwaway folder) and `--home` only when given.
/// The in-process daemon's stand-in keychain for the folder's seat sign-in and device key.
fn seat_vault(home: &Path) -> Arc<tamma_brain_client::MemorySeatVault> {
    tamma_brain_client::MemorySeatVault::for_dir(
        &std::fs::canonicalize(home).unwrap().join("brain"),
    )
}

fn cmd(fake_home: &Path, home: Option<&Path>, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_tamma"));
    c.env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1");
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
        // A refused command exits without reading its stdin.
        give_stdin(
            child.stdin.take().unwrap(),
            stdin.as_deref().unwrap_or_default().as_bytes(),
        );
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
    let canonical = tamma_core::paths::canonicalize(&default).unwrap();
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
    // Stored where Desktop's own sign-in keeps it: the keychain (in memory in a test binary),
    // never a file.
    assert!(seat_vault(&home).contains(SESSION_ITEM));
    assert!(!home.join("brain").join("session.dat").exists());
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
    let jev = SecretRef::local(vault.backend(), "jev", 1);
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

    // Nothing secret in any output, log, event or file — the seat only in the keychain item
    // Desktop's sign-in also writes.
    let mut files = Vec::new();
    files_under(&home, &mut files);
    let log = home.join("logs").join("tammad.jsonl");
    assert!(
        std::fs::metadata(&log).unwrap().len() > 0,
        "the daemon log must have captured something"
    );
    let seats = [paid_seat, free_seat];
    // Positive control: the secret is where it is meant to be.
    let stored = seat_vault(&home).get(SESSION_ITEM).unwrap().unwrap();
    assert!(stored.contains(free_seat));
    assert!(!home.join("brain").join("session.dat").exists());
    // Messages name the secret by its position only, never its value.
    for (n, secret) in keys.iter().chain(&argv_secrets).chain(&seats).enumerate() {
        for out in &outputs {
            assert!(!out.contains(secret), "secret #{n} leaked to CLI output");
        }
        for file in &files {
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
    let (cfg, _) = scripted_config(&home);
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

    // A paid seat's engine: stored in Tamma's own state, full by default. Signed out, the seat
    // counts as free, so new runs would still use Lite whatever the choice.
    assert_eq!(brain["engine_choice"], "full");
    let v = expect(&step(&["engine", "lite"]).await, 0);
    assert_eq!(v["engine_choice"], "lite");
    assert_eq!(v["engine"], "lite");
    let v = expect(&step(&["engine", "full"]).await, 0);
    assert_eq!(v["engine_choice"], "full");
    expect(&step(&["engine", "fast"]).await, USAGE);
    let brain = kit.call("brain.status", json!({})).await.unwrap();
    assert_eq!(brain["engine_choice"], "full");
    assert_eq!(brain["engine_choosable"], false);

    // Rankings: nothing to rank without an account; then the suggested order for every role.
    expect(&step(&["ranking", "--accept-suggested"]).await, 3);
    kit.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account": "work", "models": ["opus"]}),
    )
    .await
    .unwrap();
    let v = expect(&step(&["ranking", "--accept-suggested"]).await, 0);
    let roles = kit.call("provider.roles.get", json!({})).await.unwrap();
    // Every role the tier's flows use, and only those.
    assert_eq!(
        v["saved"].as_array().unwrap().len(),
        roles["roles"].as_array().unwrap().len()
    );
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
    // The engine choice stays as it was set before the seal (fail closed).
    let err = kit
        .call("brain.configure", json!({"engine": "lite"}))
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    let brain = kit.call("brain.status", json!({})).await.unwrap();
    assert_eq!(brain["engine_choice"], "full");
    // Answering still works.
    let v = expect(&step(&["approvals", "list"]).await, 0);
    assert_eq!(v["approvals"], json!([]));
    expect(
        &step(&["approvals", "answer", "task-missing", "deny"]).await,
        NOT_FOUND,
    );
    // #247: so does approving a start. A kit never sets a test command itself: that command
    // is gone, and the person answers Tamma's question instead.
    let out = step(&["approve-start", "--project", "p-missing", "m-missing"]).await;
    assert_ne!(code(&out), 0, "{}", text(&out));
    assert_ne!(code(&out), REFUSED, "{}", text(&out));
    let out = step(&["test-command", "--repo", ".", "--", "node", "--test"]).await;
    assert_ne!(code(&out), 0, "{}", text(&out));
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
            json!({"roles": [{"role": "orchestrator", "entries": [{"instance_id": "work", "model": "opus"}]}]}),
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

/// A daemon config for `home` whose provider accounts are scripted drivers: signed in, with no
/// binaries or network.
fn scripted_config(
    home: &Path,
) -> (
    tammad::DaemonConfig,
    Arc<tamma_providers::drivers::ScriptedFactory>,
) {
    let factory = tamma_providers::drivers::ScriptedFactory::new();
    let mut cfg = tammad::DaemonConfig::new(StateRoot::open(home).unwrap());
    cfg.inject_tamma_mcp = false;
    cfg.schedule_tick = None;
    cfg.providers = tamma_providers::HubConfig {
        providers_dir: home.join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: tamma_providers::AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: Vec::new(),
        secrets: Some(cfg.secrets.clone()),
        env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    (cfg, factory)
}

fn git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "commit.gpgsign", "false"],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(dir.join("README.md"), "hi\n").unwrap();
    for args in [
        &["add", "-A"][..],
        &["commit", "-q", "--no-verify", "-m", "init"],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success());
    }
}

/// The pending items `approvals list` shows, and its whole output.
async fn listed(fake_home: &Path, home: &Path) -> (Vec<Value>, String) {
    let out = run(cmd(fake_home, Some(home), &["approvals", "list"]), None).await;
    let v = expect(&out, 0);
    (v["approvals"].as_array().unwrap().clone(), text(&out))
}

/// #216 end to end, after runs have started (the folder is sealed): the kit sees and answers a
/// real tool approval (never seeing its input) and a real workflow gate. A peer message card
/// and an automation-level request stay Desktop's: not listed, and refused if answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_kit_answers_real_approvals_but_never_desktop_cards() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    let (cfg, factory) = scripted_config(&home);
    let daemon = tammad::start(cfg).await.unwrap();
    // Tamma Desktop's session stands in for whatever starts the work; the kit is a plain client.
    let mut desktop = client(&daemon).await;
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let step = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run(cmd(&fake_home, Some(&home), &args), None)
    };
    let code_of = |e: tammad::ClientError| {
        e.rpc()
            .and_then(|r| r.data.as_ref())
            .and_then(|d| d["code"].as_str())
            .map(str::to_owned)
    };

    // An account, ranked by the kit while setup is open.
    desktop
        .call(
            "provider.account.register",
            json!({"instance_id": "work", "driver": "claude", "account": "work", "models": ["opus"]}),
        )
        .await
        .unwrap();
    desktop
        .call(
            "provider.routing.chain.set",
            json!({"chain": {"id": "work-chain", "scope": {"project": "work", "role": "orchestrator"},
                   "entries": [{"instance_id": "work", "model": "opus"}]}}),
        )
        .await
        .unwrap();
    expect(
        &step(vec!["ranking".into(), "--accept-suggested".into()]).await,
        0,
    );

    // A tool approval whose input holds a canary: the turn seals the folder.
    let canary = ["canary", "tool", "input", "7731"].join("-");
    factory
        .account("work")
        .next_interactive_turn(tamma_providers::drivers::InteractiveTurn {
            text_before: "t".into(),
            approval_tool: Some("Bash".into()),
            approval_input: Some(json!({"command": format!("echo {canary}")})),
            ..Default::default()
        });
    let started = desktop
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-kit", "project_id": "work", "input": "go"}),
        )
        .await
        .unwrap();
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();
    let page = |turn_id: String| json!({"turn_id": turn_id, "after_seq": u64::MAX, "limit": 1});
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let v = desktop
            .call("provider.turn.events", page(turn_id.clone()))
            .await
            .unwrap();
        if v["pending_approvals"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "no tool approval");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(home.join(tamma_core::unattended::SEALED_FILE).is_file());

    // A workflow gate: before the tutorial is finished the run waits for an approval.
    let repo = tmp.path().join("repo");
    git_repo(&repo);
    let wf = desktop
        .call(
            "workflow.start",
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-1", "project_id": "work",
                   "repo_path": repo.to_string_lossy(), "test_command": ["make", "test"], "title": "Greeting"}),
        )
        .await
        .unwrap();
    assert_eq!(wf["status"], "waiting", "{wf}");

    // A peer message between two projects on this computer: a Desktop-only card.
    let mut projects = Vec::new();
    for name in ["alpha", "beta"] {
        let dir = tmp.path().join(name);
        git_repo(&dir);
        let added = desktop
            .call("project.add", json!({"path": dir.to_string_lossy()}))
            .await
            .unwrap();
        projects.push(added["project_id"].as_str().unwrap().to_owned());
    }
    let peer = desktop
        .call(
            "orc.peer.send",
            json!({"message_id": "kit-pm-1", "from_project_id": projects[0],
                   "to_project_id": projects[1], "text": "hello"}),
        )
        .await
        .unwrap();
    assert_eq!(peer["state"], "needs_you", "{peer}");
    let peer_task = peer["task_id"].as_str().unwrap().to_owned();
    // And an automation-level request.
    kit.call(
        "governance.dial.request",
        json!({"value": 100, "surface": "cli", "command_id": tamma_core::CommandId::generate().to_string()}),
    )
    .await
    .unwrap();

    // The list: the tool approval (no input) and the workflow gate, nothing Desktop's.
    let (items, out) = listed(&fake_home, &home).await;
    assert!(
        !out.contains(&canary),
        "the tool input leaked into the list"
    );
    let tool = items
        .iter()
        .find(|i| i["type"] == "tool")
        .expect("the tool approval is listed")
        .clone();
    assert_eq!(tool["tool"], "Bash");
    let gate = items
        .iter()
        .find(|i| i["type"] == "task")
        .expect("the workflow gate is listed")
        .clone();
    assert_eq!(gate["kind"], "action");
    assert_eq!(items.len(), 2, "only the two approvals are listed");
    assert!(items.iter().all(|i| i["id"] != peer_task.as_str()));

    // A peer message card is refused, whether through the CLI or straight to the daemon.
    expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            peer_task.clone(),
            "allow".into(),
        ])
        .await,
        NOT_FOUND,
    );
    let inbox = kit
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    let card = inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == peer_task.as_str())
        .unwrap()
        .clone();
    let err = kit
        .call(
            "task.respond",
            json!({"task_id": peer_task, "expected_revision": card["revision"],
                   "command_id": tamma_core::CommandId::generate().to_string(), "response": "accept"}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        code_of(err).as_deref(),
        Some(tammad::CODE_USER_SESSION_REQUIRED)
    );

    // An agent (this test process plays one; the `tamma` it starts is its descendant) may not
    // answer, even what the kit may.
    let agent = daemon.agent_pids().register(std::process::id());
    let id = gate["id"].as_str().unwrap().to_owned();
    let v = expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            id.clone(),
            "allow".into(),
        ])
        .await,
        REFUSED,
    );
    assert_eq!(
        v["error"]["daemonCode"],
        tammad::CODE_AGENT_FORBIDDEN,
        "{v}"
    );
    drop(agent);

    // Neither takes a revision (a gate would take one as a denial): `revise` is refused before
    // asking for feedback, with the answers that apply, and answers nothing.
    assert_eq!(tool["answers"], json!(["allow", "deny"]), "{tool}");
    assert_eq!(gate["answers"], json!(["allow", "deny"]), "{gate}");
    for (item, what) in [(&tool, "a tool approval"), (&gate, "this action card")] {
        let item_id = item["id"].as_str().unwrap().to_owned();
        for feedback in [None, Some("try again")] {
            let mut args = vec![
                "approvals".to_owned(),
                "answer".into(),
                item_id.clone(),
                "revise".into(),
            ];
            if let Some(f) = feedback {
                args.extend(["-m".to_owned(), f.to_owned()]);
            }
            let v = expect(&step(args).await, USAGE);
            let why = v["error"]["message"].as_str().unwrap_or_default();
            assert!(
                why.starts_with(&format!("{what} takes no `revise`"))
                    && why.contains(&format!("approvals answer {item_id} deny")),
                "{v}"
            );
        }
    }
    assert_eq!(
        listed(&fake_home, &home).await.0.len(),
        2,
        "nothing was answered"
    );

    // The kit answers both.
    let v = expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            tool["id"].as_str().unwrap().into(),
            "allow".into(),
        ])
        .await,
        0,
    );
    assert_eq!(v["decision"], "allowed");
    let v = desktop
        .call("provider.turn.events", page(turn_id.clone()))
        .await
        .unwrap();
    assert_eq!(v["pending_approvals"], json!([]), "{v}");
    let v = expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            id.clone(),
            "deny".into(),
            "-m".into(),
            "not in this run".into(),
        ])
        .await,
        0,
    );
    assert_eq!(v["decision"], "denied");
    let (items, _) = listed(&fake_home, &home).await;
    assert_eq!(items, Vec::<Value>::new());
    let all = kit
        .call("task.inbox", json!({"state": "all"}))
        .await
        .unwrap();
    let answered = all["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(answered["state"], "resolved", "{answered}");
    // The peer message card is still waiting for Desktop.
    let inbox = kit
        .call("task.inbox", json!({"state": "pending"}))
        .await
        .unwrap();
    assert!(inbox["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["task_id"] == peer_task.as_str()));
    daemon.shutdown().await;
}

/// #238: a benchmark run whose diff reviews keep asking for changes reaches the escalation
/// card #235 opens once the fix rounds are spent. `approvals list` names the card's kind and
/// the answers it takes; `allow` is refused with the way out; `revise` needs feedback; and
/// `revise -m <feedback>` sends it as a revision, so the run gets one more fix round carrying it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_kit_grants_another_fix_round_on_a_review_escalation_card() {
    use tamma_workflows::documents::DocumentTypeKey;
    use tamma_workflows::ports::{
        ImplementPhase, RecordingForge, Scripted as Turn, ScriptedAgent, ScriptedChat,
        ScriptedImplementer, ScriptedRunner,
    };

    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    tamma_workflows::tutorial::testing::seed_finished(&home.join("workflows")).unwrap();
    // With no downloaded prompt store, the roles need prompts to run stages.
    tamma_workflows::role_prompts::testing::seed_system_prompts(&home).unwrap();

    // Scripted agents: the plan's review approves; the first diff review and both fix rounds'
    // reviews (max_rounds 2) ask for changes; the round the kit grants is approved.
    let agent = ScriptedAgent::new();
    for verdict in [
        "approve",
        "reject",
        "request_changes",
        "request_changes",
        "approve",
    ] {
        let issues = if verdict == "approve" {
            vec![]
        } else {
            vec![
                json!({"id": "overflow", "severity": "major", "category": "correctness",
                        "description": "The total can overflow.", "proposedAction": "Use checked addition."}),
            ]
        };
        agent.push(
            DocumentTypeKey::Review,
            Turn::Review {
                verdict: verdict.into(),
                issues,
            },
        );
    }
    let implementer = ScriptedImplementer::new();
    implementer.on(
        ImplementPhase::Green,
        &[("src/sum.rs", "pub fn sum() {}\n")],
    );
    let runner = ScriptedRunner::new();
    runner.outcomes(&[false, true]);
    let (mut cfg, _) = scripted_config(&home);
    cfg.workflows.ports = tamma_workflows::Ports {
        agent: agent.clone(),
        implementer: implementer.clone(),
        runner,
        forge: RecordingForge::new(),
        chat: ScriptedChat::new(),
        workspace: None,
        hub: None,
        ..tamma_workflows::Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
    };
    cfg.workflow_ports_injected = true;
    cfg.workflows.requirements.gate_work = false;
    cfg.workflows.devruns.enabled = false;
    cfg.workflows.fast_path = false;
    cfg.decision_vault = Some(Arc::new(MemoryVault::new()));
    let daemon = tammad::start(cfg).await.unwrap();
    let mut desktop = client(&daemon).await;
    let step = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run(cmd(&fake_home, Some(&home), &args), None)
    };
    let fixes = || {
        implementer
            .calls()
            .into_iter()
            .filter(|r| r.phase == ImplementPhase::Fix)
            .collect::<Vec<_>>()
    };

    desktop
        .call("governance.dial.set", json!({"value": 100}))
        .await
        .unwrap();
    let repo = tmp.path().join("repo");
    git_repo(&repo);
    desktop
        .call(
            "config.set_local",
            json!({"repo_path": repo, "scope": "runtime", "path": "project.test_command",
                   "value": ["make", "test"]}),
        )
        .await
        .unwrap();
    let wf = desktop
        .call(
            "workflow.start",
            json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-238", "project_id": "work",
                   "repo_path": repo.to_string_lossy(), "test_command": ["make", "test"], "title": "Sum"}),
        )
        .await
        .unwrap();
    let workflow_id = wf["workflow_id"].clone();
    assert_eq!(wf["status"], "waiting", "{wf}");
    assert_eq!(fixes().len(), 2, "{wf}");

    // The list names the card's kind and the answers it takes, in JSON and for a person.
    let (items, _) = listed(&fake_home, &home).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let card = items[0].clone();
    assert_eq!(card["type"], "task", "{card}");
    assert_eq!(card["kind"], "escalation", "{card}");
    assert_eq!(card["card"], "review_escalation", "{card}");
    assert_eq!(card["answers"], json!(["revise", "deny"]), "{card}");
    let id = card["id"].as_str().unwrap().to_owned();
    let human = Command::new(env!("CARGO_BIN_EXE_tamma"))
        .env(tamma_core::os_keychain::TEST_NO_OS_KEYCHAIN_ENV, "1")
        .arg("--home")
        .arg(&home)
        .args(["unattended", "approvals", "list"])
        .env("HOME", &fake_home)
        .env_remove("TAMMA_HOME")
        .env_remove(tamma_core::AGENT_SESSION_ENV)
        .env("TAMMA_NO_BOOTSTRAP", "1")
        .output()
        .unwrap();
    let human = text(&human);
    for want in [
        "KIND",
        "ANSWERS",
        "review_escalation",
        "revise: Request revision (recommended) | deny: Reject",
    ] {
        assert!(human.contains(want), "{want}: {human}");
    }

    // `allow` is refused here, before the daemon is asked, with the answers that apply.
    let v = expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            id.clone(),
            "allow".into(),
        ])
        .await,
        USAGE,
    );
    let why = v["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        why.contains(&format!("approvals answer {id} revise -m <feedback>"))
            && why.contains(&format!("approvals answer {id} deny")),
        "{v}"
    );
    // `revise` without feedback, or with only spaces, is refused the same way.
    for extra in [
        vec![],
        vec!["-m".to_owned(), "   ".to_owned()],
        vec!["--message".to_owned(), String::new()],
    ] {
        let mut args = vec![
            "approvals".to_owned(),
            "answer".into(),
            id.clone(),
            "revise".into(),
        ];
        args.extend(extra);
        let v = expect(&step(args).await, USAGE);
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("-m <feedback>"),
            "{v}"
        );
    }
    let (items, _) = listed(&fake_home, &home).await;
    assert_eq!(items, vec![card.clone()], "nothing was answered");

    // `revise -m` grants one more fix round, which carries the feedback.
    let v = expect(
        &step(vec![
            "approvals".into(),
            "answer".into(),
            id.clone(),
            "revise".into(),
            "--message".into(),
            "Keep the output format unchanged.".into(),
        ])
        .await,
        0,
    );
    assert_eq!(v["decision"], "revised", "{v}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let run = loop {
        let run = desktop
            .call("workflow.status", json!({"workflow_id": workflow_id}))
            .await
            .unwrap();
        if fixes().len() == 3 && run["status"] != "running" && run["status"] != "waiting" {
            break run;
        }
        assert!(std::time::Instant::now() < deadline, "no fix round: {run}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    assert_ne!(run["status"], "rejected", "{run}");
    let review = fixes()[2].diagnosis.clone().unwrap();
    assert_eq!(
        review["personFeedback"], "Keep the output format unchanged.",
        "{review}"
    );
    let all = desktop
        .call("task.inbox", json!({"state": "all"}))
        .await
        .unwrap();
    let answered = all["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(answered["state"], "resolved", "{answered}");
    assert_eq!(
        answered["response"]["decision"], "request_revision",
        "{answered}"
    );
    daemon.shutdown().await;
}

/// #245: the daemon driver turns a project's Jev reasoning on without Desktop, while setup is
/// open; the daemon sees it at once. Only that shape is opened, and agents, a sealed folder and
/// ordinary folders are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jev_reasoning_is_set_without_desktop_while_setup_is_open() {
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    let (cfg, _) = scripted_config(&home);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let repo = tmp.path().join("repo");
    git_repo(&repo);
    let project = kit
        .call("project.add", json!({"path": repo}))
        .await
        .unwrap()["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let step = |args: Vec<String>| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run(cmd(&fake_home, Some(&home), &args), None)
    };
    let switch = |state: &str| {
        vec![
            "jev-reasoning".to_owned(),
            "--project".to_owned(),
            project.clone(),
            state.to_owned(),
        ]
    };
    let enabled = |v: Value| v["enabled"].clone();

    let get = json!({"project_id": project});
    assert_eq!(
        enabled(
            kit.call("project.jev_reasoning.get", get.clone())
                .await
                .unwrap()
        ),
        json!(false)
    );
    let v = expect(&step(switch("on")).await, 0);
    assert_eq!(
        (&v["command"], &v["project_id"], &v["enabled"]),
        (
            &json!("unattended.jev_reasoning"),
            &json!(project),
            &json!(true)
        )
    );
    assert_eq!(
        enabled(
            kit.call("project.jev_reasoning.get", get.clone())
                .await
                .unwrap()
        ),
        json!(true)
    );
    // Stored in Tamma's own settings, never in the repository.
    assert!(!repo.join(".tamma").exists());
    // A project whose Tamma settings have errors: `on` fails (exit 3) and changes nothing;
    // `off` still works.
    std::fs::create_dir_all(repo.join(".tamma")).unwrap();
    std::fs::write(repo.join(".tamma/config.toml"), "autonomy = [\n").unwrap();
    let out = step(switch("on")).await;
    let v = expect(&out, 3);
    assert_eq!(v["error"]["daemonCode"], "CONFIG.VALIDATION_FAILED", "{v}");
    expect(&step(switch("off")).await, 0);
    std::fs::remove_dir_all(repo.join(".tamma")).unwrap();
    assert_eq!(
        enabled(
            kit.call("project.jev_reasoning.get", get.clone())
                .await
                .unwrap()
        ),
        json!(false)
    );
    expect(&step(switch("on")).await, 0);
    // An unknown project.
    let mut unknown = switch("on");
    unknown[2] = "no-such-project".into();
    expect(&step(unknown).await, NOT_FOUND);

    // Only the exact shape is opened: never a repository path or a raw config write.
    for params in [
        json!({"project_id": project, "enabled": false, "repo_path": repo}),
        json!({"project_id": project, "enabled": "off"}),
    ] {
        let err = kit
            .call("project.jev_reasoning.set", params)
            .await
            .unwrap_err();
        assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    }
    let err = kit
        .call(
            "config.set_local",
            json!({"repo_path": repo, "scope": "runtime", "path": "project.jev_reasoning", "value": false}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));

    // Never from an agent session.
    let args = switch("off");
    let mut c = cmd(
        &fake_home,
        Some(&home),
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    c.env(tamma_core::AGENT_SESSION_ENV, "1");
    let v = expect(&run(c, None).await, REFUSED);
    assert_eq!(
        v["error"]["daemonCode"],
        tammad::CODE_AGENT_FORBIDDEN,
        "{v}"
    );

    // Once an agent has run, setup is closed: refused by the command and by the daemon.
    drop(daemon.agent_pids().register(4_000_779));
    let out = step(switch("off")).await;
    expect(&out, REFUSED);
    assert!(text(&out).contains("has already run"), "{}", text(&out));
    let err = kit
        .call(
            "project.jev_reasoning.set",
            json!({"project_id": project, "enabled": false}),
        )
        .await
        .unwrap_err();
    assert!(format!("{err:?}").contains(tammad::CODE_USER_SESSION_REQUIRED));
    assert_eq!(
        enabled(kit.call("project.jev_reasoning.get", get).await.unwrap()),
        json!(true)
    );
    daemon.shutdown().await;
}

/// #246 end to end, while setup is open: adding a Codex account (its model list) and
/// `ranking --accept-suggested` (the sign-in checks behind the suggested order) run the
/// account's program, yet leave the folder unsealed and setup open. The first agent still
/// seals it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adding_an_account_and_ranking_leave_setup_open() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    // A stand-in `codex` on the daemon's search path; every folder it may see is a test one.
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        include_str!("../../tamma-providers/tests/fixtures/fake_cli.py"),
    )
    .unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = tammad::DaemonConfig::new(StateRoot::open(&home).unwrap());
    cfg.inject_tamma_mcp = false;
    cfg.schedule_tick = None;
    let mut ambient = vec![(
        "PATH".to_owned(),
        format!("{}:/usr/bin:/bin", bin.display()),
    )];
    ambient.extend(
        ["HOME", "USERPROFILE", "CODEX_HOME"]
            .map(|k| (k.to_owned(), fake_home.join(k).display().to_string())),
    );
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::NoKeychain);
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let calls = || std::fs::read_to_string(bin.join("calls")).unwrap_or_default();
    let sealed = || home.join(tamma_core::unattended::SEALED_FILE).exists();

    kit.call(
        "provider.account.register",
        json!({"instance_id": "codex-work", "driver": "codex", "account_home": "isolated"}),
    )
    .await
    .unwrap();
    // Registering starts the account's model list in the background: wait until it ran.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !calls().contains("codex app-server") {
        assert!(std::time::Instant::now() < deadline, "{}", calls());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!sealed(), "adding the account sealed the folder");

    let v = expect(
        &run(
            cmd(&fake_home, Some(&home), &["ranking", "--accept-suggested"]),
            None,
        )
        .await,
        0,
    );
    assert!(calls().contains("codex login status"), "{}", calls());
    let roles = kit.call("provider.roles.get", json!({})).await.unwrap();
    assert_eq!(
        v["saved"].as_array().unwrap().len(),
        roles["roles"].as_array().unwrap().len()
    );
    assert_eq!(roles["needs_ranking"], false);
    assert!(roles["roles"].to_string().contains("codex-work"), "{roles}");
    assert!(!sealed(), "reading the roles sealed the folder");
    assert!(home.join(MARKER_FILE).is_file());
    // Setup is still open.
    let v = expect(
        &run(
            cmd(&fake_home, Some(&home), &["automation-level", "90"]),
            None,
        )
        .await,
        0,
    );
    assert_eq!(v["value"], 90);

    // The first agent still seals it.
    drop(daemon.agent_pids().register(4_000_779));
    assert!(sealed());
    expect(
        &run(
            cmd(&fake_home, Some(&home), &["automation-level", "80"]),
            None,
        )
        .await,
        REFUSED,
    );
    daemon.shutdown().await;
}

/// #253: a program a quiet check runs (here the account's `codex --version`, through
/// `provider.detect`) is tracked and marked as an agent session, so neither it nor anything it
/// starts can answer as the person: `approve-start` from inside it is refused by the CLI (the
/// marker) and, with the marker removed, by the daemon (the process tree).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_check_cannot_approve_a_start() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let out = tmp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let approve = format!(
        "HOME='{fake}' USERPROFILE='{fake}' TAMMA_NO_BOOTSTRAP=1 TAMMA_TEST_NO_OS_KEYCHAIN=1 '{tamma}' --home '{home}' --json \
         unattended approve-start --project p-missing m-missing",
        fake = fake_home.display(),
        tamma = env!("CARGO_BIN_EXE_tamma"),
        home = home.display(),
    );
    std::fs::write(
        bin.join("codex"),
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n\
             echo \"session=$TAMMA_AGENT_SESSION\" > '{out}/session'\n\
             {approve} > '{out}/marked.json' 2>/dev/null\n\
             /usr/bin/env -u TAMMA_AGENT_SESSION {approve} > '{out}/unmarked.json' 2>/dev/null\n\
             echo 'codex-cli 0.80.0'\nexit 0\nfi\nexit 1\n",
            out = out.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(bin.join("codex"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = tammad::DaemonConfig::new(StateRoot::open(&home).unwrap());
    cfg.inject_tamma_mcp = false;
    cfg.schedule_tick = None;
    let mut ambient = vec![(
        "PATH".to_owned(),
        format!("{}:/usr/bin:/bin", bin.display()),
    )];
    ambient.extend(
        ["HOME", "USERPROFILE", "CODEX_HOME"]
            .map(|k| (k.to_owned(), fake_home.join(k).display().to_string())),
    );
    cfg.providers.ambient = tamma_providers::AmbientEnv::Fixed(ambient);
    cfg.providers.env_secrets = Arc::new(tamma_providers::env_secrets::NoKeychain);
    cfg.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    let daemon = tammad::start(cfg).await.unwrap();
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    kit.call(
        "provider.account.register",
        json!({"instance_id": "codex-work", "driver": "codex", "account_home": "isolated"}),
    )
    .await
    .unwrap();
    let detected = kit
        .call("provider.detect", json!({"instance_id": "codex-work"}))
        .await
        .unwrap();
    assert_eq!(detected["installed"], true, "{detected}");
    let read = |name: &str| std::fs::read_to_string(out.join(name)).unwrap_or_default();
    assert_eq!(read("session").trim(), "session=1");
    for name in ["marked.json", "unmarked.json"] {
        let v: Value = serde_json::from_str(&read(name))
            .unwrap_or_else(|e| panic!("{name}: {e}: {}", read(name)));
        assert_eq!(
            v["error"]["daemonCode"],
            tammad::CODE_AGENT_FORBIDDEN,
            "{name}: {v}"
        );
    }
    // The kit itself still may (the proposal does not exist: refused only for that).
    let out = run(
        cmd(
            &fake_home,
            Some(&home),
            &["approve-start", "--project", "p-missing", "m-missing"],
        ),
        None,
    )
    .await;
    assert_ne!(code(&out), REFUSED, "{}", text(&out));
    daemon.shutdown().await;
}

/// `tamma unattended enroll`: an owner-made test seat signs in on this folder's own device key
/// with a one-time code from a file or stdin. The code is never taken from argv, never echoed
/// and written to no file; a used or malformed code is a bad secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_test_seat_enrolls_with_a_one_time_code_from_a_file_or_stdin() {
    use tamma_brain_client::mock::SeatLedger;
    use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};

    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);

    let auth = MockAuthServer::start(SeatLedger::default(), MockAuthOptions::default())
        .await
        .unwrap();
    let root = StateRoot::open(&home).unwrap();
    let mut cfg = tammad::DaemonConfig::new(root);
    cfg.brain.auth_url_override = Some(auth.url());
    let daemon = tammad::start(cfg).await.unwrap();

    // On the command line: refused before anything is read, and never echoed.
    for args in [
        &["enroll", "tse_argv-code-must-not-echo"][..],
        &["enroll", "--code-stdin=tse_argv-code-must-not-echo"][..],
    ] {
        let out = run(cmd(&fake_home, Some(&home), args), None).await;
        expect(&out, USAGE);
        assert!(
            !text(&out).contains("argv-code-must-not-echo"),
            "{}",
            text(&out)
        );
    }
    // Not shaped like a code: a bad secret, and the portal is never asked.
    let out = run(
        cmd(&fake_home, Some(&home), &["enroll", "--code-stdin"]),
        Some("not-a-code\n".into()),
    )
    .await;
    expect(&out, BAD_SECRET);
    assert_eq!(
        auth.count(tamma_brain_client::auth_flow::auth_paths::TEST_SEAT_ENROLL),
        0
    );

    // From a file: signed in as a test seat on this folder's device key.
    let code = auth.issue_enrollment_code();
    let code_file = tmp.path().join("enrollment-code");
    std::fs::write(&code_file, format!("{code}\n")).unwrap();
    let out = run(
        cmd(
            &fake_home,
            Some(&home),
            &[
                "enroll",
                "--code-file",
                code_file.to_str().unwrap(),
                "--label",
                "bench setup 2",
            ],
        ),
        None,
    )
    .await;
    let v = expect(&out, 0);
    assert_eq!(v["command"], "unattended.enroll");
    assert_eq!(v["test_seat"], true, "{v}");
    assert_eq!(v["signed_in"], true, "{v}");
    assert_eq!(v["seat_tier"], "pro", "{v}");
    assert!(!text(&out).contains(&code));
    assert!(seat_vault(&home).contains(SESSION_ITEM));
    assert!(seat_vault(&home).contains(DEVICE_SEED_ITEM));
    for name in ["session.dat", "device.key"] {
        assert!(!home.join("brain").join(name).exists(), "{name}");
    }

    // The same code again, from stdin: used up, so a bad secret.
    let out = run(
        cmd(&fake_home, Some(&home), &["enroll", "--code-stdin"]),
        Some(format!("{code}\n")),
    )
    .await;
    expect(&out, BAD_SECRET);
    assert!(!text(&out).contains(&code));

    daemon.shutdown().await;
    let mut files = Vec::new();
    files_under(&home, &mut files);
    for f in files {
        let bytes = std::fs::read(&f).unwrap();
        assert!(
            !bytes.windows(code.len()).any(|w| w == code.as_bytes()),
            "the enrollment code was written to {}",
            f.display()
        );
    }
}

/// Free test seat (`seat_tier: free, tamma_ai_enabled: true`) works end-to-end via the
/// unattended CLI both when `brain-configure --tamma-ai on` + `workflow-consent` run before
/// `enroll` and when `enroll` runs first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_free_test_seat_auto_registers_on_lite_regardless_of_unattended_step_order() {
    use tamma_brain_client::mock::{MockBrain, SeatLedger};
    use tamma_brain_client::mock_auth::{MockAuthOptions, MockAuthServer};
    use tamma_brain_client::protocol::SeatTier;

    for enroll_first in [false, true] {
        let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
        let fake_home = tmp.path().join("u");
        std::fs::create_dir(&fake_home).unwrap();
        let home = tmp.path().join("h");
        expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);

        let ledger = SeatLedger::default();
        let brain = MockBrain::start_with_ledger(ledger.clone(), "SENTINEL-free-lite-unattended")
            .await
            .unwrap();
        let auth = MockAuthServer::start(
            ledger,
            MockAuthOptions {
                seat_tier: SeatTier::Free,
                tamma_ai_enabled: true,
                brain_url: Some(brain.url()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (mut cfg, _) = scripted_config(&home);
        cfg.brain.auth_url_override = Some(auth.url());
        let daemon = tammad::start(cfg).await.unwrap();
        let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
            .await
            .unwrap();

        // Prepare provider ranking + tutorial so `brain.run.start` can reach the Brain.
        expect(
            &run(
                cmd(&fake_home, Some(&home), &["tutorial", "--complete"]),
                None,
            )
            .await,
            0,
        );
        kit.call(
            "provider.account.register",
            json!({"instance_id": "work", "driver": "claude", "account": "work", "models": ["opus"]}),
        )
        .await
        .unwrap();
        expect(
            &run(
                cmd(&fake_home, Some(&home), &["ranking", "--accept-suggested"]),
                None,
            )
            .await,
            0,
        );

        let code = auth.issue_enrollment_code();
        if enroll_first {
            let v = expect(
                &run(
                    cmd(&fake_home, Some(&home), &["enroll", "--code-stdin"]),
                    Some(format!("{code}\n")),
                )
                .await,
                0,
            );
            assert_eq!(v["seat_tier"], "free", "{v}");
            assert_eq!(v["device_registered"], false, "{v}");
            assert_eq!(brain.request_count(), 0);

            let cfg_out = expect(
                &run(
                    cmd(
                        &fake_home,
                        Some(&home),
                        &["brain-configure", "--tamma-ai", "on"],
                    ),
                    None,
                )
                .await,
                0,
            );
            assert_eq!(cfg_out["device_registered"], false, "{cfg_out}");
            assert_eq!(brain.request_count(), 0, "consent not yet accepted");

            expect(
                &run(cmd(&fake_home, Some(&home), &["engine", "lite"]), None).await,
                0,
            );
            assert_eq!(brain.request_count(), 0, "consent still not accepted");

            let consent = expect(
                &run(cmd(&fake_home, Some(&home), &["workflow-consent"]), None).await,
                0,
            );
            assert_eq!(consent["accepted"], true, "{consent}");
            assert_eq!(consent["device_registered"], true, "{consent}");
        } else {
            let cfg_out = expect(
                &run(
                    cmd(
                        &fake_home,
                        Some(&home),
                        &["brain-configure", "--tamma-ai", "on"],
                    ),
                    None,
                )
                .await,
                0,
            );
            assert_eq!(cfg_out["device_registered"], false, "{cfg_out}");
            expect(
                &run(cmd(&fake_home, Some(&home), &["workflow-consent"]), None).await,
                0,
            );
            let v = expect(
                &run(
                    cmd(&fake_home, Some(&home), &["enroll", "--code-stdin"]),
                    Some(format!("{code}\n")),
                )
                .await,
                0,
            );
            assert_eq!(v["seat_tier"], "free", "{v}");
            assert_eq!(v["device_registered"], true, "{v}");
        }

        let st = kit.call("brain.status", json!({})).await.unwrap();
        assert_eq!(st["signed_in"], true, "{st}");
        assert_eq!(st["seat_tier"], "free", "{st}");
        assert_eq!(st["tamma_ai_entitled"], true, "{st}");
        assert_eq!(st["engine"], "lite", "{st}");
        assert_eq!(st["device_registered"], true, "{st}");
        assert_eq!(brain.count("/v1/devices/register"), 1);
        assert_eq!(brain.count("/v1/lite/devices/register"), 0);

        let started = kit
            .call(
                "brain.run.start",
                json!({
                    "workflow_id": "feature.v1",
                    "issue": {"title": "Free seat Lite run"},
                    "wait": false,
                }),
            )
            .await
            .unwrap();
        assert!(started["run_id"].is_string(), "{started}");
        assert_eq!(brain.count("/v1/workflows/start"), 1);
        assert_eq!(brain.count("/v1/lite/workflows/start"), 0);

        daemon.shutdown().await;
    }

    // Unreachable Brain during `tamma unattended workflow-consent`: consent still persists and
    // returns `accepted: true` with `auto_register_error` (never fails consent).
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let tmp = tempfile::Builder::new().prefix("tu").tempdir().unwrap();
    let fake_home = tmp.path().join("u");
    std::fs::create_dir(&fake_home).unwrap();
    let home = tmp.path().join("h");
    expect(&run(cmd(&fake_home, Some(&home), &["init"]), None).await, 0);
    let auth = MockAuthServer::start(
        SeatLedger::default(),
        MockAuthOptions {
            seat_tier: SeatTier::Free,
            tamma_ai_enabled: true,
            brain_url: Some(format!("http://127.0.0.1:{dead_port}")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (mut cfg, _) = scripted_config(&home);
    cfg.brain.auth_url_override = Some(auth.url());
    let daemon = tammad::start(cfg).await.unwrap();
    let mut kit = tammad::Client::connect_and_hello(daemon.endpoint(), "kit")
        .await
        .unwrap();
    let code = auth.issue_enrollment_code();
    expect(
        &run(
            cmd(&fake_home, Some(&home), &["enroll", "--code-stdin"]),
            Some(format!("{code}\n")),
        )
        .await,
        0,
    );
    expect(
        &run(
            cmd(
                &fake_home,
                Some(&home),
                &["brain-configure", "--tamma-ai", "on"],
            ),
            None,
        )
        .await,
        0,
    );
    let consent = expect(
        &run(cmd(&fake_home, Some(&home), &["workflow-consent"]), None).await,
        0,
    );
    assert_eq!(consent["accepted"], true, "{consent}");
    assert!(consent["auto_register_error"].is_string(), "{consent}");
    let st = kit.call("brain.status", json!({})).await.unwrap();
    assert_eq!(st["workflow_consent"], true, "{st}");
    daemon.shutdown().await;
}
