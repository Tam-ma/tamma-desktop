//! The flow check against a server in this test; the live store is never asked.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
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

/// What a version for the next engine requires.
fn next_engine() -> String {
    let next = tamma_workflows::shared_flows::ENGINE_API_VERSION + 1;
    format!(">={next}")
}

/// The body of a reply that goes on, one byte at a time, until the client hangs up.
const ENDLESS: &[u8] = b"endless";
/// The body of a reply that is 64 bytes at once, and then nothing, with the connection held open
/// until the client hangs up.
const HELD: &[u8] = b"held";

/// A web server of fixed files that keeps every request it got.
struct Server {
    address: String,
    files: Arc<Mutex<BTreeMap<String, Reply>>>,
    requests: Arc<Mutex<Vec<String>>>,
    /// A file to damage as the next request comes.
    damage: Arc<Mutex<Option<PathBuf>>>,
    /// Answers 500 to every request without a condition.
    fail_unasked: Arc<Mutex<bool>>,
}

impl Server {
    fn start() -> Server {
        Server::start_on("127.0.0.1:0")
    }

    /// A server on `at`, such as `[::1]:0`.
    fn start_on(at: &str) -> Server {
        let listener = std::net::TcpListener::bind(at).unwrap();
        let server = Server {
            address: format!("http://{}/production/", listener.local_addr().unwrap()),
            files: Arc::default(),
            requests: Arc::default(),
            damage: Arc::default(),
            fail_unasked: Arc::default(),
        };
        let (files, requests) = (server.files.clone(), server.requests.clone());
        let (damage, fail_unasked) = (server.damage.clone(), server.fail_unasked.clone());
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
                if *lock(&fail_unasked) && !head.to_lowercase().contains("if-none-match") {
                    (reply.status, reply.body) = (500, Vec::new());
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
                if reply.body == ENDLESS {
                    let _ = stream.write_all(b"HTTP/1.1 200 X\r\nConnection: close\r\n\r\n");
                    while stream.write_all(b" ").is_ok() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    continue;
                }
                if reply.body == HELD {
                    let _ = stream.write_all(b"HTTP/1.1 200 X\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(&[b' '; 64]);
                    // Until the client hangs up: a read gives 0 bytes or an error then.
                    while stream.read(&mut byte).is_ok_and(|n| n > 0) {}
                    continue;
                }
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
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// An index of `versions` of one flow, the last one active, with their files.
    fn publish(&self, seq: u64, versions: &[&str]) -> (Vec<u8>, BTreeMap<String, Vec<u8>>) {
        self.publish_for(seq, versions, ">=1")
    }

    /// The same for apps that meet `engine`; no versions is an index of no flows.
    fn publish_for(
        &self,
        seq: u64,
        versions: &[&str],
        engine: &str,
    ) -> (Vec<u8>, BTreeMap<String, Vec<u8>>) {
        let mut files = BTreeMap::new();
        let mut listed = json!({});
        for version in versions {
            let doc = json!({
                "id": ONE, "version": version, "requires": {"engine": ">=1"},
                "title": "Sample", "description": "A made-up flow for a test.",
                "triggers": {"person-request": {}},
                "stages": [{
                    "kind": "action",
                    "stage_id": "find",
                    "action": "repos.find",
                    "params": {
                        "roots": ["."],
                        "max_depth": 1,
                        "skip": [],
                        "skip_case": "platform",
                        "descend_into_repos": false,
                        "max_entries": 10,
                        "deadline_ms": 100
                    }
                }],
            });
            let bytes = serde_json::to_vec(&doc).unwrap();
            let path = format!("flows/{ONE}/{version}.json");
            listed[*version] = json!({"path": path, "sha256": sha(&bytes), "size": bytes.len(),
                                      "requires": {"engine": engine}});
            files.insert(path, bytes);
        }
        let flows = match versions.last() {
            Some(active) => {
                json!({ONE: {"source": "shared", "active": active, "versions": listed}})
            }
            None => json!({}),
        };
        let payload = json!({"schema": "tamma.flow-index.v1", "target": "desktop",
            "channel": "production", "seq": seq, "commit": "0", "flows": flows});
        (self.sign(&payload), files)
    }

    /// An index of no flows and `prompts`, as the index lists them.
    fn publish_prompts(&self, seq: u64, prompts: Value) -> Vec<u8> {
        self.sign(
            &json!({"schema": "tamma.flow-index.v1", "target": "desktop",
            "channel": "production", "seq": seq, "commit": "0", "flows": {},
            "prompts": prompts}),
        )
    }

    /// The signed envelope of `payload`.
    fn sign(&self, payload: &Value) -> Vec<u8> {
        let payload = serde_json::to_vec(payload).unwrap();
        let covered = [b"tamma-flow-index.v1\n".as_slice(), &payload].concat();
        let sig = URL_SAFE_NO_PAD.encode(self.key.sign(&covered).to_bytes());
        let index = json!({"schema": "tamma.signed-flow-index.v1",
            "payload": URL_SAFE_NO_PAD.encode(&payload),
            "signatures": [{"key_id": "test-a", "sig": sig}]});
        serde_json::to_vec(&index).unwrap()
    }
}

fn workflows(dir: &std::path::Path) -> Arc<Workflows> {
    workflows_at(dir, Arc::new(tamma_providers::clock::SystemClock))
}

fn workflows_at(
    dir: &std::path::Path,
    clock: Arc<dyn tamma_providers::clock::Clock>,
) -> Arc<Workflows> {
    let root = tamma_core::StateRoot::open(&dir.join("state")).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut config = tamma_workflows::WorkflowsConfig::for_state_root(
        &root,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    config.clock = clock;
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
    *lock(&server.damage) = Some(saved.clone());
    assert!(flows.check().await);
    let heads = lock(&server.requests).clone();
    let asks = |head: &String| head.to_lowercase().contains("if-none-match");
    assert_eq!(heads.iter().map(asks).collect::<Vec<_>>(), [true, false]);
    assert_eq!(running(&wf), ["1.0.0"]);
    server.asked();

    // The same, and the second request fails: the flows already loaded stay.
    *lock(&server.damage) = Some(saved);
    *lock(&server.fail_unasked) = true;
    assert!(!flows.check().await);
    let heads = lock(&server.requests).clone();
    assert_eq!(heads.iter().map(asks).collect::<Vec<_>>(), [true, false]);
    assert_eq!(running(&wf), ["1.0.0"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_etag_is_dropped_when_the_store_refuses_the_request_that_carried_it() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let (index, _) = p.publish(1, &[]);
    let wf = workflows(dir.path());
    let config = p.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf);
    let flows = flows.await.unwrap();
    let conditional = || {
        let heads = std::mem::take(&mut *lock(&server.requests));
        let asks = |head: &String| head.to_lowercase().contains("if-none-match");
        heads.iter().map(asks).collect::<Vec<_>>()
    };
    for (status, next) in [(400, false), (412, false), (499, false), (500, true)] {
        server.put("index.json", 200, Some("\"e1\""), &index);
        assert!(flows.check().await);
        conditional();
        server.put("index.json", status, None, b"");
        assert!(!flows.check().await, "{status}");
        assert_eq!(conditional(), [true], "{status}");
        assert!(!flows.check().await, "{status}");
        assert_eq!(conditional(), [next], "{status}");
    }
    // One that would match anything is never sent.
    let (index, _) = p.publish(2, &[]);
    server.put("index.json", 200, Some("*"), &index);
    assert!(flows.check().await);
    conditional();
    for _ in 0..2 {
        assert!(flows.check().await);
        assert_eq!(conditional(), [false]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_body_that_never_ends_is_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    server.put("index.json", 200, None, ENDLESS);
    let mut config = p.config(&server.address);
    config.request_timeout = Duration::from_millis(300);
    let flows = Flows::open(&config, dir.path().join("flows"), workflows(dir.path()));
    let flows = flows.await.unwrap();
    let checked = tokio::time::timeout(Duration::from_secs(30), flows.check()).await;
    assert_eq!(checked, Ok(false));
    let got = flows.source.get(&flows.http, "index.json", 1 << 20).await;
    assert_eq!(got, Err(Failed::Lost(Lost::Timeout)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_network_failure_is_named_without_its_address() {
    /// Finds no host.
    struct NoHost;
    impl reqwest::dns::Resolve for NoHost {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            let none: Result<reqwest::dns::Addrs, Box<dyn std::error::Error + Send + Sync>> =
                Err("no such host".into());
            Box::pin(async { none })
        }
    }
    // Listens once, answers `reply` whatever it is asked, and hangs up.
    let answering = |reply: &'static [u8]| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(reply);
            // Read on, so that closing does not reset what was written.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            while stream.read(&mut [0; 4096]).is_ok_and(|n| n > 0) {}
        });
        port
    };
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let not_tls = answering(b"HTTP/1.1 400 X\r\n\r\n");
    let not_http = answering(b"hello hello hello hello\r\n\r\n");
    // A chunk extension with a bare newline: hyper refuses the body with InvalidData, the I/O
    // kind rustls's errors come in too.
    let bad_chunk = answering(b"HTTP/1.1 200 X\r\nTransfer-Encoding: chunked\r\n\r\n1;a\nb\r\n");
    for (address, why) in [
        ("https://store.invalid/production/".to_owned(), Lost::Dns),
        (
            format!("http://127.0.0.1:{closed}/production/"),
            Lost::Refused,
        ),
        (
            format!("https://127.0.0.1:{not_tls}/production/"),
            Lost::Tls,
        ),
        (
            format!("http://127.0.0.1:{not_http}/production/"),
            Lost::Other,
        ),
        (
            format!("http://127.0.0.1:{bad_chunk}/production/"),
            Lost::Other,
        ),
    ] {
        let http = reqwest::Client::builder().dns_resolver(Arc::new(NoHost));
        let http = http.no_proxy().build().unwrap();
        let source = Source::parse(&address).unwrap().0;
        let got = source.get(&http, "index.json", 10).await;
        assert_eq!(got, Err(Failed::Lost(why)), "{address}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flow_that_is_off_is_logged_once() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let (index, _) = p.publish_for(1, &["1.0.0"], &next_engine());
    server.put("index.json", 200, None, &index);
    let wf = workflows(dir.path());
    let config = p.config(&server.address);
    let open = || Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = open().await.unwrap();
    flows.check_index().await.unwrap();
    let chosen = flows.with_store(|s| s.choose()).await;
    // What is logged is what this gives; the log itself is not read, as tests in other threads
    // can switch a log line off.
    let count = |flows: &Flows, chosen: &Chosen| {
        let (skipped, off, turned_off) = flows.not_logged(chosen);
        (skipped.len(), off.len(), turned_off.len())
    };
    assert_eq!(count(&flows, &chosen), (1, 1, 0));
    assert_eq!(count(&flows, &chosen), (0, 0, 0));
    // A flow the store turned off is logged once too, apart from one that is broken.
    let mut turned_off = Chosen::default();
    turned_off.loaded.turned_off.insert(ONE.to_owned());
    assert_eq!(count(&flows, &turned_off), (0, 0, 1));
    assert_eq!(count(&flows, &turned_off), (0, 0, 0));
    // A check logs them: after it there is nothing left to log.
    let flows = open().await.unwrap();
    assert!(flows.check().await);
    assert_eq!(count(&flows, &chosen), (0, 0, 0));
}

/// The 0.1.70 failure through the daemon's own check: a prompt in the hashed path form the live
/// store uses is downloaded from that path and given to the workflows; one the reader refuses is
/// never asked for, and its refusal is logged once however many checks see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hashed_prompt_is_fetched_and_a_refused_one_is_logged_once() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let text = b"---\nversion: 1\n---\nPlan the work.\n";
    let path = format!("prompts/architect/plan-work/{}.md", sha(text));
    let refused_path = format!("prompts/developer/implement/{}.md", sha(b"other"));
    let index = p.publish_prompts(
        1,
        json!({
            "architect/plan-work": {"path": path, "sha256": sha(text), "size": text.len(),
                                    "version": 1},
            "developer/implement": {"path": refused_path, "sha256": sha(text),
                                    "size": text.len(), "version": 1},
        }),
    );
    server.put("index.json", 200, None, &index);
    server.put(&path, 200, None, text);
    server.put(&refused_path, 200, None, text);
    let wf = workflows(dir.path());
    let config = p.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();

    assert!(flows.check().await);
    let asked = server.asked();
    assert!(asked.contains(&format!("/production/{path}")), "{asked:?}");
    assert!(!asked.iter().any(|a| a.contains("developer")), "{asked:?}");
    let loaded = wf.store_prompts();
    assert_eq!(
        loaded.prompts["architect/plan-work"].raw.as_bytes(),
        text.as_slice()
    );
    assert_eq!(loaded.listed, 2);
    assert_eq!(
        loaded.refused,
        std::collections::BTreeSet::from(["developer/implement".to_owned()])
    );
    // Saved where the index names it, one folder per part on every OS (the path is joined with
    // `/`, which Windows takes as a separator too).
    let saved = std::fs::read_dir(dir.path().join("flows")).unwrap();
    let saved: Vec<_> = saved.flatten().map(|e| e.path()).collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    let file = saved[0]
        .join("prompts")
        .join("architect")
        .join("plan-work")
        .join(format!("{}.md", sha(text)));
    assert_eq!(std::fs::read(&file).unwrap(), text, "{}", file.display());

    // The check logged the refusal: nothing is left to log, after a second check too. As in
    // `a_flow_that_is_off_is_logged_once`, the log itself is not read (tests in other threads
    // can switch a log line off).
    let chosen = flows.with_store(|s| s.choose()).await;
    assert_eq!(chosen.refused_prompts.len(), 1);
    assert!(flows.prompts_not_logged(&chosen).is_empty());
    assert!(flows.check().await);
    assert!(flows.prompts_not_logged(&chosen).is_empty());
    // A restart logs it again, once: opening gives the workflows the saved set, and logs it.
    let again = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let again = again.await.unwrap();
    let key = (
        "prompt developer/implement".to_owned(),
        "path_not_for_key_and_sha256".to_owned(),
    );
    assert!(lock(&again.logged).contains(&key));
    assert!(again.prompts_not_logged(&chosen).is_empty());
}

/// A run waiting for prompts has its own fetched first; the rest follow in the index's order.
#[test]
fn the_prompts_a_waiting_run_needs_are_fetched_first() {
    let wanted = |key: &str| WantedPrompt {
        key: key.to_owned(),
        role: key.split('/').next().unwrap().to_owned(),
        action: key.split('/').nth(1).unwrap().to_owned(),
        path: format!("prompts/{key}/{}.md", sha(key.as_bytes())),
        sha256: sha(key.as_bytes()),
        size: 1,
    };
    let all = [
        wanted("architect/_system"),
        wanted("architect/plan-work"),
        wanted("developer/_system"),
        wanted("developer/implement-feature"),
    ];
    let needs = BTreeSet::from(["developer/implement-feature".to_owned()]);
    let mut tried = BTreeSet::new();
    let mut order = Vec::new();
    while let Some(next) = next_prompt(&all, &tried, &needs) {
        tried.insert(all[next].clone());
        order.push(all[next].key.as_str());
    }
    assert_eq!(
        order,
        [
            "developer/implement-feature",
            "architect/_system",
            "architect/plan-work",
            "developer/_system"
        ]
    );
    assert_eq!(
        next_prompt(&all, &BTreeSet::new(), &BTreeSet::new()),
        Some(0)
    );
}

/// What the chat tells a waiting person comes from how the store answered: not reached at all
/// (the computer may be offline), or reached and not giving the file (the store is failing).
#[test]
fn a_failure_says_whether_the_store_was_reached() {
    for offline in [Lost::Dns, Lost::Timeout, Lost::Refused, Lost::Other] {
        assert_eq!(
            Failed::Lost(offline).link(),
            PromptStoreLink::Offline,
            "{offline:?}"
        );
    }
    let failing = [
        Failed::Lost(Lost::Http(503)),
        Failed::Lost(Lost::Http(404)),
        Failed::Lost(Lost::TooLarge(10)),
        Failed::Lost(Lost::Tls),
        Failed::Read(std::io::ErrorKind::PermissionDenied),
        Failed::Refused(Refused::WrongBytes),
        Failed::Refused(Refused::NotAnIndex),
    ];
    for failed in failing {
        assert_eq!(failed.link(), PromptStoreLink::Failing, "{failed:?}");
    }
    // An index this version cannot use is refused for good: only an update gets the prompts.
    for refused in [
        Refused::UnknownSchema,
        Refused::Signature,
        Refused::OtherStore,
    ] {
        let failed = Failed::Refused(refused);
        assert_eq!(failed.link(), PromptStoreLink::UpdateNeeded, "{failed:?}");
    }
    // A file that came and could not be saved here (a full disk) is this computer's.
    let full = Failed::Refused(Refused::Save(std::io::ErrorKind::StorageFull));
    assert_eq!(full.link(), PromptStoreLink::CannotSave);
}

/// A check tells the workflows how the store answered for the prompts waiting runs need, the
/// worst of the check (review of #1124, round 6): a needed prompt the store does not give makes
/// it failing, and a file no run needs that came after it does not take that back; a store that
/// cannot be reached is offline, and a check that gets what the runs need puts it back to
/// downloading.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_says_how_the_store_answered() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let text = b"---\nversion: 1\n---\nPlan the work.\n";
    let path = format!("prompts/architect/plan-work/{}.md", sha(text));
    let other = b"---\nversion: 1\n---\nWrite the tests.\n";
    let other_path = format!("prompts/tester/write-tests/{}.md", sha(other));
    let index = p.publish_prompts(
        1,
        json!({"architect/plan-work": {"path": path, "sha256": sha(text), "size": text.len(),
                                       "version": 1},
               "tester/write-tests": {"path": other_path, "sha256": sha(other),
                                      "size": other.len(), "version": 1}}),
    );
    server.put("index.json", 200, None, &index);
    server.put(&path, 503, None, b"");
    server.put(&other_path, 200, None, other);
    let wf = workflows(dir.path());
    let config = p.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    // A run waits for the plan prompt.
    let db =
        rusqlite::Connection::open(dir.path().join("state/workflows/workflows.sqlite")).unwrap();
    db.execute(
        "INSERT INTO workflows
           (workflow_id, definition_id, definition_version, issue_id, project_id, correlation_id,
            status, stage_index, generation, dry_run, params, graph, accepted, outputs,
            created_at, updated_at)
         VALUES ('w', 'adl.plan', 1, 'i', 'proj', 'c', 'running', 0, 1, 0, '{}', '[]', '{}',
                 '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    wf.wait_for_prompts_for_tests("w", "proj", &["architect/plan-work"]);
    let lines = || {
        let mut stmt = db
            .prepare("SELECT kind FROM orc_messages WHERE kind LIKE 'prompts.%' ORDER BY rowid")
            .unwrap();
        let kinds = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        kinds.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    assert!(!flows.check().await);
    // The needed one failed; the other came after it, and the run was told once, failing.
    assert_eq!(wf.prompt_store_link(), Some(PromptStoreLink::Failing));
    assert_eq!(lines(), [PromptStoreLink::Failing.kind()]);
    assert!(wf
        .store_prompts()
        .downloading
        .contains("architect/plan-work"));
    assert!(!wf
        .store_prompts()
        .downloading
        .contains("tester/write-tests"));
    // Failing again: nothing more is said.
    assert!(!flows.check().await);
    assert_eq!(lines(), [PromptStoreLink::Failing.kind()]);
    server.put(&path, 200, None, text);
    assert!(flows.check().await);
    assert_eq!(wf.prompt_store_link(), Some(PromptStoreLink::Downloading));
    assert!(!wf.waits_for_prompts());

    // Nothing listens there: not reached.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let config = p.config(&format!("http://127.0.0.1:{closed}/production/"));
    let other = tempfile::tempdir().unwrap();
    let wf = workflows(other.path());
    let flows = Flows::open(&config, other.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    assert!(!flows.check().await);
    assert_eq!(wf.prompt_store_link(), Some(PromptStoreLink::Offline));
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
        let whole = File { bytes, etag: None };
        assert_eq!(source.get(&http, "index.json", 5).await, Ok(whole));
        let over = source.get(&http, "index.json", 4).await;
        assert_eq!(over, Err(Failed::Lost(Lost::TooLarge(4))));
    }
}

/// The limit counts while the body comes: more than it at once is refused right away, with the
/// connection still open and the app's own timeout. A reader that took the whole body first would
/// wait for that timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_over_its_size_limit_is_refused_as_soon_as_the_limit_is_passed() {
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    server.put("index.json", 200, None, HELD);
    let config = p.config(&server.address);
    assert_eq!(config.request_timeout, REQUEST_TIMEOUT);
    let flows = Flows::open(&config, dir.path().join("flows"), workflows(dir.path()));
    let flows = flows.await.unwrap();
    let started = std::time::Instant::now();
    let got = flows.source.get(&flows.http, "index.json", 16).await;
    assert_eq!(got, Err(Failed::Lost(Lost::TooLarge(16))));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_person_with_no_flows_is_told_why_and_only_then() {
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
        let kinds = "SELECT kind FROM orc_messages WHERE kind LIKE 'flows.%' ORDER BY rowid";
        let mut kinds = db.prepare(kinds).unwrap();
        let kinds = kinds.query_map([], |r| r.get::<_, String>(0)).unwrap();
        kinds.map(Result::unwrap).collect::<Vec<_>>()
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
    assert!(told().is_empty(), "the saved flows still run");
    // A store with no flows in it is nothing to tell, and nothing to wait for.
    let flows = open("other").await.unwrap();
    let (index, _) = p.publish(1, &[]);
    server.put("index.json", 200, None, &index);
    assert!(flows.check().await);
    server.put("index.json", 500, None, b"");
    assert!(!flows.check().await);
    assert!(told().is_empty());
    // Here, but for a newer app: the connection is not the reason, also when it fails.
    let (index, _) = p.publish_for(2, &["1.0.0"], &next_engine());
    server.put("index.json", 200, None, &index);
    assert!(flows.check().await);
    assert_eq!(told(), ["flows.unusable"]);
    server.put("index.json", 500, None, b"");
    assert!(!flows.check().await);
    assert_eq!(told(), ["flows.unusable"]);
    // A store with no flows does not end it; a flow that can run does, and it is told anew.
    let next = next_engine();
    for (seq, versions, engine, count) in [
        (3, &[][..], ">=1", 1),
        (4, &["1.0.0"][..], next.as_str(), 1),
        (5, &["1.0.0"][..], ">=1", 1),
        (6, &["1.0.0"][..], next.as_str(), 2),
    ] {
        let (index, _) = p.publish_for(seq, versions, engine);
        server.put("index.json", 200, None, &index);
        assert!(flows.check().await, "{seq}");
        assert_eq!(told(), vec!["flows.unusable"; count], "{seq}");
    }
    let flows = open("empty").await.unwrap();
    server.put("index.json", 500, None, b"");
    assert!(!flows.check().await);
    assert_eq!(
        told(),
        ["flows.unusable", "flows.unusable", "flows.missing"]
    );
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
    assert_eq!(ok("http://[::1]:9/production/").1, "production");
    // The same address written out in full, named one way.
    assert_eq!(
        ok("http://[0:0:0:0:0:0:0:1]:9/production/").0,
        "http://[::1]:9/production/"
    );
    let folder = std::env::temp_dir().join("store").join("staging");
    assert_eq!(ok(&folder.to_string_lossy()).1, "staging");
    let no_channel = std::env::temp_dir().join("store");
    for bad in [
        "http://flows.tamma.dev/production/",
        // Plain http goes only to this computer's address, never to a name for it.
        "http://localhost:9/production/",
        "http://LOCALHOST:9/production/",
        "http://127.0.0.2:9/production/",
        "http://[::2]:9/production/",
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
    // Another address does not bring other keys, nor more time.
    for address in [None, Some("/x/staging".to_owned())] {
        let config = FlowStoreConfig::from_env(address);
        assert_eq!(config.keys, built_in_keys());
        assert_eq!(config.request_timeout, REQUEST_TIMEOUT);
    }
    // The limit the documents name.
    assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(30));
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

/// Writes a published index and its files as the store folder `to`.
fn put_folder(to: &std::path::Path, (index, files): (Vec<u8>, BTreeMap<String, Vec<u8>>)) {
    std::fs::create_dir_all(to.join("flows").join(ONE)).unwrap();
    for (path, bytes) in files {
        std::fs::write(to.join(path), bytes).unwrap();
    }
    std::fs::write(to.join("index.json"), index).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_version_of_an_unfinished_run_is_kept_until_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let store = dir.path().join("store/production");
    let wf = workflows(dir.path());
    let config = p.config(&store.to_string_lossy());
    let flows = Flows::open(&config, dir.path().join("flows"), wf);
    let flows = flows.await.unwrap();
    put_folder(&store, p.publish(1, &["1.0.0"]));
    assert!(flows.check().await);
    let db = dir.path().join("state/workflows/workflows.sqlite");
    let db = rusqlite::Connection::open(db).unwrap();
    let params = json!({"input": {"flow_version": "1.0.0"}}).to_string();
    db.execute(
        "INSERT INTO workflows
           (workflow_id, definition_id, definition_version, issue_id, project_id, correlation_id,
            status, stage_index, generation, dry_run, params, graph, accepted, outputs,
            created_at, updated_at)
         VALUES ('w', ?1, 1, 'i', 'proj', 'c', 'waiting', 0, 1, 0, ?2, '[]', '{}', '{}',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        [ONE, &params],
    )
    .unwrap();
    let kept = || {
        let saved = std::fs::read_dir(dir.path().join("flows")).unwrap().next();
        let saved = saved.unwrap().unwrap().path().join("flows").join(ONE);
        let files = std::fs::read_dir(saved).unwrap().flatten();
        let mut names: Vec<_> = files
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    put_folder(&store, p.publish(2, &["1.0.0", "1.1.0"]));
    assert!(flows.check().await);
    assert_eq!(kept(), ["1.0.0.json", "1.1.0.json"]);
    db.execute("UPDATE workflows SET status = 'completed'", [])
        .unwrap();
    assert!(flows.check().await);
    assert_eq!(kept(), ["1.1.0.json"]);
}

/// Saves what `p` published under `root`, as an earlier daemon with `config` would have.
fn save(root: &std::path::Path, p: &Publisher, config: &FlowStoreConfig) {
    let (index, files) = p.publish(1, &["1.0.0"]);
    let (address, keys) = (&config.address, config.keys.clone());
    let mut store = FlowStore::open(root, address, "production", keys);
    store.take_index(&index, None).unwrap();
    for wanted in store.choose().wanted {
        store.take_version(&wanted, &files[&wanted.path()]).unwrap();
    }
}

/// A daemon whose flows come from `store`, and a client of it.
async fn start_daemon(
    root: tamma_core::StateRoot,
    store: FlowStoreConfig,
    tick: Option<Duration>,
) -> (crate::daemon::RunningDaemon, crate::Client) {
    let mut config = crate::daemon::DaemonConfig::new(root);
    assert!(
        config.flow_store.is_none(),
        "a test never asks the live store"
    );
    config.flow_store = Some(store);
    config.schedule_tick = tick;
    config.workflow_ports_injected = true;
    let daemon = crate::start(config).await.unwrap();
    let secret = daemon.user_session_secret().to_owned();
    let auth = tamma_core::UserSessionAuth::Capability { secret };
    let client = crate::Client::connect_with_user_session(daemon.endpoint(), "test", auth);
    let client = client.await.unwrap();
    (daemon, client)
}

async fn lists_the_flow(client: &mut crate::Client) -> bool {
    let list = client.call("workflow.list", json!({})).await.unwrap();
    let definitions = list["definitions"].as_array().unwrap();
    definitions.iter().any(|d: &Value| d["id"] == ONE)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_starts_with_the_saved_flows_and_no_network() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let address = dir.path().join("gone/production");
    let config = p.config(&address.to_string_lossy());
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    save(&root.path().join("flows"), &p, &config);
    let (daemon, mut client) = start_daemon(root, config, None).await;
    assert!(lists_the_flow(&mut client).await);
    daemon.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_checks_the_store_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let store = dir.path().join("store/production");
    put_folder(&store, p.publish(1, &["1.0.0"]));
    let config = p.config(&store.to_string_lossy());
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let hour = Duration::from_secs(3600);
    let (daemon, mut client) = start_daemon(root, config, Some(hour)).await;
    let started = std::time::Instant::now();
    // The store is a folder: the first check is done within moments of the start.
    while !lists_the_flow(&mut client).await {
        assert!(started.elapsed() < Duration::from_secs(10), "no check ran");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    daemon.shutdown().await;
}

/// Notes how many flows are set each time the workflows read the time, as recovery does first.
#[derive(Debug, Default)]
struct FlowsSeen {
    workflows: std::sync::OnceLock<std::sync::Weak<Workflows>>,
    counts: Mutex<Vec<usize>>,
}

impl tamma_providers::clock::Clock for FlowsSeen {
    fn now_ms(&self) -> i64 {
        if let Some(wf) = self.workflows.get().and_then(std::sync::Weak::upgrade) {
            lock(&self.counts).push(wf.shared_flows().flows.len());
        }
        tamma_providers::clock::SystemClock.now_ms()
    }
}

#[test]
fn the_saved_flows_are_set_before_the_workflows_recover() {
    let dir = tempfile::tempdir().unwrap();
    let p = Publisher::new();
    let address = dir.path().join("gone/production");
    let config = p.config(&address.to_string_lossy());
    let saved = dir.path().join("flows");
    save(&saved, &p, &config);
    let clock = Arc::new(FlowsSeen::default());
    let wf = workflows_at(dir.path(), clock.clone());
    clock.workflows.set(Arc::downgrade(&wf)).unwrap();
    // With one thread for blocking work, what is started first is done first.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let shutdown = CancellationToken::new();
        let store = Some((&config, saved));
        let connected = Arc::default();
        let recovery =
            crate::daemon::start_workflow_background(wf, store, None, connected, shutdown);
        recovery.await.await.unwrap();
    });
    let counts = lock(&clock.counts).clone();
    assert!(!counts.is_empty(), "recovery reads the time");
    assert!(counts.iter().all(|n| *n == 1), "{counts:?}");
}

/// A check in the middle of its work on the saved files: the ETag file is a pipe, so reading it
/// goes on until the test closes its end.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shutdown_stops_the_checks_and_waits_for_the_work_that_is_running() {
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let config = p.config(&server.address);
    let saved = dir.path().join("flows");
    save(&saved, &p, &config);
    let of_address = std::fs::read_dir(&saved).unwrap().next();
    let pipe = of_address.unwrap().unwrap().path().join("index.etag.json");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let shutdown = CancellationToken::new();
    let hour = Some(Duration::from_secs(3600));
    let store = Some((&config, saved));
    let wf = workflows(dir.path());
    let connected = Arc::default();
    let background =
        crate::daemon::start_workflow_background(wf, store, hour, connected, shutdown.clone());
    let mut background = background.await;
    // The other end opens only once the check reads.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).custom_flags(libc::O_NONBLOCK);
    let started = std::time::Instant::now();
    let other_end = loop {
        if let Ok(file) = options.open(&pipe) {
            break file;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "no check ran");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    shutdown.cancel();
    let early = tokio::time::timeout(Duration::from_secs(1), &mut background).await;
    assert!(early.is_err(), "it did not wait for the work");
    drop(other_end);
    let ended = tokio::time::timeout(Duration::from_secs(60), background).await;
    ended.unwrap().unwrap();
    assert!(server.asked().is_empty(), "the check went on");
}

/// The store's host in this test only: the sink of acts is shared by the whole test process,
/// and the other tests' servers are on 127.0.0.1.
const RECORDED: &str = "[::1]";

#[test]
fn every_request_and_every_saved_file_is_recorded() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start_on("[::1]:0"), Publisher::new());
    // Versions as long as no other test's, so the files' sizes are this test's own.
    let versions = ["70000.0.1", "70000.0.2"];
    let (first, files) = p.publish(1, &versions[..1]);
    let (second, more) = p.publish(2, &versions);
    for (path, bytes) in files.iter().chain(&more) {
        server.put(path, 200, None, bytes);
    }
    let mut config = p.config(&server.address);
    config.request_timeout = Duration::from_secs(5);
    let wf = workflows(dir.path());
    let _lock = act_own::test_lock();
    let (sink, seen) = act_own::collect();
    runtime.block_on(async {
        let open = Flows::open(&config, dir.path().join("flows"), wf);
        let flows = open.await.unwrap();
        server.put("index.json", 200, Some("\"e1\""), &first);
        assert!(flows.check().await);
        // Nothing new: the request is the only act.
        assert!(flows.check().await);
        server.put("index.json", 200, None, &second);
        assert!(flows.check().await);
        server.put("index.json", 503, None, b"");
        assert!(!flows.check().await);
        server.put("index.json", 200, None, &vec![b' '; MAX_INDEX_BYTES + 1]);
        assert!(!flows.check().await);
        // A check that is dropped half way, as at shutdown.
        server.put("index.json", 200, None, ENDLESS);
        let cut = tokio::time::timeout(Duration::from_millis(500), flows.check()).await;
        assert!(cut.is_err());
    });
    assert!(act_own::flush());
    drop(sink);
    let acts = lock(&seen).clone();
    let of = |ty: &'static str| acts.iter().filter(move |a| a.event_type == ty);
    let requests: Vec<Value> = of("ACT.WEB.REQUESTED")
        .filter(|a| a.payload["host"] == RECORDED)
        .map(|a| {
            let mut act = a.payload.clone();
            let fields = act.as_object_mut().unwrap();
            for same in ["host", "actionId", "level"] {
                assert!(fields.remove(same).is_some(), "{same}");
            }
            act
        })
        .collect();
    let index = |end: Value| {
        let mut act = json!({"purpose": "flows.index"});
        let fields = act.as_object_mut().unwrap();
        fields.extend(end.as_object().unwrap().clone());
        act
    };
    let version = |path: &String| {
        json!({"purpose": "flows.version", "status": "ok", "httpStatus": 200,
               "bytes": more[path].len()})
    };
    let paths: Vec<&String> = more.keys().collect();
    assert_eq!(
        requests,
        [
            index(json!({"status": "ok", "httpStatus": 200, "bytes": first.len()})),
            version(paths[0]),
            index(json!({"status": "unchanged", "httpStatus": 304})),
            index(json!({"status": "ok", "httpStatus": 200, "bytes": second.len()})),
            version(paths[1]),
            index(json!({"status": "failed", "httpStatus": 503, "reason": "http"})),
            index(json!({"status": "failed", "httpStatus": 200, "reason": "too_large"})),
            index(json!({"status": "cut_off", "httpStatus": 200})),
        ]
    );
    let written = |bytes: usize| {
        let same = of("ACT.STATE.WRITTEN").filter(|a| a.payload["bytes"] == bytes);
        same.filter(|a| a.payload["status"] == "ok").count()
    };
    // Each index once, and each version once: an unchanged index is not written again. The two
    // versions have the same size.
    assert_eq!((written(first.len()), written(second.len())), (1, 1));
    assert_eq!(written(more[paths[0]].len()), 2);
    // The first version went when the second took its place.
    assert!(of("ACT.STATE.REMOVED").any(|a| a.payload["status"] == "ok"));
}

/// While a run waits for prompts a failed check is tried again sooner than the hourly one: the
/// first [`FAST_RETRIES`] within a minute, spread, then each wait twice the last, up to
/// [`WAITING_RETRY_CEILING`] (review of #1124, round 6: never every minute forever). Not when
/// only an update gets the prompts, nor with nothing waiting.
#[test]
fn a_waiting_run_retries_soon_then_less_often_unless_only_an_update_helps() {
    for random in [0.0, 0.5, 0.999] {
        let spread = 0.75 + random / 4.0;
        let waits: Vec<Duration> = (1..=12)
            .map(|failures| retry_wait(failures, 0, random, true, Some(PromptStoreLink::Offline)))
            .collect();
        for (n, wait) in waits.iter().enumerate() {
            let failures = u32::try_from(n).unwrap() + 1;
            assert_eq!(
                *wait,
                wait_after(failures, random).min(waiting_retry(failures, random))
            );
            assert!(*wait <= WAITING_RETRY_CEILING, "{wait:?}");
        }
        // The first ones within a minute, then they grow, never past the ceiling.
        for wait in &waits[..FAST_RETRIES as usize] {
            assert_eq!(*wait, FIRST_RETRY.mul_f64(spread));
        }
        assert_eq!(waits[3], (FIRST_RETRY * 2).mul_f64(spread));
        assert_eq!(waits[4], (FIRST_RETRY * 4).mul_f64(spread));
        assert!(waits.windows(2).all(|w| w[0] <= w[1]), "{waits:?}");
        assert_eq!(waits[11], WAITING_RETRY_CEILING.mul_f64(spread));
        for failures in [1, 3, 8] {
            let normal = wait_after(failures, random);
            let update = Some(PromptStoreLink::UpdateNeeded);
            assert_eq!(retry_wait(failures, 0, random, true, update), normal);
            let offline = Some(PromptStoreLink::Offline);
            assert_eq!(retry_wait(failures, 0, random, false, offline), normal);
        }
    }
    assert_eq!(retry_wait(0, 0, 0.5, true, None), wait_after(0, 0.5));
    // A client floor, not flow policy: the numbers the module names.
    assert_eq!(
        (FIRST_RETRY, FAST_RETRIES, WAITING_RETRY_CEILING),
        (Duration::from_secs(60), 3, Duration::from_secs(15 * 60))
    );
}

/// Review of #1124 (round 5 L3, round 6): a kept store flow start that waits on its asker (a
/// paired device whose record could not be read) is asked about again soon, then less often,
/// after a check that went well too, and whatever the store's link says.
#[test]
fn a_kept_start_waiting_on_its_asker_is_tried_again_soon_then_less_often() {
    for failures in [0, 1, 8] {
        for random in [0.0, 0.5, 0.999] {
            let normal = wait_after(failures, random);
            for rounds in [1, 3, 4, 9, 40] {
                for link in [None, Some(PromptStoreLink::UpdateNeeded)] {
                    for waiting in [false, true] {
                        let wait = retry_wait(failures, rounds, random, waiting, link);
                        let prompts = (failures > 0
                            && waiting
                            && link != Some(PromptStoreLink::UpdateNeeded))
                        .then(|| waiting_retry(failures, random));
                        let soon = prompts.map_or(waiting_retry(rounds, random), |p| {
                            p.min(waiting_retry(rounds, random))
                        });
                        assert_eq!(wait, normal.min(soon), "{failures} {rounds} {random}");
                        assert!(wait <= WAITING_RETRY_CEILING);
                    }
                }
            }
            assert!(retry_wait(failures, 1, random, false, None) <= FIRST_RETRY);
        }
    }
}

/// Review of #1124 (round 6, 2): within a check the worst answer for the prompts waiting runs
/// need is what is said; a later file that came does not take it back, and nothing is said
/// again for the same answer.
#[test]
fn the_worst_answer_of_a_check_for_what_runs_need_is_said() {
    use PromptStoreLink::{CannotSave, Downloading, Failing, Offline};
    let mut link = Answered::default();
    assert_eq!(link.take(Downloading), Some(Downloading));
    assert_eq!(link.take(Downloading), None);
    assert_eq!(link.take(Failing), Some(Failing));
    assert_eq!(link.take(Downloading), None);
    assert_eq!(link.take(Offline), None);
    assert_eq!(link.take(CannotSave), Some(CannotSave));
    assert_eq!(link.worst, Some(CannotSave));
    // A new check starts again.
    let mut next = Answered::default();
    assert_eq!(next.take(Offline), Some(Offline));
}

/// The index entries and files of `prompts` (`(role, action, text)`), in the hashed path form
/// the live store publishes (`prompts/<role>/<action>/<sha256>.md`, #1105).
fn prompt_files(prompts: &[(&str, String, String)]) -> (Value, BTreeMap<String, Vec<u8>>) {
    let mut files = BTreeMap::new();
    let mut listed = json!({});
    for (role, action, text) in prompts {
        let bytes = text.as_bytes().to_vec();
        let sha256 = sha(&bytes);
        let path = format!("prompts/{role}/{action}/{sha256}.md");
        listed[format!("{role}/{action}")] =
            json!({"path": path, "sha256": sha256, "size": bytes.len(), "version": 1});
        files.insert(path, bytes);
    }
    (listed, files)
}

/// Saves `prompts` under `root` as an earlier daemon with `config` would have downloaded them.
fn save_prompts(
    root: &std::path::Path,
    p: &Publisher,
    config: &FlowStoreConfig,
    prompts: &[(&str, String, String)],
) {
    let (listed, files) = prompt_files(prompts);
    let index = p.publish_prompts(1, listed);
    let (address, keys) = (&config.address, config.keys.clone());
    let mut store = FlowStore::open(root, address, "production", keys);
    store.take_index(&index, None).unwrap();
    let wanted = store.choose().wanted_prompts;
    assert_eq!(wanted.len(), prompts.len(), "every prompt is listed");
    for w in wanted {
        store.take_prompt(&w, &files[&w.path]).unwrap();
    }
}

/// A daemon whose saved prompt store holds `prompts`, and a client of it.
async fn daemon_with_prompts(
    dir: &std::path::Path,
    prompts: &[(&str, String, String)],
) -> (crate::daemon::RunningDaemon, crate::Client) {
    let p = Publisher::new();
    let address = dir.join("gone/production");
    let config = p.config(&address.to_string_lossy());
    let root = tamma_core::StateRoot::open(&dir.join("state")).unwrap();
    save_prompts(&root.path().join("flows"), &p, &config, prompts);
    start_daemon(root, config, None).await
}

/// The bytes a reply takes on the wire, as the router frames it.
fn reply_bytes(result: &Value) -> usize {
    serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "result": result}))
        .unwrap()
        .len()
        + 1
}

/// The live store's prompts made the one-shot list 2.5 MB and the router refused it (#1115):
/// with 2000 prompts of 700 bytes each, every `config.prompts` page fits well inside one frame,
/// carries no prompt text, and the pages together list each prompt once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_of_thousands_of_prompts_lists_in_pages_that_fit_the_frame() {
    let dir = tempfile::tempdir().unwrap();
    let roles = tamma_threads::config::role_prompts::KNOWN_WIRE_ROLES;
    let prompts: Vec<(&str, String, String)> = (0..2000)
        .map(|i| {
            let role = roles[i % roles.len()];
            let text = format!("Prompt {i} for {{{{role}}}}. {}\n", "x".repeat(700));
            (role, format!("action-{i:04}"), text)
        })
        .collect();
    let text_bytes: usize = prompts.iter().map(|(_, _, t)| t.len()).sum();
    assert!(
        2 * text_bytes > tamma_core::MAX_FRAME_BYTES,
        "the fixture's text alone is more than one frame"
    );
    let (daemon, mut client) = daemon_with_prompts(dir.path(), &prompts).await;

    let mut seen = std::collections::BTreeSet::new();
    let (mut after, mut pages) = (None::<String>, 0);
    loop {
        let params = match &after {
            Some(a) => json!({"after": a}),
            None => json!({}),
        };
        let page = client.call("config.prompts", params).await.unwrap();
        pages += 1;
        let bytes = reply_bytes(&page);
        assert!(
            bytes < tamma_core::MAX_FRAME_BYTES / 2,
            "page {pages} is {bytes} bytes"
        );
        for entry in page["prompts"].as_array().unwrap() {
            assert!(
                entry.get("body").is_none() && entry.get("builtin_body").is_none(),
                "page {pages} carries prompt text"
            );
            assert!(entry["size"].as_u64().unwrap() > 700);
            assert!(seen.insert(entry["key"].as_str().unwrap().to_owned()));
        }
        match page["next_after"].as_str() {
            Some(next) => after = Some(next.to_owned()),
            None => break,
        }
        assert!(pages < 100, "paging ends");
    }
    assert_eq!(
        seen.len(),
        prompts.len(),
        "{} of {} listed",
        seen.len(),
        prompts.len()
    );
    assert!(pages > 1, "{pages} pages");
    daemon.shutdown().await;
}

/// `config.prompt` sends one prompt's text; a text too large to send as one reply is refused by
/// name, not cut off and not dropped by the router.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_prompt_comes_with_its_text_and_one_too_large_to_send_is_refused_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let small = "Write the tests for {{role}}.\n".to_owned();
    // Each control character is six bytes as JSON: 1.2 MB for the text.
    let huge = "\u{1}".repeat(200_000);
    let prompts = vec![
        ("tester", "write-tests".to_owned(), small.clone()),
        ("tester", "huge".to_owned(), huge),
    ];
    let (daemon, mut client) = daemon_with_prompts(dir.path(), &prompts).await;

    let one = client
        .call(
            "config.prompt",
            json!({"role": "tester", "action": "write-tests"}),
        )
        .await
        .unwrap();
    assert!(one["body"] == small.as_str(), "the text differs");
    assert!(one.get("builtin_body").is_none(), "one text only");
    assert_eq!(one["source"], "builtin");

    let err = client
        .call("config.prompt", json!({"role": "tester", "action": "huge"}))
        .await
        .unwrap_err();
    let crate::ClientError::Rpc(err) = err else {
        panic!("not a reply error")
    };
    assert_eq!(err.code, -32003, "frame too large");
    assert_eq!(err.data.unwrap()["code"], "PROMPT.TOO_LARGE");
    assert!(
        err.message.contains("tester/huge"),
        "the error names the prompt"
    );

    // The list still has both, with sizes and no text.
    let list = client.call("config.prompts", json!({})).await.unwrap();
    let sizes: Vec<u64> = list["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["size"].as_u64().unwrap())
        .collect();
    assert_eq!(sizes, [200_000, small.len() as u64]);
    assert!(list["next_after"].is_null());
    daemon.shutdown().await;
}

/// The store's refused and downloading keys come with the list. A signed index of nearly the
/// largest size this app reads, mostly long refused keys, with entries still downloading and
/// prompts saved, gives every `config.prompts` page inside one frame: the key sets come once,
/// on the first page, and that page's entries take what they leave.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_store_key_sets_and_every_page_fit_the_frame_with_the_largest_index() {
    let dir = tempfile::tempdir().unwrap();
    let roles = tamma_threads::config::role_prompts::KNOWN_WIRE_ROLES;
    // Saved prompts with names as long as a name may be: about 420 bytes each as list entries,
    // so 1000 of them are more than one page however much of it the key sets leave. Nothing
    // here depends on the platform: no path, folder or line ending is in a key or a text.
    let saved: Vec<(&str, String, String)> = (0..1000)
        .map(|i| {
            let role = roles[i % roles.len()];
            (
                role,
                format!("{i:04}-{}", "s".repeat(59)),
                format!("Prompt {i}.\n"),
            )
        })
        .collect();
    let (mut listed, files) = prompt_files(&saved);
    // Entries the index lists whose files never come: downloading.
    for i in 0..300 {
        let action = format!("{i:04}-{}", "d".repeat(59));
        let text = format!("Downloading {i}.\n");
        let sha256 = sha(text.as_bytes());
        listed[format!("tester/{action}")] = json!({
            "path": format!("prompts/tester/{action}/{sha256}.md"),
            "sha256": sha256, "size": text.len(), "version": 1,
        });
    }
    // Then refused entries, each little more than its long key, in batches of 50 (about 17 KiB
    // of signed index each): the last batch that keeps the index at least 4 KiB under the
    // largest this app reads, so it ends within about 21 KiB of it.
    let p = Publisher::new();
    let mut refused = 0;
    let index = loop {
        for _ in 0..50 {
            listed[format!("refused-{refused:06}-{}", "r".repeat(240))] = json!(0);
            refused += 1;
        }
        let index = p.publish_prompts(1, listed.clone());
        if index.len() > MAX_INDEX_BYTES - 4096 {
            // One batch too many: drop it again.
            for i in refused - 50..refused {
                listed
                    .as_object_mut()
                    .unwrap()
                    .remove(&format!("refused-{i:06}-{}", "r".repeat(240)));
            }
            refused -= 50;
            break p.publish_prompts(1, listed.clone());
        }
    };
    assert!(
        index.len() > MAX_INDEX_BYTES - 64 * 1024 && index.len() <= MAX_INDEX_BYTES,
        "the index is {} bytes",
        index.len()
    );

    let address = dir.path().join("gone/production");
    let config = p.config(&address.to_string_lossy());
    let root = tamma_core::StateRoot::open(&dir.path().join("state")).unwrap();
    let mut store = FlowStore::open(
        &root.path().join("flows"),
        &config.address,
        "production",
        config.keys.clone(),
    );
    store.take_index(&index, None).unwrap();
    let mut taken = 0;
    for w in store.choose().wanted_prompts {
        if let Some(bytes) = files.get(&w.path) {
            store.take_prompt(&w, bytes).unwrap();
            taken += 1;
        }
    }
    assert_eq!(taken, saved.len(), "the saved prompts are taken");
    drop(store);
    let (daemon, mut client) = start_daemon(root, config, None).await;

    let mut seen = std::collections::BTreeSet::new();
    let (mut after, mut pages, mut entry_bytes) = (None::<String>, 0, 0);
    loop {
        let params = match &after {
            Some(a) => json!({"after": a}),
            None => json!({}),
        };
        let page = client.call("config.prompts", params).await.unwrap();
        pages += 1;
        entry_bytes += page["prompts"].to_string().len();
        let bytes = reply_bytes(&page);
        assert!(
            bytes < tamma_core::MAX_FRAME_BYTES,
            "page {pages} is {bytes} bytes"
        );
        if pages == 1 {
            let count = |k: &str| page[k].as_array().map_or(0, Vec::len);
            assert_eq!(
                (count("refused"), count("downloading")),
                (refused, 300),
                "the first page carries both key sets"
            );
            assert!(
                bytes > tamma_core::MAX_FRAME_BYTES / 2,
                "page 1 is {bytes} bytes"
            );
        } else {
            assert!(
                page.get("refused").is_none() && page.get("downloading").is_none(),
                "page {pages} repeats the key sets"
            );
        }
        for entry in page["prompts"].as_array().unwrap() {
            assert!(seen.insert(entry["key"].as_str().unwrap().to_owned()));
        }
        match page["next_after"].as_str() {
            Some(next) => after = Some(next.to_owned()),
            None => break,
        }
        assert!(pages < 100, "paging ends");
    }
    assert!(seen.len() >= saved.len(), "{} listed", seen.len());
    // The entries alone are more than any one page may carry, so they must be paged.
    assert!(
        entry_bytes > tamma_core::MAX_FRAME_BYTES / 4,
        "{entry_bytes} bytes of entries"
    );
    assert!(pages > 1, "{pages} pages");
    daemon.shutdown().await;
}

/// #1116 review, M3: what a daemon start gives the workflows decides whether work waiting on a
/// turned-off flow may go on. The last good index saved here is used first, with no network;
/// a store that is in use but has none it can read (an address it cannot use, a saved index
/// signed by a key it no longer trusts) is published as having no index, so that work stays
/// waiting; and the next check that reads an index publishes it, with no restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_with_no_readable_index_is_published_as_none_until_a_check_reads_one() {
    let dir = tempfile::tempdir().unwrap();
    let wf = workflows(dir.path());
    // An address this app cannot use.
    let p = Publisher::new();
    let unusable = p.config("ftp://127.0.0.1/production/");
    assert!(Flows::open(&unusable, dir.path().join("flows"), wf.clone())
        .await
        .is_none());
    assert!(wf.shared_flows().no_index);
    assert_eq!(
        wf.shared_flows().never_asked,
        Some(tamma_workflows::devruns::FLOW_STORE_ADDRESS_UNUSABLE)
    );

    // A good check saves the index; a new daemon uses it before asking anything, even with
    // the store unreachable.
    let (server, p) = (Server::start(), Publisher::new());
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let config = p.config(&server.address);
    // Started again with a usable address: what it reads is published, and it is asked.
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    assert!(flows.await.unwrap().check().await);
    assert!(!wf.shared_flows().no_index);
    assert_eq!(wf.shared_flows().never_asked, None);
    wf.set_shared_flows(Default::default());
    *lock(&server.fail_unasked) = true;
    server.asked();
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    assert!(server.asked().is_empty(), "opening asks for nothing");
    assert!(!wf.shared_flows().no_index);
    assert_eq!(running(&wf), ["1.0.0"]);
    drop(flows);

    // The key changed: the saved index is no longer trusted, so none is readable.
    let next = Publisher::new();
    let config = next.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    assert!(wf.shared_flows().no_index);
    // The store still fails: still none.
    assert!(!flows.check().await);
    assert!(wf.shared_flows().no_index);
    // It answers with an index the new key signed: the next check publishes it.
    *lock(&server.fail_unasked) = false;
    let (index, files) = next.publish(2, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    assert!(flows.check().await);
    assert!(!wf.shared_flows().no_index);
    assert_eq!(running(&wf), ["1.0.0"]);
}

/// #1116 review: no HTTP client for the store means it is never asked in this session: it is
/// published as having no index, and why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_without_an_http_client_is_published_as_never_asked() {
    let dir = tempfile::tempdir().unwrap();
    let wf = workflows(dir.path());
    let (server, p) = (Server::start(), Publisher::new());
    let config = p.config(&server.address);
    let no_client = || Err("no TLS backend".to_owned());
    let flows = Flows::open_with(&config, dir.path().join("flows"), wf.clone(), no_client);
    assert!(flows.await.is_none());
    let published = wf.shared_flows();
    assert!(published.no_index);
    assert_eq!(
        published.never_asked,
        Some(tamma_workflows::devruns::FLOW_STORE_CLIENT_UNUSABLE)
    );
    assert!(server.asked().is_empty());
}

/// #1116 review: a connection coming back (a sign-in, hosted Lawh online) after a good check
/// checks the store at once, not at the next check due (about an hour away), and what it reads
/// is published. The waits are for what was published, never for a guess at how fast a runner
/// is: a check publishes the index before it downloads the version, so the version running is
/// what is waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_back_checks_the_store_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let wf = workflows(dir.path());
    let (server, p) = (Server::start(), Publisher::new());
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let config = p.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone());
    let flows = flows.await.unwrap();
    let (shutdown, connected) = (
        CancellationToken::new(),
        Arc::new(tokio::sync::Notify::new()),
    );
    let task = flows.start(shutdown.clone(), connected.clone());
    // The first check, at start, goes well: the next is due in about an hour.
    while running(&wf).is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(running(&wf), ["1.0.0"]);
    let (index, files) = p.publish(2, &["1.0.0", "2.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let reconnected = tokio::time::Instant::now();
    connected.notify_one();
    while running(&wf) != ["2.0.0"] {
        assert!(
            reconnected.elapsed() < FIRST_RETRY,
            "checked only when the next check was due, not on the reconnect"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel();
    task.await.unwrap();
}

/// #1116 review: after a failed check, a connection back does not ask the store again before
/// [`FIRST_RETRY`] has passed since it, however often it comes (a sign-in shown pending, polled
/// every second or two, once did); after that it checks at once. After a good check it checks
/// at once.
#[tokio::test(start_paused = true)]
async fn after_a_failure_a_connection_back_waits_for_the_first_retry() {
    let connected = tokio::sync::Notify::new();
    // Three failures in a row: the backoff alone is four first retries or more.
    let start = tokio::time::Instant::now();
    connected.notify_one();
    pause(wait_after(3, 0.0), 3, &connected).await;
    assert_eq!(start.elapsed(), FIRST_RETRY);

    let start = tokio::time::Instant::now();
    let late = async {
        tokio::time::sleep(FIRST_RETRY * 2).await;
        connected.notify_one();
    };
    tokio::join!(pause(wait_after(3, 0.0), 3, &connected), late);
    assert_eq!(start.elapsed(), FIRST_RETRY * 2);

    let start = tokio::time::Instant::now();
    connected.notify_one();
    pause(wait_after(0, 0.0), 0, &connected).await;
    assert_eq!(start.elapsed(), Duration::ZERO);

    // A wait already shorter than the floor (a run waits for prompts) is never made longer.
    let short = FIRST_RETRY / 4;
    let start = tokio::time::Instant::now();
    connected.notify_one();
    pause(short, 2, &connected).await;
    assert_eq!(start.elapsed(), short);
}

/// Review of #1124 (round 4 M2): a paired device's kept start whose record could not be read
/// when its flow came stays kept, and the next check of the store makes it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_start_whose_device_could_not_be_read_runs_at_the_next_check() {
    use tamma_workflows::prompt_wait::Asker;
    let dir = tempfile::tempdir().unwrap();
    let (server, p) = (Server::start(), Publisher::new());
    let (index, files) = p.publish(1, &["1.0.0"]);
    server.put("index.json", 200, None, &index);
    for (path, bytes) in &files {
        server.put(path, 200, None, bytes);
    }
    let wf = workflows(dir.path());
    let folder = dir.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    // The device's record cannot be read the first time it is asked about.
    let reads = Arc::new(Mutex::new(0_u32));
    let counted = reads.clone();
    wf.set_principal_check(Arc::new(move |principal: &str| -> Asker {
        crate::ipc::kept_start_allowed(principal, |_| {
            let mut n = lock(&counted);
            *n += 1;
            crate::ipc::DeviceCheck::Answer(if *n == 1 {
                Err(tamma_saqr::SaqrError::internal(
                    "the record could not be read",
                ))
            } else {
                Ok(true)
            })
        })
    }));
    let config = p.config(&server.address);
    let flows = Flows::open(&config, dir.path().join("flows"), wf.clone())
        .await
        .unwrap();
    let ask = json!({"flow_id": ONE, "project_id": "p", "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, "device:d-1").unwrap();
    assert_eq!(answer["held"], true, "reason: {}", answer["reason"]);

    let db = rusqlite::Connection::open(wf.config().dir.join("workflows.sqlite")).unwrap();
    let runs_and_kept = || {
        let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        (
            count("SELECT COUNT(*) FROM workflows WHERE definition_id = 'sample.one'"),
            count("SELECT COUNT(*) FROM held_flow_starts"),
        )
    };
    flows.check().await;
    assert_eq!(*lock(&reads), 1);
    assert_eq!(runs_and_kept(), (0, 1));
    // It waits on its asker: the next check comes within a minute (round 5 L3), not in an hour.
    assert!(wf.kept_start_waits_on_its_asker());
    let next = retry_wait(0, 1, 0.5, wf.waits_for_prompts(), wf.prompt_store_link());
    assert!(next <= FIRST_RETRY);
    flows.check().await;
    assert_eq!(*lock(&reads), 2);
    assert_eq!(runs_and_kept(), (1, 0));
    assert!(!wf.kept_start_waits_on_its_asker());
    flows.check().await;
    assert_eq!(runs_and_kept(), (1, 0));
}
