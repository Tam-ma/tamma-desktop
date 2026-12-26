#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use tamma_providers::turns::ToolCallObserver;
use tamma_secrets::keychain::{KeychainProvider, MemoryKeychain};
use tamma_store::EventQuery;

#[derive(Debug, Default)]
struct FakeRunner {
    calls: Mutex<Vec<(String, Vec<String>, String)>>,
    fail: bool,
}

impl targets::Runner for FakeRunner {
    fn run(
        &self,
        _action: &'static str,
        program: &str,
        args: &[String],
        _cwd: Option<&Path>,
        stdin: &SecretValue,
    ) -> std::io::Result<(bool, String)> {
        self.calls
            .lock()
            .unwrap()
            .push((program.into(), args.to_vec(), stdin.expose().into()));
        Ok((
            !self.fail,
            if self.fail {
                "denied".into()
            } else {
                String::new()
            },
        ))
    }
}

struct Fx {
    dir: tempfile::TempDir,
    store: Store,
    svc: Arc<SecretRequests>,
    runner: Arc<FakeRunner>,
    mem: Arc<MemoryKeychain>,
}

fn fx_with(fail: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let mem = Arc::new(MemoryKeychain::default());
    let registry = Arc::new(
        SecretRegistry::new(vec![Arc::new(KeychainProvider::new(mem.clone(), "t"))]).unwrap(),
    );
    let runner = Arc::new(FakeRunner {
        fail,
        ..Default::default()
    });
    let svc = Arc::new(SecretRequests::new(
        dir.path().join("secrets/delivery"),
        store.clone(),
        registry,
        runner.clone(),
    ));
    Fx {
        dir,
        store,
        svc,
        runner,
        mem,
    }
}

fn fx() -> Fx {
    fx_with(false)
}

/// A stand-in agent process id per test agent name.
fn root(name: &str) -> u32 {
    1000 + name.bytes().map(u32::from).sum::<u32>()
}

fn agent(owner: &str) -> Caller {
    Caller {
        owner: format!("turn:{owner}@{}", root(owner)),
        agent_root: Some(root(owner)),
        turn_id: Some(owner.into()),
        project_id: Some("proj".into()),
        project_root: None,
        role: Some("implementer".into()),
    }
}

fn ask(extra: Value) -> RequestParams {
    let mut p = json!({"label": "Deploy token", "reason": "Needed to deploy.", "timeout_ms": 5000});
    p.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(p).unwrap()
}

async fn pending_id(svc: &SecretRequests) -> String {
    for _ in 0..200 {
        if let Some(id) = svc.list()["requests"][0]["request_id"].as_str() {
            return id.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("no card appeared");
}

fn answer(svc: &SecretRequests, id: &str, extra: Value) -> Result<Value> {
    let mut p = json!({"request_id": id});
    p.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    svc.answer(serde_json::from_value(p).unwrap())
}

fn all_events(store: &Store) -> String {
    let page = store
        .read_page(&EventQuery::after(tamma_core::Seq::ZERO))
        .unwrap();
    serde_json::to_string(&page).unwrap()
}

#[tokio::test]
async fn single_use_ref_flows_and_cannot_be_reused() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move { svc.request(agent("a"), ask(json!({}))).await });
    let id = pending_id(&f.svc).await;
    let card = f.svc.list();
    assert_eq!(card["requests"][0]["kind"], "deliver");
    answer(&f.svc, &id, json!({"value": "ref-marker-value-0001"})).unwrap();
    let out = task.await.unwrap().unwrap();
    assert!(!out.to_string().contains("ref-marker"));
    let r = out["secret_ref"].as_str().unwrap().to_owned();
    // Another agent cannot use it: not by owner, not from its own process tree.
    assert!(f.svc.consume_ref(&r, Spender::Owner("turn:b@1")).is_err());
    let mut stolen = json!({"credential": {"secret": {"secret_ref": r}}});
    assert!(f.svc.rewrite_refs(&mut stolen, root("b")).is_err());
    // Even the same turn id from another process tree is refused.
    assert!(f.svc.consume_ref(&r, Spender::Owner("turn:a@1")).is_err());
    // Only the credential's secret takes a ref: in a label or a username it is refused, and
    // the ref is not spent.
    for mut misplaced in [
        json!({"label": {"secret_ref": r}, "credential": {"secret": "x"}}),
        json!({"credential": {"secret": "x", "username": {"secret_ref": r}}}),
        json!({"credential": {"secret": {"secret_ref": r}}, "label": {"secret_ref": r}}),
        json!({"credential": {"secret": {"nested": {"secret_ref": r}}}}),
    ] {
        assert!(f.svc.rewrite_refs(&mut misplaced, root("a")).is_err());
        assert!(!misplaced.to_string().contains("ref-marker"));
    }
    let mut params = json!({"credential": {"secret": {"secret_ref": r}}});
    f.svc.rewrite_refs(&mut params, root("a")).unwrap();
    assert_eq!(params["credential"]["secret"], "ref-marker-value-0001");
    // Single use.
    let mut again = json!({"credential": {"secret": {"secret_ref": r}}});
    assert!(f.svc.rewrite_refs(&mut again, root("a")).is_err());
    assert!(f.svc.consume_ref(&r, Spender::Agent(root("a"))).is_err());
    assert!(f
        .svc
        .consume_ref("secret-ref:nothex", Spender::Agent(root("a")))
        .is_err());
    // A second answer is refused.
    assert!(answer(&f.svc, &id, json!({"value": "ref-marker-value-0002"})).is_err());
    let events = all_events(&f.store);
    assert!(events.contains("SECRET.REQUEST.OPENED"));
    assert!(events.contains("SECRET.REQUEST.CLOSED"));
    assert!(!events.contains("ref-marker"));
}

#[tokio::test]
async fn an_agent_cannot_see_another_agents_request() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(agent("a"), ask(json!({"client_request_id": "k1"})))
            .await
    });
    let id = pending_id(&f.svc).await;
    assert_eq!(
        f.svc.result(&id, &agent("b").owner).unwrap_err().code,
        ErrorCode::NotFound
    );
    // Knowing a's turn id is not enough from another agent process.
    assert_eq!(
        f.svc
            .result(&id, &format!("turn:a@{}", root("b")))
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert!(f.svc.release(&agent("b").owner, &id).is_err());
    // The same retry key from another agent opens its own card instead of joining this one.
    let svc = f.svc.clone();
    let other = tokio::spawn(async move {
        svc.request(
            agent("b"),
            ask(json!({"client_request_id": "k1", "timeout_ms": 1000})),
        )
        .await
    });
    let b = other.await.unwrap().unwrap();
    assert_eq!(b["status"], "timed_out");
    assert_ne!(b["request_id"], id.as_str());
    answer(&f.svc, &id, json!({"decline": true})).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["status"], "declined");
}

async fn deliver_file(f: &Fx, who: Caller, value: &str) -> PathBuf {
    let svc = f.svc.clone();
    let task =
        tokio::spawn(async move { svc.request(who, ask(json!({"delivery": "file"}))).await });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": value})).unwrap();
    let out = task.await.unwrap().unwrap();
    PathBuf::from(out["file"].as_str().unwrap())
}

async fn deleted_soon(path: &Path) -> bool {
    for _ in 0..200 {
        if std::fs::symlink_metadata(path).is_err() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    false
}

#[cfg(unix)]
#[tokio::test]
async fn file_is_owner_only_read_once_and_gone_right_after() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let f = fx();
    let path = deliver_file(&f, agent("t1"), "file-marker-value-0001").await;
    let meta = std::fs::metadata(&path).unwrap();
    assert!(meta.file_type().is_fifo(), "never written to disk");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let folder = path.parent().unwrap();
    assert_eq!(
        std::fs::metadata(folder).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        folder.file_name().unwrap().len(),
        32,
        "unguessable folder name"
    );
    // The parent cannot be listed, so the pipe can't be found by another process.
    let parent = folder.parent().unwrap();
    assert_eq!(
        std::fs::metadata(parent).unwrap().permissions().mode() & 0o777,
        0o300
    );
    // The one consuming command reads it ...
    let p = path.clone();
    let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(p))
        .await
        .unwrap();
    assert_eq!(read.unwrap(), "file-marker-value-0001");
    // ... and it is gone at once: a second command gets nothing.
    assert!(deleted_soon(&path).await);
    assert!(std::fs::read_to_string(&path).is_err());
    assert!(!all_events(&f.store).contains("file-marker"));
}

#[tokio::test]
async fn an_unread_file_is_deleted_when_its_one_command_finishes_even_if_it_failed() {
    let f = fx();
    let path = deliver_file(&f, agent("t1"), "file-marker-value-0002").await;
    // Unrelated tool calls, and another turn mentioning the path, leave it alone.
    f.svc.started("t1", "c0", &json!({"command": "ls"}));
    f.svc.completed("t1", "c0");
    let input = json!({"command": format!("gh secret set X < {}", path.display())});
    f.svc.started("t2", "c9", &input);
    f.svc.completed("t2", "c9");
    assert!(std::fs::symlink_metadata(&path).is_ok());
    // The consuming command failed before reading: still deleted the moment it finishes.
    f.svc.started("t1", "c1", &input);
    f.svc.completed("t1", "c1");
    assert!(deleted_soon(&path).await);
}

#[cfg(unix)]
#[tokio::test]
async fn without_a_turn_the_file_is_gone_right_after_its_one_read() {
    let f = fx();
    // An MCP caller with no live turn: no tool calls to watch, no release, no sweep.
    let mut who = agent("m1");
    who.turn_id = None;
    who.owner = format!("agent:attempt-1@{}", root("m1"));
    let path = deliver_file(&f, who, "no-turn-marker-value-03").await;
    let p = path.clone();
    let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(p))
        .await
        .unwrap();
    assert_eq!(read.unwrap(), "no-turn-marker-value-03");
    assert!(
        deleted_soon(&path).await,
        "deleted right after the one read"
    );
}

#[tokio::test]
async fn files_are_removed_at_turn_end_by_the_hour_limit_and_at_start() {
    let f = fx();
    let a = deliver_file(&f, agent("t1"), "sweep-marker-value-0001").await;
    let b = deliver_file(&f, agent("t2"), "sweep-marker-value-0001").await;
    f.svc.turn_finished("t1");
    assert!(deleted_soon(&a).await);
    assert!(std::fs::symlink_metadata(&b).is_ok());
    f.svc.age(MAX_LIFETIME);
    f.svc.sweep();
    assert!(deleted_soon(&b).await);
    // Anything left behind by a previous run is removed at start-up.
    let leftover = f.dir.path().join("secrets/delivery/leftover");
    std::fs::write(&leftover, "x").unwrap();
    let _again = SecretRequests::new(
        f.dir.path().join("secrets/delivery"),
        f.store.clone(),
        Arc::new(SecretRegistry::empty()),
        f.runner.clone(),
    );
    assert!(!leftover.exists());
}

#[tokio::test]
async fn refs_expire_after_an_hour() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move { svc.request(agent("a"), ask(json!({}))).await });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": "expiry-marker-value-01"})).unwrap();
    let r = task.await.unwrap().unwrap()["secret_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    f.svc.age(MAX_LIFETIME);
    assert!(f.svc.consume_ref(&r, Spender::Agent(root("a"))).is_err());
}

#[tokio::test]
async fn store_to_asks_saves_through_stdin_and_records_only_metadata() {
    let f = fx();
    // The agent holds a ref from an earlier request.
    let svc = f.svc.clone();
    let task = tokio::spawn(async move { svc.request(agent("a"), ask(json!({}))).await });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": "store-marker-value-0001"})).unwrap();
    let r = task.await.unwrap().unwrap()["secret_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let svc = f.svc.clone();
    let rr = r.clone();
    let task = tokio::spawn(async move {
        let p = serde_json::from_value(json!({
            "secret_ref": rr, "target": "github_secret", "name": "DEPLOY_TOKEN", "repo": "acme/app",
            "timeout_ms": 5000,
        }))
        .unwrap();
        svc.store_to(agent("a"), p).await
    });
    let id = pending_id(&f.svc).await;
    let card = f.svc.list();
    assert_eq!(card["requests"][0]["kind"], "approve_save");
    assert_eq!(
        card["requests"][0]["destination"]["action"],
        "secret.store.github_secret"
    );
    assert!(
        f.runner.calls.lock().unwrap().is_empty(),
        "nothing runs before approval"
    );
    // The ref was consumed by store_to.
    assert!(f.svc.consume_ref(&r, Spender::Agent(root("a"))).is_err());
    assert!(
        answer(&f.svc, &id, json!({})).is_err(),
        "needs an explicit approve"
    );
    answer(&f.svc, &id, json!({"approve": true})).unwrap();
    let out = task.await.unwrap().unwrap();
    assert_eq!(out["status"], "saved");
    assert_eq!(out["target"], "github_secret");
    let calls = f.runner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let (program, args, stdin) = &calls[0];
    assert_eq!(program, "gh");
    assert_eq!(
        args,
        &["secret", "set", "DEPLOY_TOKEN", "--repo", "acme/app"]
    );
    assert_eq!(stdin, "store-marker-value-0001");
    assert!(
        args.iter().all(|a| !a.contains("store-marker")),
        "never in argv"
    );
    let events = all_events(&f.store);
    assert!(events.contains("SECRET.STORE.COMPLETED"));
    assert!(events.contains("DEPLOY_TOKEN"));
    assert!(!events.contains("store-marker"));
    assert!(!out.to_string().contains("store-marker"));
    // The saved value is fingerprinted for the commit guard.
    assert!(tamma_secrets::guard::content_has_secret(
        b"+TOKEN=store-marker-value-0001"
    ));
    // The keychain holds only the small fixed key; the keyed entries sit in an owner-only file
    // under `<state>/secrets/`, useless without that key, and never hold the value.
    use tamma_secrets::keychain::{KeychainBackend, TAMMA_SERVICE};
    let key = f
        .mem
        .get(TAMMA_SERVICE, &format!("t:{FINGERPRINTS_KEY}"))
        .unwrap()
        .expect("the fingerprint key is in the keychain");
    assert!(key.expose().len() < 160);
    assert!(!key.expose().contains("entries"));
    assert_eq!(f.mem.len(), 1, "one fixed keychain entry");
    let file = f.dir.path().join("secrets").join(FINGERPRINTS_FILE);
    let entries = std::fs::read_to_string(&file).unwrap();
    assert!(!entries.contains("store-marker"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert!(mode == 0o600, "owner-only");
    }
    let restored = Fingerprints::from_parts(key.expose(), Some(&entries)).unwrap();
    assert!(restored.matches(b"+TOKEN=store-marker-value-0001"));
}

#[tokio::test]
async fn a_declined_or_failed_save_runs_nothing_or_reports_plainly() {
    let f = fx_with(true);
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(
            agent("a"),
            ask(json!({"target": "cloudflare_secret", "name": "API_KEY", "worker": "edge"})),
        )
        .await
    });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": "fail-marker-value-0001"})).unwrap();
    let out = task.await.unwrap().unwrap();
    assert_eq!(out["status"], "failed");
    let calls = f.runner.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, "wrangler");
    assert_eq!(calls[0].1, ["secret", "put", "API_KEY", "--name", "edge"]);
    let events = all_events(&f.store);
    assert!(events.contains("SECRET.STORE.FAILED"));
    assert!(!events.contains("fail-marker"));
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(
            agent("a"),
            ask(json!({"target": "keychain", "name": "X_KEY"})),
        )
        .await
    });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"decline": true})).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["status"], "declined");
    assert_eq!(f.runner.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn keychain_target_returns_a_reference_only() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(
            agent("a"),
            ask(json!({"target": "keychain", "name": "MY_KEY"})),
        )
        .await
    });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": "kc-marker-value-00001"})).unwrap();
    let out = task.await.unwrap().unwrap();
    assert_eq!(out["details"]["reference"]["provider"], "os_keychain");
    assert!(!out.to_string().contains("kc-marker"));
}

#[tokio::test]
async fn unanswered_requests_time_out_and_close_the_card() {
    let f = fx();
    let out = f
        .svc
        .request(agent("a"), ask(json!({"timeout_ms": 1000})))
        .await
        .unwrap();
    assert_eq!(out["status"], "timed_out");
    assert!(f.svc.list()["requests"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn ending_the_turn_cancels_its_cards() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move { svc.request(agent("t9"), ask(json!({}))).await });
    let _ = pending_id(&f.svc).await;
    f.svc.turn_finished("t9");
    assert_eq!(task.await.unwrap().unwrap()["status"], "cancelled");
}

/// Holds `gh` until released, so a test can act while a save is running.
#[derive(Debug)]
struct HeldRunner {
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    calls: Mutex<u32>,
}

impl targets::Runner for HeldRunner {
    fn run(
        &self,
        _action: &'static str,
        _program: &str,
        _args: &[String],
        _cwd: Option<&Path>,
        _stdin: &SecretValue,
    ) -> std::io::Result<(bool, String)> {
        *self.calls.lock().unwrap() += 1;
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = self
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        Ok((true, String::new()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_card_is_saved_once_and_a_cancel_never_races_the_save() {
    let dir = tempfile::tempdir().unwrap();
    let state = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&state, Default::default()).unwrap();
    let registry = Arc::new(
        SecretRegistry::new(vec![Arc::new(KeychainProvider::new(
            Arc::new(MemoryKeychain::default()),
            "t",
        ))])
        .unwrap(),
    );
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let runner = Arc::new(HeldRunner {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
        calls: Mutex::new(0),
    });
    let svc = Arc::new(SecretRequests::new(
        dir.path().join("secrets/delivery"),
        store.clone(),
        registry,
        runner.clone(),
    ));
    let s = svc.clone();
    let task = tokio::spawn(async move {
        s.request(
            agent("race"),
            ask(json!({"target": "github_secret", "name": "RACE_TOKEN", "repo": "acme/app"})),
        )
        .await
    });
    let id = pending_id(&svc).await;

    // An unusable answer (nothing typed) leaves the card open for a real one.
    assert!(answer(&svc, &id, json!({})).is_err());
    assert_eq!(pending_id(&svc).await, id, "the card is still there");

    let (s, rid) = (svc.clone(), id.clone());
    let first =
        std::thread::spawn(move || answer(&s, &rid, json!({"value": "race-marker-value-0001"})));
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the save started");
    // While the save runs: a second answer is refused, and the turn ending does not close it.
    assert!(
        answer(&svc, &id, json!({"value": "race-marker-value-0002"})).is_err(),
        "a second answer must never save again"
    );
    assert!(answer(&svc, &id, json!({"decline": true})).is_err());
    svc.turn_finished("race");
    assert!(
        !all_events(&store).contains("cancelled"),
        "no cancel is announced while the save runs"
    );
    release_tx.send(()).unwrap();
    let out = first.join().unwrap().unwrap();
    assert_eq!(out["status"], "saved");
    assert_eq!(*runner.calls.lock().unwrap(), 1, "saved exactly once");
    // The agent hears the save's real outcome.
    assert_eq!(task.await.unwrap().unwrap()["status"], "saved");
    let events = all_events(&store);
    assert_eq!(events.matches("SECRET.STORE.COMPLETED").count(), 1);
    assert!(!events.contains("cancelled"));
    assert!(!events.contains("race-marker"));
}

#[tokio::test]
async fn an_answer_to_a_card_cancelled_meanwhile_is_dropped() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move { svc.request(agent("gone"), ask(json!({}))).await });
    let id = pending_id(&f.svc).await;
    f.svc.turn_finished("gone");
    assert_eq!(task.await.unwrap().unwrap()["status"], "cancelled");
    assert!(answer(&f.svc, &id, json!({"value": "gone-marker-value-0001"})).is_err());
}

#[tokio::test]
async fn a_decline_settles_the_card_at_once() {
    let f = fx();
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(
            agent("dec"),
            ask(json!({"target": "github_secret", "name": "DEC_TOKEN", "repo": "acme/app"})),
        )
        .await
    });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"decline": true})).unwrap();
    assert!(answer(&f.svc, &id, json!({"value": "dec-marker-value-0001"})).is_err());
    assert!(answer(&f.svc, &id, json!({"decline": true})).is_err());
    assert_eq!(task.await.unwrap().unwrap()["status"], "declined");
    assert!(f.runner.calls.lock().unwrap().is_empty());
    assert_eq!(all_events(&f.store).matches("declined").count(), 1);
}

#[test]
fn an_older_builds_fingerprints_move_to_the_file_without_ever_being_lost() {
    use tamma_secrets::keychain::{KeychainBackend, TAMMA_SERVICE};
    let dir = tempfile::tempdir().unwrap();
    let state = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&state, Default::default()).unwrap();
    let mem = Arc::new(MemoryKeychain::default());
    let account = format!("t:{FINGERPRINTS_KEY}");
    let mut legacy = Fingerprints::new();
    legacy.add("legacy-fp-marker-value-77");
    mem.insert(
        TAMMA_SERVICE,
        &account,
        &serde_json::to_string(&legacy).unwrap(),
    );
    let open = || {
        let registry = Arc::new(
            SecretRegistry::new(vec![Arc::new(KeychainProvider::new(mem.clone(), "t"))]).unwrap(),
        );
        SecretRequests::new(
            dir.path().join("secrets/delivery"),
            store.clone(),
            registry,
            Arc::new(FakeRunner::default()),
        )
    };
    let keychain = || mem.get(TAMMA_SERVICE, &account).unwrap().unwrap();
    // The file can't be written: the keychain keeps the old list untouched.
    let file = dir.path().join("secrets").join(FINGERPRINTS_FILE);
    std::fs::create_dir_all(file.join("blocked")).unwrap();
    drop(open());
    assert!(keychain().expose().contains("entries"), "nothing was lost");
    // Once it can, the list moves to the file and the keychain keeps only the key.
    std::fs::remove_dir_all(&file).unwrap();
    drop(open());
    let key = keychain();
    assert!(!key.expose().contains("entries"));
    let entries = std::fs::read_to_string(&file).unwrap();
    let back = Fingerprints::from_parts(key.expose(), Some(&entries)).unwrap();
    assert!(back.matches(b"x legacy-fp-marker-value-77 y"));
}

#[test]
fn every_store_target_is_an_always_ask_action() {
    let catalog = &tamma_workflows::governance::shipped_catalog().descriptors;
    for t in [
        Target::GithubSecret,
        Target::GithubEnvSecret,
        Target::CloudflareSecret,
        Target::Keychain,
        Target::File,
    ] {
        let d = catalog
            .iter()
            .find(|d| d.key == t.action_key())
            .unwrap_or_else(|| panic!("{} missing", t.action_key()));
        assert_eq!(
            d.shipped_min_autonomy,
            tamma_workflows::governance::ALWAYS_HUMAN,
            "{}",
            d.key
        );
    }
    for k in [
        "secret.request",
        targets::GITIGNORE_ADD_KEY,
        "fs.read.secrets",
    ] {
        let d = catalog.iter().find(|d| d.key == k).unwrap();
        assert_eq!(
            d.shipped_min_autonomy,
            tamma_workflows::governance::ALWAYS_HUMAN,
            "{k}"
        );
    }
}

#[tokio::test]
async fn nothing_secret_reaches_the_logs() {
    use std::io::Write as _;
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let f = fx_with(true);
    let svc = f.svc.clone();
    let task = tokio::spawn(async move {
        svc.request(
            agent("a"),
            ask(json!({"target": "github_secret", "name": "T_KEY", "org": "acme"})),
        )
        .await
    });
    let id = pending_id(&f.svc).await;
    answer(&f.svc, &id, json!({"value": "log-marker-value-00001"})).unwrap();
    let _ = task.await.unwrap();
    let _ = buf.clone().flush();
    let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.contains("log-marker"));
}

#[test]
fn the_consuming_call_is_found_for_windows_style_paths() {
    // Windows paths carry backslashes; serialized JSON escapes each one, so the old
    // `input.to_string().contains(path)` never matched and the file was never deleted.
    let path = Path::new(r"C:\work\tamma\secrets\delivery\ab12\cd34");
    let input = json!({"command": r"gh secret set X < C:\work\tamma\secrets\delivery\ab12\cd34"});
    assert!(
        input.to_string().contains(r"\\"),
        "JSON escapes the separators"
    );
    assert!(input_mentions_path(&input, path));
    // Forward slashes for the same file match too.
    let slashed = json!({"command": "type C:/work/tamma/secrets/delivery/ab12/cd34"});
    assert!(input_mentions_path(&slashed, path));
    // Nested arguments are searched as decoded strings.
    let nested = json!({"args": ["--from-file", r"C:\work\tamma\secrets\delivery\ab12\cd34"]});
    assert!(input_mentions_path(&nested, path));
    assert!(!input_mentions_path(
        &json!({"command": "dir C:\\work"}),
        path
    ));
}

#[test]
fn a_failed_delete_is_retried_by_the_sweep() {
    let f = fx();
    let dir = f.dir.path().join("secrets/delivery/stuck-check");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("value");
    // Something that can't be deleted as a file right now: a non-empty directory at the path.
    std::fs::create_dir_all(path.join("x")).unwrap();
    remove(&path);
    assert!(
        stuck().lock().unwrap().iter().any(|p| p == &path),
        "recorded for retry"
    );
    // Once it can be deleted, the next sweep finishes the job.
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::write(&path, "x").unwrap();
    // Another service's sweep leaves it alone: it is not in that service's folder.
    fx().svc.sweep();
    assert!(path.exists(), "another service's sweep took it");
    assert!(stuck().lock().unwrap().iter().any(|p| p == &path));
    // This service's own sweep retries it, before it returns.
    f.svc.sweep();
    assert!(!path.exists(), "this service's sweep did not retry it");
    assert!(!stuck().lock().unwrap().iter().any(|p| p == &path));
}

/// Runs `give_up` against a delivery pipe while a command is already blocked opening it, and
/// returns what that command read. The read runs on its own thread with a deadline, so a reader
/// left waiting fails the test instead of hanging it. A reader that arrives only after the pipe
/// is gone (a slow thread) proves nothing, so that round is run again.
#[cfg(unix)]
fn read_while_given_up(give_up: impl Fn(&Path)) -> String {
    for _ in 0..20 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pipe");
        fifo::create(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(std::fs::read_to_string(p));
        });
        // Let the reader reach its blocking open first.
        std::thread::sleep(Duration::from_millis(200));
        give_up(&path);
        let read = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a command already waiting on the pipe was left blocked");
        assert!(
            std::fs::symlink_metadata(&path).is_err(),
            "the pipe is gone afterwards"
        );
        match read {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            other => return other.unwrap(),
        }
    }
    panic!("the reader never reached the pipe before it was removed");
}

#[cfg(unix)]
#[test]
fn a_waiting_command_gets_end_of_file_when_the_writer_gives_up() {
    // The writer's time is up before it ever opened the pipe: the command that is already
    // waiting gets end-of-file and nothing else, never the value and never a hang.
    let read = read_while_given_up(|path| {
        fifo::serve(
            path.to_path_buf(),
            SecretValue::new("given-up-marker-value-04").unwrap(),
            Instant::now(),
        );
    });
    assert_eq!(read, "");
}

#[cfg(unix)]
#[test]
fn a_waiting_command_gets_end_of_file_when_the_delivery_is_withdrawn() {
    // Release, turn end, the consuming call finishing and the sweep all delete through
    // `remove`: a command already waiting on the pipe must be let go, with nothing to read.
    let read = read_while_given_up(|path| {
        remove(path);
    });
    assert_eq!(read, "");
}

#[cfg(unix)]
#[test]
fn a_withdrawn_delivery_is_never_written_even_to_a_reader_that_opened_meanwhile() {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    // The writer is waiting for a reader. The delivery is withdrawn, and while it is being
    // deleted the pipe has a reader (as `remove` holds one): the writer may open it then, but
    // must close it without writing the value.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    fifo::serve(
        path.clone(),
        SecretValue::new("withdrawn-marker-value-05").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    fifo::withdraw(&path);
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .unwrap();
    // The writer opens it within its 20 ms poll, then deletes the name.
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::symlink_metadata(&path).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the writer never opened the pipe"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Give a writer that would write the time to do it, then look.
    std::thread::sleep(Duration::from_millis(300));
    let mut got = Vec::new();
    match reader.read_to_end(&mut got) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(e) => panic!("{e}"),
    }
    assert!(got.is_empty(), "a withdrawn delivery was written");
}

/// Opens the one reader of `path` without waiting for a writer, with blocking reads from then
/// on. Read it only once a writer has it open: a pipe no writer has opened yet reads as ended.
#[cfg(unix)]
fn reader_present(path: &Path) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt as _;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap();
    rustix::fs::fcntl_setfl(&f, rustix::fs::OFlags::empty()).unwrap();
    f
}

/// Reads `f` to end-of-file on its own thread; the receiver yields what it read.
#[cfg(unix)]
fn read_in_thread(mut f: std::fs::File) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    use std::io::Read as _;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = tx.send(f.read_to_string(&mut out).map(|_| out));
    });
    rx
}

/// A command blocked opening `path` (a pipe) on its own thread; the receiver yields its read.
#[cfg(unix)]
fn reader_waiting(path: &Path) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(std::fs::read_to_string(p));
    });
    rx
}

#[cfg(unix)]
#[test]
fn a_delivery_withdrawn_before_its_writer_commits_is_never_written() {
    // The writer has opened the pipe for its reader; the delivery is withdrawn (through
    // `remove`, as release and turn end do) before the writer commits.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    let reader = reader_present(&path);
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.clone();
    fifo::hooks::before_commit(
        &path,
        Box::new(move || {
            let _ = tx.send(remove(&p));
        }),
    );
    fifo::serve(
        path.clone(),
        SecretValue::new("withdrawn-first-marker-06").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Removal::Withdrawn
    );
    // The writer has the pipe open now (the hook ran): read it.
    let read = read_in_thread(reader);
    let got = read.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(got, "", "a withdrawn delivery was written");
    assert!(std::fs::symlink_metadata(&path).is_err());
}

#[cfg(unix)]
#[test]
fn a_delivery_withdrawn_after_its_writer_committed_is_reported_already_delivered() {
    // Once committed to the reader that opened it, the value is written; the withdrawal says so
    // instead of claiming it was revoked.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    let reader = reader_present(&path);
    let (tx, rx) = std::sync::mpsc::channel();
    let p = path.clone();
    fifo::hooks::after_commit(
        &path,
        Box::new(move || {
            let _ = tx.send(remove(&p));
        }),
    );
    fifo::serve(
        path.clone(),
        SecretValue::new("committed-marker-07").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        Removal::AlreadyDelivered
    );
    // The writer has the pipe open now (the hook ran): read it.
    let read = read_in_thread(reader);
    let got = read.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
    assert_eq!(got, "committed-marker-07");
}

#[cfg(unix)]
#[test]
fn the_start_up_sweep_lets_a_command_waiting_on_a_left_pipe_go() {
    // A pipe left by an earlier run, with a command still blocked opening it.
    let f = fx();
    let files_dir = f.dir.path().join("secrets/delivery");
    for _ in 0..20 {
        let left = files_dir.join("leftdir");
        std::fs::create_dir_all(&left).unwrap();
        let path = left.join("p");
        fifo::create(&path).unwrap();
        let read = reader_waiting(&path);
        // Let the command reach its blocking open first.
        std::thread::sleep(Duration::from_millis(200));
        let _restarted = restart(&f);
        let got = read
            .recv_timeout(Duration::from_secs(10))
            .expect("a command waiting on a left pipe was left blocked");
        assert!(!left.exists(), "the left folder is cleared");
        match got {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            other => return assert_eq!(other.unwrap(), ""),
        }
    }
    panic!("the reader never reached the pipe before the sweep");
}

/// Lets a command waiting on `pipe` go the way the daemon does: both ends held, then closed a
/// moment later. Opening the write end and closing it at once is not enough on macOS: a reader
/// still on its way out of `open` or into `read` can lose that end-of-file and wait forever.
#[cfg(unix)]
fn let_go(pipe: &Path) {
    fifo::release_later(fifo::hold_open(pipe).expect("a pipe"));
}

/// A reader of `path` opened without waiting for a writer, left non-blocking: reading it says
/// whether a write end is still open (`WouldBlock`) or not (end-of-file).
#[cfg(unix)]
fn reader_probe(path: &Path) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap()
}

/// Reads what `probe` has now: `None` while a write end is open and nothing is waiting.
#[cfg(unix)]
fn read_now(probe: &mut std::fs::File) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut buf = [0u8; 256];
    match probe.read(&mut buf) {
        Ok(n) => Some(buf[..n].to_vec()),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(e) => panic!("{e}"),
    }
}

/// Waits (at most 10 s) for `probe` to read end-of-file.
#[cfg(unix)]
fn ends_soon(probe: &mut std::fs::File) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match read_now(probe) {
            Some(b) if b.is_empty() => return,
            Some(b) => panic!("unexpected bytes after the end: {}", b.len()),
            None => {
                assert!(Instant::now() < deadline, "the write end was never closed");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_withdrawal_keeps_the_write_end_open_a_moment_after_the_delete() {
    // A waiting command must be settled in `read` before the last write end closes, so the
    // hold outlives the delete by `LINGER`, then ends. Only a close inside `LINGER` is a
    // failure; a thread that ran late proves nothing either way.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    let mut probe = reader_probe(&path);
    let start = Instant::now();
    assert_eq!(remove(&path), Removal::Withdrawn);
    let now = read_now(&mut probe);
    if start.elapsed() < fifo::LINGER {
        assert_eq!(now, None, "the write end closed with the delete");
    }
    ends_soon(&mut probe);
}

#[cfg(unix)]
#[test]
fn the_start_up_sweep_keeps_the_write_end_open_a_moment() {
    let f = fx();
    let left = f.dir.path().join("secrets/delivery/leftdir");
    std::fs::create_dir_all(&left).unwrap();
    let path = left.join("p");
    fifo::create(&path).unwrap();
    let mut probe = reader_probe(&path);
    let start = Instant::now();
    let _restarted = restart(&f);
    let now = read_now(&mut probe);
    if start.elapsed() < fifo::LINGER {
        assert_eq!(now, None, "the write end closed with the sweep");
    }
    assert!(!left.exists());
    ends_soon(&mut probe);
}

#[cfg(unix)]
#[test]
fn a_delivered_value_ends_only_once_read_and_a_moment_after() {
    // The writer keeps its end until the reader has taken every byte (so it is out of `open`),
    // then `LINGER` more, so its close never races the reader's next `read`. A reader that
    // takes its time still gets the value and then end-of-file.
    //
    // Only a close inside `LINGER` of the read that took the last byte is a failure. The writer
    // sees the value taken during that read at the earliest, so the bound is taken before the
    // read starts: a bound taken after it returns moves later whenever this thread is
    // descheduled in between, and an on-time close can then land inside it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    let mut probe = reader_probe(&path);
    fifo::serve(
        path.clone(),
        SecretValue::new("lingering-marker-09").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    // A slow reader: the value has long been written when it starts reading.
    std::thread::sleep(fifo::LINGER * 3);
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut last_read_started = Instant::now();
    while got.len() < "lingering-marker-09".len() {
        last_read_started = Instant::now();
        match read_now(&mut probe) {
            Some(b) => {
                assert!(!b.is_empty(), "ended before the value was read");
                got.extend(b);
            }
            None => {
                assert!(Instant::now() < deadline, "the value never came");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    assert_eq!(got, b"lingering-marker-09");
    // Past the writer's check that the value was taken, still inside `LINGER`.
    std::thread::sleep(fifo::LINGER / 2);
    let now = read_now(&mut probe);
    // Measured after the check read returns, so the check ran no later than this.
    if last_read_started.elapsed() < fifo::LINGER {
        assert_eq!(now, None, "the writer closed before the value was read");
    }
    ends_soon(&mut probe);
}

#[cfg(unix)]
#[test]
fn a_writer_that_cannot_watch_its_pipe_keeps_its_end_longer() {
    // The pipe's name is swapped for another pipe right after the writer opened it, so the
    // read end it opens to watch is not its own pipe. It still writes the value to the reader
    // that opened it, then keeps its end `UNWATCHED_HOLD`, well past `LINGER`.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    let mut probe = reader_probe(&path);
    let other = dir.path().join("other");
    fifo::create(&other).unwrap();
    let (p, o) = (path.clone(), other.clone());
    fifo::hooks::before_commit(&path, Box::new(move || std::fs::rename(&o, &p).unwrap()));
    fifo::serve(
        path.clone(),
        SecretValue::new("unwatched-marker-10").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    // Once the hook has swapped the name, the writer has its end open: reads no longer end.
    let deadline = Instant::now() + Duration::from_secs(10);
    while other.exists() {
        assert!(
            Instant::now() < deadline,
            "the writer never opened the pipe"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while got.len() < "unwatched-marker-10".len() {
        match read_now(&mut probe) {
            Some(b) => {
                assert!(!b.is_empty(), "ended before the value was read");
                got.extend(b);
            }
            None => {
                assert!(Instant::now() < deadline, "the value never came");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let read_at = Instant::now();
    assert_eq!(got, b"unwatched-marker-10");
    // Well past `LINGER`, still inside `UNWATCHED_HOLD`.
    std::thread::sleep(fifo::LINGER * 3);
    let now = read_now(&mut probe);
    if read_at.elapsed() < fifo::UNWATCHED_HOLD {
        assert_eq!(now, None, "closed after LINGER without a watch");
    }
    ends_soon(&mut probe);
}

/// A second service on the same delivery folder, as after a restart (runs the start-up sweep).
#[cfg(unix)]
fn restart(f: &Fx) -> SecretRequests {
    let registry = Arc::new(
        SecretRegistry::new(vec![Arc::new(KeychainProvider::new(f.mem.clone(), "t"))]).unwrap(),
    );
    SecretRequests::new(
        f.dir.path().join("secrets/delivery"),
        f.store.clone(),
        registry,
        f.runner.clone(),
    )
}

#[cfg(unix)]
#[test]
fn only_a_real_pipe_is_held_never_a_file_or_a_link() {
    let dir = tempfile::tempdir().unwrap();
    // A regular file: not opened (its content is untouched either way, but it is not held).
    let file = dir.path().join("file");
    std::fs::write(&file, "x").unwrap();
    assert!(fifo::hold_open(&file).is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
    // A link to a pipe a command is waiting on: not followed, so that command stays waiting.
    let target = dir.path().join("target");
    fifo::create(&target).unwrap();
    let read = reader_waiting(&target);
    std::thread::sleep(Duration::from_millis(200));
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(fifo::hold_open(&link).is_none());
    assert!(
        read.recv_timeout(Duration::from_millis(300)).is_err(),
        "the link was followed"
    );
    // Release that command ourselves.
    let_go(&target);
    assert_eq!(
        read.recv_timeout(Duration::from_secs(10)).unwrap().unwrap(),
        ""
    );
}

#[cfg(unix)]
#[test]
fn the_start_up_sweep_never_follows_links() {
    let f = fx();
    let files_dir = f.dir.path().join("secrets/delivery");
    std::fs::create_dir_all(&files_dir).unwrap();
    // Outside the delivery folder: a folder with a file and a pipe a command is waiting on,
    // and another such pipe on its own.
    let outside = tempfile::tempdir().unwrap();
    let kept = outside.path().join("kept");
    std::fs::create_dir(&kept).unwrap();
    std::fs::write(kept.join("file"), "x").unwrap();
    let in_kept = kept.join("pipe");
    fifo::create(&in_kept).unwrap();
    let lone = outside.path().join("lone");
    fifo::create(&lone).unwrap();
    let reads = [reader_waiting(&in_kept), reader_waiting(&lone)];
    std::thread::sleep(Duration::from_millis(200));
    // Inside: a link to that folder, and a left folder holding a link to the lone pipe.
    std::os::unix::fs::symlink(&kept, files_dir.join("linkdir")).unwrap();
    let left = files_dir.join("leftdir");
    std::fs::create_dir(&left).unwrap();
    std::os::unix::fs::symlink(&lone, left.join("p")).unwrap();
    let _restarted = restart(&f);
    assert!(!left.exists());
    assert!(std::fs::symlink_metadata(files_dir.join("linkdir")).is_err());
    assert_eq!(std::fs::read_to_string(kept.join("file")).unwrap(), "x");
    assert!(in_kept.exists() && lone.exists());
    for read in &reads {
        assert!(
            read.recv_timeout(Duration::from_millis(300)).is_err(),
            "a link was followed to a pipe outside"
        );
    }
    for (pipe, read) in [in_kept, lone].iter().zip(&reads) {
        let_go(pipe);
        assert_eq!(
            read.recv_timeout(Duration::from_secs(10)).unwrap().unwrap(),
            ""
        );
    }
}

#[cfg(unix)]
#[test]
fn open_errors_that_can_pass_are_retried_and_others_end_the_delivery() {
    use rustix::io::Errno;
    for e in [
        Errno::NXIO,
        Errno::INTR,
        Errno::AGAIN,
        Errno::MFILE,
        Errno::NFILE,
        Errno::NOMEM,
    ] {
        assert!(fifo::is_transient(e), "{e:?}");
    }
    for e in [Errno::ACCESS, Errno::NOENT, Errno::LOOP, Errno::ISDIR] {
        assert!(!fifo::is_transient(e), "{e:?}");
    }
    // A writer that can't open its pipe for good removes it at once, not at its deadline.
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pipe");
    fifo::create(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    fifo::serve(
        path.clone(),
        SecretValue::new("unopenable-marker-08").unwrap(),
        Instant::now() + Duration::from_secs(60),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::symlink_metadata(&path).is_ok() {
        assert!(Instant::now() < deadline, "the writer kept retrying");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn after_a_failed_delete_the_next_sweep_lets_a_waiting_command_go() {
    // Known limit: when a delete fails, the hold ends while the pipe still exists. A command
    // that opens it then waits until the next sweep retries the delete, which lets it go.
    use std::os::unix::fs::PermissionsExt as _;
    let f = fx();
    for _ in 0..20 {
        let folder = f
            .dir
            .path()
            .join(format!("secrets/delivery/undeletable-{}", random_hex()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("pipe");
        fifo::create(&path).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let _ = remove(&path);
        assert!(path.exists(), "the delete failed");
        let read = reader_waiting(&path);
        std::thread::sleep(Duration::from_millis(200));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        f.svc.sweep();
        let got = read
            .recv_timeout(Duration::from_secs(10))
            .expect("the sweep left the waiting command blocked");
        assert!(
            !path.exists(),
            "this service's sweep did not retry the delete"
        );
        match got {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            other => return assert_eq!(other.unwrap(), ""),
        }
    }
    panic!("the reader never reached the pipe before the sweep");
}

#[cfg(unix)]
#[test]
#[allow(unsafe_code)]
fn the_pipe_is_owner_only_under_any_umask() {
    use std::os::unix::fs::PermissionsExt as _;
    const PROBE: &str = "TAMMA_SECRETS_UMASK_PROBE";
    const DIR: &str = "TAMMA_SECRETS_UMASK_DIR";
    // In a child process of its own: the umask is process-wide.
    if let (Ok(mask), Some(dir)) = (std::env::var(PROBE), std::env::var_os(DIR)) {
        let mask = libc::mode_t::from_str_radix(&mask, 8).unwrap();
        /// Puts the umask back when the test ends, by return or by panic. A coverage build
        /// writes this process's profile as it exits, after the test: under `777` that file
        /// is created with no permissions, and `llvm-profdata` cannot open it (it crashes,
        /// and the whole coverage merge with it).
        struct RestoreUmask(libc::mode_t);
        impl Drop for RestoreUmask {
            fn drop(&mut self) {
                // SAFETY: only this single-test child process changes its umask.
                unsafe { libc::umask(self.0) };
            }
        }
        // SAFETY: as above.
        let _restore = RestoreUmask(unsafe { libc::umask(mask) });
        let path = Path::new(&dir).join("pipe");
        fifo::create(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "umask {mask:o}");
        return;
    }
    for mask in ["077", "777"] {
        let dir = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "secrets::tests::the_pipe_is_owner_only_under_any_umask",
                "--exact",
                "--test-threads=1",
            ])
            .env(PROBE, mask)
            .env(DIR, dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "umask {mask}: {stdout}");
        assert!(stdout.contains("1 passed"), "umask {mask}: {stdout}");
    }
}

/// A card is for the person: without a limit the agent named, it waits for them.
#[tokio::test]
async fn a_card_waits_however_long_the_person_takes() {
    let f = fx();
    let svc = f.svc.clone();
    let p = serde_json::from_value(json!({"label": "Deploy token", "reason": "To deploy."}));
    let task = tokio::spawn(async move { svc.request(agent("a"), p.unwrap()).await });
    let id = pending_id(&f.svc).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3 * 24 * 60 * 60)).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!task.is_finished());
    assert_eq!(pending_id(&f.svc).await, id);
    answer(&f.svc, &id, json!({"value": "a-late-value-0001"})).unwrap();
    assert_eq!(task.await.unwrap().unwrap()["status"], "saved");
}
