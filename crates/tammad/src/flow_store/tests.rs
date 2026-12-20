//! The flow check against a server in this test; the live store is never asked.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::*;

const ONE: &str = "sample.one";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[derive(Clone)]
struct Reply {
    status: u16,
    etag: Option<&'static str>,
    body: Vec<u8>,
}

/// A web server of fixed files that keeps every request it got.
struct Server {
    address: String,
    files: Arc<Mutex<BTreeMap<String, Reply>>>,
    requests: Arc<Mutex<Vec<String>>>,
    /// A file to damage as the next request comes.
    damage: Arc<Mutex<Option<PathBuf>>>,
}

impl Server {
    fn start() -> Server {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server {
            address: format!("http://{}/production/", listener.local_addr().unwrap()),
            files: Arc::default(),
            requests: Arc::default(),
            damage: Arc::default(),
        };
        let (files, requests) = (server.files.clone(), server.requests.clone());
        let damage = server.damage.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }
                if let Some(file) = lock(&damage).take() {
                    std::fs::write(file, b"{").unwrap();
                }
                let head = String::from_utf8(head).unwrap();
                let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
                let mut reply = lock(&files).get(&path).cloned().unwrap_or(Reply {
                    status: 404,
                    etag: None,
                    body: Vec::new(),
                });
                let same = reply.etag.is_some_and(|e| {
                    head.to_lowercase()
                        .contains(&format!("if-none-match: {e}\r\n"))
                });
                if same {
                    (reply.status, reply.body) = (304, Vec::new());
                }
                lock(&requests).push(head);
                let etag = reply
                    .etag
                    .map(|e| format!("ETag: {e}\r\n"))
                    .unwrap_or_default();
                let answer = format!(
                    "HTTP/1.1 {} X\r\n{etag}Location: /production/elsewhere\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    reply.status,
                    reply.body.len()
                );
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.write_all(&reply.body);
            }
        });
        server
    }

    fn put(&self, path: &str, status: u16, etag: Option<&'static str>, body: &[u8]) {
        let body = body.to_vec();
        let reply = Reply { status, etag, body };
        lock(&self.files).insert(format!("/production/{path}"), reply);
    }

    /// The paths asked for since the last call.
    fn asked(&self) -> Vec<String> {
        let heads = std::mem::take(&mut *lock(&self.requests));
        let path = |head: &String| head.split(' ').nth(1).unwrap().to_owned();
        heads.iter().map(path).collect()
    }
}

struct Publisher {
    key: SigningKey,
}

impl Publisher {
    fn new() -> Publisher {
        let seed = Sha256::digest(uuid::Uuid::new_v4().as_bytes());
        Publisher {
            key: SigningKey::from_bytes(&seed.into()),
        }
    }

    fn config(&self, address: &str) -> FlowStoreConfig {
        FlowStoreConfig {
            address: address.to_owned(),
            keys: vec![TrustedKey {
                key_id: "test-a".into(),
                public_key: self.key.verifying_key().to_bytes(),
            }],
        }
    }

    /// An index of `versions` of one flow, the last one active, with their files.
    fn publish(&self, seq: u64, versions: &[&str]) -> (Vec<u8>, BTreeMap<String, Vec<u8>>) {
        let mut files = BTreeMap::new();
        let mut listed = json!({});
        for version in versions {
            let doc = json!({
                "id": ONE, "version": version, "requires": {"engine": ">=1"},
                "title": "Sample", "description": "A made-up flow for a test.",
                "triggers": {"person-request": {}},
                "stages": [{"kind": "action", "stage_id": "report", "action": "repos.report", "params": {}}],
            });
            let bytes = serde_json::to_vec(&doc).unwrap();
            let path = format!("flows/{ONE}/{version}.json");
            listed[*version] = json!({"path": path, "sha256": sha(&bytes), "size": bytes.len(),
                                      "requires": {"engine": ">=1"}});
            files.insert(path, bytes);
        }
        let payload = json!({"schema": "tamma.flow-index.v1", "target": "desktop",
            "channel": "production", "seq": seq, "commit": "0",
            "flows": {ONE: {"source": "shared", "active": versions.last(), "versions": listed}}});
        let payload = serde_json::to_vec(&payload).unwrap();
        let covered = [b"tamma-flow-index.v1\n".as_slice(), &payload].concat();
        let sig = URL_SAFE_NO_PAD.encode(self.key.sign(&covered).to_bytes());
        let index = json!({"schema": "tamma.signed-flow-index.v1",
            "payload": URL_SAFE_NO_PAD.encode(&payload),
            "signatures": [{"key_id": "test-a", "sig": sig}]});
        (serde_json::to_vec(&index).unwrap(), files)
    }
}

fn workflows(dir: &std::path::Path) -> Arc<Workflows> {
    let root = tamma_core::StateRoot::open(&dir.join("state")).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let config = tamma_workflows::WorkflowsConfig::for_state_root(
        &root,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    Arc::new(Workflows::open(config, tamma_workflows::store_sink(store)).unwrap())
}

fn running(wf: &Workflows) -> Vec<String> {
    let flows = wf.shared_flows();
    flows.flows.iter().map(|f| f.version.to_string()).collect()
}

fn header_names(head: &str) -> Vec<String> {
    let lines = head.lines().skip(1).take_while(|l| !l.is_empty());
    let mut names: Vec<String> = lines
        .map(|l| l.split(':').next().unwrap().to_lowercase())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_sends_only_what_it_must_and_an_unchanged_index_costs_one_request() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, Some("\"e1\""), &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let wf = workflows(dir.path());
    let config = p.config(&server.address);
    let open = || Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = open().await.unwrap();
    assert!(
        lock(&server.requests).is_empty(),
        "opening asks for nothing"
    );
    assert!(wf.shared_flows().no_index);
    assert!(flows.check().await);
    assert_eq!(running(&wf), ["1.0.0"]);

    let agent = format!("user-agent: tamma desktop/{}", env!("CARGO_PKG_VERSION"));
    let heads = lock(&server.requests).clone();
    assert_eq!(heads.len(), 2);
    for head in &heads {
        assert!(head.starts_with("GET /production/"), "{head}");
        assert_eq!(header_names(head), ["accept", "host", "user-agent"]);
        assert!(head.to_lowercase().contains(&agent), "{head}");
        assert!(head.contains("accept: */*\r\n"), "{head}");
    }
    server.asked();

    // A new daemon, the same index: one conditional request, and the saved flows before it.
    wf.set_shared_flows(Default::default());
    let flows = open().await.unwrap();
    assert_eq!(running(&wf), ["1.0.0"]);
    assert!(flows.check().await);
    let heads = lock(&server.requests).clone();
    assert_eq!(heads.len(), 1);
    assert_eq!(
        header_names(&heads[0]),
        ["accept", "host", "if-none-match", "user-agent"]
    );
    server.asked();

    // With no usable saved index there is no condition, also when it is damaged meanwhile.
    let saved = std::fs::read_dir(dir.path().join("flows")).unwrap().next();
    let saved = saved.unwrap().unwrap().path().join("index.json");
    std::fs::write(&saved, b"{").unwrap();
    assert!(flows.check().await);
    let last = lock(&server.requests).last().cloned().unwrap();
    assert!(!last.to_lowercase().contains("if-none-match"), "{last}");
    assert_eq!(running(&wf), ["1.0.0"]);
    server.asked();

    // Damaged between the question and "unchanged": the index is fetched whole.
    *lock(&server.damage) = Some(saved);
    assert!(flows.check().await);
    let heads = lock(&server.requests).clone();
    let asks = |head: &String| head.to_lowercase().contains("if-none-match");
    assert_eq!(heads.iter().map(asks).collect::<Vec<_>>(), [true, false]);
    assert_eq!(running(&wf), ["1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_check_keeps_the_saved_flows_and_none_means_none() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let wf = workflows(dir.path());
    let root = dir.path().join("flows");
    let config = p.config(&server.address);
    let flows = Flows::open(&config, root, wf.clone());
    let flows = flows.await.unwrap();
    let too_big = vec![b' '; MAX_INDEX_BYTES + 1];
    let refuse = [
        (404, &b""[..]),
        (500, b""),
        (301, b""),
        (200, b"{"),
        (200, &too_big),
    ];
    for (status, body) in refuse {
        server.put("index.json", status, None, body);
        assert!(!flows.check().await, "{status}");
        // A refused index is never an empty store, and a redirect is not followed.
        assert!(wf.shared_flows().no_index, "{status}");
        assert_eq!(server.asked(), ["/production/index.json"]);
    }
    let (index, files) = p.publish(3, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    assert!(flows.check().await);
    let (older, _) = p.publish(2, &["1.0.0"]);
    for (status, body) in refuse.into_iter().chain([(200, &older[..])]) {
        server.put("index.json", status, None, body);
        assert!(!flows.check().await, "{status}");
        assert_eq!(running(&wf), ["1.0.0"], "{status}");
    }
    // An error answer is refused also when its body is a good index.
    let (newer, _) = p.publish(4, &["1.0.0", "1.1.0"]);
    server.put("index.json", 500, None, &newer);
    assert!(!flows.check().await);
    assert_eq!(running(&wf), ["1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_over_its_size_limit_is_not_read_to_its_end() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start();
    server.put("index.json", 200, None, b"12345");
    std::fs::write(dir.path().join("index.json"), b"12345").unwrap();
    let http = reqwest::Client::new();
    let web = Source::parse(&server.address).unwrap().0;
    for source in [web, Source::Folder(dir.path().to_owned())] {
        let bytes = b"12345".to_vec();
        let whole = Answer::File { bytes, etag: None };
        assert_eq!(source.get(&http, "index.json", 5, None).await, Ok(whole));
        let over = source.get(&http, "index.json", 4, None).await;
        assert_eq!(over, Err("it is larger than 4 bytes".to_owned()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_check_is_told_only_when_there_are_no_flows() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let wf = workflows(dir.path());
    let db = dir.path().join("state/workflows/workflows.sqlite");
    let db = rusqlite::Connection::open(db).unwrap();
    db.execute(
        "INSERT INTO orc_messages
           (message_id, channel, direction, project_id, kind, body, state, created_at)
         VALUES ('m', 'chat', 'inbound', 'proj', 'user', '{}', 'done', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    let told = || {
        let count = "SELECT COUNT(*) FROM orc_messages WHERE kind = 'flows.missing'";
        db.query_row(count, [], |r| r.get::<_, u32>(0)).unwrap()
    };
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let config = p.config(&server.address);
    let open = |saved: &str| Flows::open(&config, dir.path().join(saved), wf.clone());
    let flows = open("flows").await.unwrap();
    assert!(flows.check().await);
    server.put("index.json", 500, None, b"");
    assert!(!flows.check().await);
    assert_eq!(told(), 0, "the saved flows still run");
    let flows = open("empty").await.unwrap();
    assert!(!flows.check().await);
    assert_eq!(told(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_that_does_not_come_holds_its_flow_back_until_it_does() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    let path = format!("flows/{ONE}/1.0.0.json");
    server.put(&path, 200, None, &files[&path]);
    let wf = workflows(dir.path());
    let root = dir.path().join("flows");
    let config = p.config(&server.address);
    let flows = Flows::open(&config, root, wf.clone());
    let flows = flows.await.unwrap();
    assert!(flows.check().await);
    let (index, files) = p.publish(2, &["1.0.0", "1.1.0"]);
    server.put("index.json", 200, None, &index);
    let next = format!("flows/{ONE}/1.1.0.json");
    server.asked();
    let too_big = vec![b' '; MAX_VERSION_BYTES + 1];
    for (status, body) in [(404, &b""[..]), (200, b"other"), (200, &too_big)] {
        server.put(&next, status, None, body);
        assert!(!flows.check().await);
        // Asked for once per check, and the older version does not stand in.
        assert_eq!(
            server.asked(),
            [
                "/production/index.json".to_owned(),
                format!("/production/{next}")
            ]
        );
        assert!(wf.shared_flows().downloading.contains(ONE));
        assert!(running(&wf).is_empty());
    }
    // An index that cannot be fetched does not stop the versions of the saved one.
    server.put("index.json", 500, None, b"");
    server.put(&next, 200, None, &files[&next]);
    assert!(!flows.check().await);
    assert_eq!(running(&wf), ["1.1.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_is_a_store_with_the_same_rules() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let store = dir.path().join("store/production");
    let wf = workflows(dir.path());
    let config = p.config(&store.to_string_lossy());
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    assert!(!flows.check().await, "nothing there yet");
    let (index, files) = p.publish(1, &["1.0.0"]);
    std::fs::create_dir_all(store.join("flows").join(ONE)).unwrap();
    std::fs::write(store.join("index.json"), index).unwrap();
    for (path, bytes) in files {
        std::fs::write(store.join(path), bytes).unwrap();
    }
    assert!(flows.check().await);
    assert_eq!(running(&wf), ["1.0.0"]);
    // A good check leaves only what is used.
    let (index, files) = p.publish(2, &["1.0.0", "1.1.0"]);
    std::fs::write(store.join("index.json"), index).unwrap();
    for (path, bytes) in files {
        std::fs::write(store.join(path), bytes).unwrap();
    }
    assert!(flows.check().await);
    let saved = std::fs::read_dir(dir.path().join("flows")).unwrap().next();
    let kept = saved.unwrap().unwrap().path().join("flows").join(ONE);
    let names: Vec<_> = std::fs::read_dir(kept)
        .unwrap()
        .flatten()
        .map(|f| f.file_name())
        .collect();
    assert_eq!(names, ["1.1.0.json"]);
}

#[test]
fn an_address_is_https_or_a_full_path_and_names_its_channel() {
    let ok = |a: &str| {
        Source::parse(a)
            .map(|(s, channel)| (s.name(), channel))
            .unwrap()
    };
    assert_eq!(
        ok(DEFAULT_ADDRESS),
        (DEFAULT_ADDRESS.to_owned(), "production")
    );
    // The same store, whether or not it ends with a slash.
    assert_eq!(ok("https://flows.tamma.dev/production").0, DEFAULT_ADDRESS);
    assert_eq!(ok("https://flows.tamma.dev/staging/").1, "staging");
    assert_eq!(ok("http://127.0.0.1:9/staging/").1, "staging");
    let folder = std::env::temp_dir().join("store").join("staging");
    assert_eq!(ok(&folder.to_string_lossy()).1, "staging");
    let no_channel = std::env::temp_dir().join("store");
    for bad in [
        "http://flows.tamma.dev/production/",
        "ftp://flows.tamma.dev/production/",
        "https://me@flows.tamma.dev/production/",
        "https://flows.tamma.dev/production/?a=b",
        "https://flows.tamma.dev/production/#a",
        "https://flows.tamma.dev/",
        "https://flows.tamma.dev/other/",
        "https://",
        "store/production",
        "",
        &no_channel.to_string_lossy(),
    ] {
        assert!(Source::parse(bad).is_err(), "{bad}");
    }
    let address = |a: Option<&str>| FlowStoreConfig::from_env(a.map(str::to_owned)).address;
    assert_eq!(address(None), DEFAULT_ADDRESS);
    assert_eq!(address(Some(" ")), DEFAULT_ADDRESS);
    assert_eq!(address(Some("/x/staging")), "/x/staging");
}

#[test]
fn checks_are_hourly_with_a_spread_and_sooner_after_a_failure() {
    let minutes = |failures, random| wait_after(failures, random).as_secs() / 60;
    assert_eq!((minutes(0, 0.0), minutes(0, 1.0)), (60, 70));
    let after: Vec<u64> = (1..9).map(|n| minutes(n, 0.0)).collect();
    assert_eq!(after, [1, 2, 4, 8, 16, 32, 60, 60]);
    assert_eq!(minutes(u32::MAX, 1.0), 70);
    for _ in 0..100 {
        assert!((0.0..=1.0).contains(&random()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_starts_with_the_saved_flows_and_no_network() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let address = dir.path().join("gone/production");
    let config = p.config(&address.to_string_lossy());
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let (index, files) = p.publish(1, &["1.0.0"]);
    let mut store = FlowStore::open(
        &root.path().join("flows"),
        &config.address,
        "production",
        config.keys.clone(),
    );
    store.take_index(&index, None).unwrap();
    for wanted in store.choose().wanted {
        store.take_version(&wanted, &files[&wanted.path()]).unwrap();
    }
    let mut daemon = crate::daemon::DaemonConfig::new(root);
    assert!(
        daemon.flow_store.is_none(),
        "a test never asks the live store"
    );
    daemon.flow_store = Some(config);
    daemon.schedule_tick = None;
    daemon.workflow_ports_injected = true;
    let daemon = crate::start(daemon).await.unwrap();
    let secret = daemon.user_session_secret().to_owned();
    let auth = tamma_core::UserSessionAuth::Capability { secret };
    let client = crate::Client::connect_with_user_session(daemon.endpoint(), "test", auth);
    let list = client
        .await
        .unwrap()
        .call("workflow.list", json!({}))
        .await
        .unwrap();
    let definitions = list["definitions"].as_array().unwrap();
    assert!(
        definitions.iter().any(|d: &Value| d["id"] == ONE),
        "{definitions:?}"
    );
    daemon.shutdown().await;
}
