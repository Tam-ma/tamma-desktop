//! Tamma's own acts reach the event store: a program the daemon starts outside any agent turn
//! (here, its own git runs when a project is added) is an `ACT.PROCESS.STARTED` event, with the
//! action id and level from the shipped matrix and none of the program's arguments.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{client, Home};
use serde_json::json;
use tamma_core::Seq;
use tamma_store::{EventQuery, Store, StoreConfig};

/// The act sink is process-wide: one daemon per test at a time.
static ONE_DAEMON: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Every `ACT.PROCESS.STARTED` event in the store at `home`.
fn process_acts(home: &Home) -> Vec<tamma_core::StoredEvent> {
    let store = Store::open(&home.root, StoreConfig::default()).unwrap();
    let mut after = Seq::ZERO;
    let mut acts = Vec::new();
    loop {
        let page = store.read_page(&EventQuery::after(after)).unwrap();
        let Some(last) = page.events.last() else {
            break;
        };
        after = last.seq;
        acts.extend(
            page.events
                .into_iter()
                .filter(|e| e.event_type.as_str() == "ACT.PROCESS.STARTED"),
        );
    }
    acts
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemons_own_git_runs_are_act_events_in_the_store() {
    let _one = ONE_DAEMON.lock().await;
    let home = Home::new();
    let tmp = tempfile::Builder::new()
        .prefix("tamma-test")
        .tempdir()
        .unwrap();
    let repo = tamma_core::paths::canonicalize(tmp.path())
        .unwrap()
        .join("project");
    std::fs::create_dir_all(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(init.success());

    let mut config = home.config();
    config.record_own_acts = true;
    let daemon = tammad::start(config).await.unwrap();
    let mut desktop = client(&daemon).await;
    let added = desktop
        .call("project.add", json!({"path": repo}))
        .await
        .unwrap();
    assert_eq!(added["git"], true);
    drop(desktop);
    daemon.shutdown().await;

    let acts = process_acts(&home);
    let git: Vec<_> = acts
        .iter()
        .filter(|e| e.payload["program"] == "git")
        .collect();
    assert!(!git.is_empty(), "no git run was recorded: {acts:?}");
    for e in &git {
        let p = &e.payload;
        let full = tamma_core::act_events::full(e.event_type.as_str(), p);
        assert_eq!(full["decidedBy"], "tamma", "{p}");
        assert!(p["actionId"].as_str().is_some_and(|a| !a.is_empty()), "{p}");
        assert!(
            tamma_core::act_events::missing_fields(e.event_type.as_str(), &full).is_empty(),
            "{p}"
        );
        assert!(tamma_core::act_events::content_keys(p).is_empty(), "{p}");
        // No path past its redaction: never the full folder, and its name only in the
        // home-relative form (`~/…`), which a temporary folder in the home folder takes (as on
        // Windows, `~\AppData\Local\Temp\…`).
        let text = p.to_string();
        let full = serde_json::to_string(&repo.to_string_lossy()).unwrap();
        assert!(
            !text.contains(full.trim_matches('"')),
            "no path past its redaction: {p}"
        );
        if !p["cwd"].as_str().is_some_and(|c| c.starts_with('~')) {
            assert!(!text.contains("project"), "no path past its redaction: {p}");
        }
    }
    assert!(
        git.iter()
            .any(|e| e.payload["actionId"] == "git.read" && e.payload["level"] == 1),
        "a read is `git.read` at its matrix level: {git:?}"
    );
}

/// A start that fails late (here, publishing the pid file) writes out every act recorded so
/// far, the coalesced counts too, before the store shuts down: none is lost to a closed store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_start_writes_out_its_acts_before_the_store_closes() {
    const MARK: &str = "act-test-failed-start";
    let _one = ONE_DAEMON.lock().await;
    let home = Home::new();
    std::fs::create_dir(home.root.pid_path()).unwrap();
    let mut config = home.config();
    config.record_own_acts = true;
    // Reads recorded the whole time the daemon starts: past the first few on one key, they are
    // folded into a count that only closing the sink writes out.
    let starting = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let recorder = {
        let starting = starting.clone();
        std::thread::spawn(move || {
            while starting.load(std::sync::atomic::Ordering::Relaxed) {
                tamma_core::act_own::record(tamma_core::process::started(
                    MARK,
                    &[],
                    None,
                    Some("git.read"),
                ));
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
        })
    };
    let error = tammad::start(config).await.unwrap_err();
    starting.store(false, std::sync::atomic::Ordering::Relaxed);
    recorder.join().unwrap();
    assert!(matches!(error, tammad::StartError::Publish(_)), "{error}");
    std::fs::remove_dir(home.root.pid_path()).unwrap();

    let marked: Vec<_> = process_acts(&home)
        .into_iter()
        .filter(|e| e.payload["program"] == MARK)
        .collect();
    assert!(
        !marked.is_empty(),
        "no act recorded during the start was kept"
    );
    assert!(
        marked
            .iter()
            .any(|e| e.payload["coalesced"].as_u64() > Some(0)),
        "the folded count was lost when the store closed: {marked:?}"
    );
}
