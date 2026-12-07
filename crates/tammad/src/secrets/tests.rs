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
    // The saved value is fingerprinted (in memory / keychain only) for the commit guard.
    assert!(tamma_secrets::guard::content_has_secret(
        b"+TOKEN=store-marker-value-0001"
    ));
    assert!(f.mem.len() <= 1);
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
    let dir = f.dir.path().join("stuck-check");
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
    f.svc.sweep();
    assert!(!path.exists());
    assert!(!stuck().lock().unwrap().iter().any(|p| p == &path));
}
