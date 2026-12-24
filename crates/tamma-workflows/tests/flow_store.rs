//! The saved flow store (#962 W0): which index is trusted, which version a run uses, and what
//! stays on disk. Every flow here is made up, and signed with a key made in the test.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use common::Harness;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_core::act_own;
use tamma_workflows::flow_store::{built_in_keys, Chosen, FlowStore, Notice, Refused, TrustedKey};
use tamma_workflows::flow_tooling::{MAX_INDEX_BYTES, MAX_VERSION_BYTES};
use tamma_workflows::ports::ChatReply;
use tamma_workflows::shared_flows::ENGINE_API_VERSION;

const ADDRESS: &str = "https://flows.example/production/";
const ONE: &str = "sample.one";
const TWO: &str = "sample.two";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn new_key() -> SigningKey {
    SigningKey::from_bytes(&Sha256::digest(uuid::Uuid::new_v4().as_bytes()).into())
}

fn flow(id: &str, version: &str) -> Value {
    json!({
        "id": id,
        "version": version,
        "requires": {"engine": ">=1"},
        "title": "Sample",
        "description": "A made-up flow for a test.",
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
    })
}

/// What a version for the next engine requires.
fn next_engine() -> Value {
    json!({"engine": format!(">={}", ENGINE_API_VERSION + 1)})
}

/// A change to a JSON document.
type Edit<'a> = &'a dyn Fn(&mut Value);

/// A store to publish into: versions, and the index that lists them.
struct Publisher {
    keys: Vec<(String, SigningKey)>,
    files: BTreeMap<String, Vec<u8>>,
    payload: Value,
}

impl Publisher {
    fn new() -> Publisher {
        Publisher {
            keys: vec![("test-a".into(), new_key())],
            files: BTreeMap::new(),
            payload: json!({"schema": "tamma.flow-index.v1", "target": "desktop",
                            "channel": "production", "seq": 5, "commit": "0", "flows": {}}),
        }
    }

    /// Lists `doc` with `requires` and makes it the active version.
    fn add(&mut self, id: &str, version: &str, doc: &Value, requires: Value) {
        self.add_bytes(id, version, serde_json::to_vec(doc).unwrap(), requires);
    }

    fn add_bytes(&mut self, id: &str, version: &str, bytes: Vec<u8>, requires: Value) {
        let path = format!("flows/{id}/{version}.json");
        let flows = &mut self.payload["flows"];
        flows[id]["source"] = json!("shared");
        flows[id]["active"] = json!(version);
        flows[id]["versions"][version] = json!({"path": path, "sha256": sha(&bytes),
            "size": bytes.len(), "requires": requires});
        self.files.insert(path, bytes);
    }

    fn with(flows: &[(&str, &str)]) -> Publisher {
        let mut p = Publisher::new();
        for (id, version) in flows {
            p.add(id, version, &flow(id, version), json!({"engine": ">=1"}));
        }
        p
    }

    fn seq(mut self, seq: u64) -> Publisher {
        self.payload["seq"] = json!(seq);
        self
    }

    fn trusted(&self) -> Vec<TrustedKey> {
        self.keys
            .iter()
            .map(|(id, key)| TrustedKey {
                key_id: id.clone(),
                public_key: key.verifying_key().to_bytes(),
            })
            .collect()
    }

    fn index(&self) -> Vec<u8> {
        signed(&self.payload, &self.keys)
    }
}

fn signed(payload: &Value, keys: &[(String, SigningKey)]) -> Vec<u8> {
    let payload = serde_json::to_vec(payload).unwrap();
    let covered = [b"tamma-flow-index.v1\n".as_slice(), &payload].concat();
    let signatures: Vec<Value> = keys
        .iter()
        .map(|(id, key)| {
            json!({"key_id": id, "sig": URL_SAFE_NO_PAD.encode(key.sign(&covered).to_bytes())})
        })
        .collect();
    serde_json::to_vec(&json!({"schema": "tamma.signed-flow-index.v1",
        "payload": URL_SAFE_NO_PAD.encode(&payload), "signatures": signatures}))
    .unwrap()
}

fn open(root: &Path, p: &Publisher) -> FlowStore {
    FlowStore::open(root, ADDRESS, "production", p.trusted())
}

/// Fetches all the store wants, as the daemon does.
fn fetch(store: &FlowStore, p: &Publisher) -> Chosen {
    loop {
        let chosen = store.choose();
        let Some(wanted) = chosen.wanted.first() else {
            return chosen;
        };
        store
            .take_version(wanted, &p.files[&wanted.path()])
            .unwrap();
    }
}

fn versions(chosen: &Chosen) -> Vec<String> {
    let flows = chosen.loaded.flows.iter();
    flows.map(|f| format!("{}@{}", f.id, f.version)).collect()
}

/// The one folder under `root`: the saved store.
fn saved(root: &Path) -> PathBuf {
    let dirs: Vec<_> = std::fs::read_dir(root).unwrap().collect();
    assert_eq!(dirs.len(), 1);
    dirs[0].as_ref().unwrap().path()
}

#[test]
fn a_signed_index_and_its_versions_are_used_also_after_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0"), (ONE, "1.1.0"), (TWO, "2.0.0")]);
    let mut store = open(root.path(), &p);
    let nothing = store.choose();
    assert!(nothing.loaded.no_index && nothing.loaded.flows.is_empty());
    store.take_index(&p.index(), None).unwrap();
    // Only the versions new runs use are wanted, and until they come their flows wait.
    let first = store.choose();
    let wanted: Vec<_> = first.wanted.iter().map(|w| w.path()).collect();
    assert_eq!(
        wanted,
        ["flows/sample.one/1.1.0.json", "flows/sample.two/2.0.0.json"]
    );
    assert_eq!(
        first.loaded.downloading,
        BTreeSet::from([ONE.into(), TWO.into()])
    );
    assert!(!first.loaded.no_index);
    assert_eq!(
        versions(&fetch(&store, &p)),
        ["sample.one@1.1.0", "sample.two@2.0.0"]
    );
    let again = open(root.path(), &p).choose();
    assert_eq!(versions(&again), ["sample.one@1.1.0", "sample.two@2.0.0"]);
    let file = &p.files["flows/sample.one/1.1.0.json"];
    assert_eq!(again.loaded.flows[0].sha256, sha(file));
}

#[test]
fn an_index_that_is_not_this_stores_or_not_signed_is_refused_and_changes_nothing() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    fetch(&store, &p);
    let edited = |edit: &dyn Fn(&mut Value)| {
        let mut payload = p.payload.clone();
        payload["seq"] = json!(9);
        edit(&mut payload);
        signed(&payload, &p.keys)
    };
    let envelope = |edit: &dyn Fn(&mut Value)| {
        let mut doc: Value = serde_json::from_slice(&p.index()).unwrap();
        edit(&mut doc);
        serde_json::to_vec(&doc).unwrap()
    };
    let other = [("test-a".to_owned(), new_key())];
    let unknown = [("test-z".to_owned(), p.keys[0].1.clone())];
    // A valid signature over the payload without the prefix that says what it is for.
    let bare = envelope(&|d| {
        let payload = URL_SAFE_NO_PAD
            .decode(d["payload"].as_str().unwrap())
            .unwrap();
        let sig = p.keys[0].1.sign(&payload).to_bytes();
        d["signatures"][0]["sig"] = json!(URL_SAFE_NO_PAD.encode(sig));
    });
    for (bytes, why) in [
        (b"not json".to_vec(), Refused::NotAnIndex),
        (
            envelope(&|d| d["payload"] = json!("!!")),
            Refused::NotAnIndex,
        ),
        (edited(&|d| d["seq"] = json!("9")), Refused::NotAnIndex),
        (edited(&|d| d["flows"] = json!([])), Refused::NotAnIndex),
        (
            vec![b' '; MAX_INDEX_BYTES + 1],
            Refused::TooLarge(MAX_INDEX_BYTES),
        ),
        (
            envelope(&|d| d["schema"] = json!("tamma.signed-flow-index.v2")),
            Refused::UnknownSchema,
        ),
        (
            edited(&|d| d["schema"] = json!("tamma.flow-index.v2")),
            Refused::UnknownSchema,
        ),
        (
            envelope(&|d| d["signatures"] = json!([])),
            Refused::Signature,
        ),
        (
            envelope(&|d| d["signatures"][0]["sig"] = json!("AAAA")),
            Refused::Signature,
        ),
        (signed(&p.payload, &other), Refused::Signature),
        (signed(&p.payload, &unknown), Refused::Signature),
        (bare, Refused::Signature),
        (
            edited(&|d| d["target"] = json!("lite")),
            Refused::OtherStore,
        ),
        (
            edited(&|d| d["channel"] = json!("staging")),
            Refused::OtherStore,
        ),
    ] {
        assert_eq!(store.take_index(&bytes, None), Err(why.clone()));
        assert_eq!(store.seq(), Some(5), "{why}");
        assert_eq!(versions(&store.choose()), ["sample.one@1.0.0"], "{why}");
    }
    assert_eq!(
        versions(&open(root.path(), &p).choose()),
        ["sample.one@1.0.0"]
    );
}

#[test]
fn either_built_in_key_is_enough_and_the_app_trusts_two() {
    let mut p = Publisher::with(&[(ONE, "1.0.0")]);
    p.keys.push(("test-b".into(), new_key()));
    let stranger = ("test-z".to_owned(), new_key());
    for keys in [
        vec![p.keys[0].clone()],
        vec![p.keys[1].clone()],
        p.keys.clone(),
        vec![stranger, p.keys[1].clone()],
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut store = open(root.path(), &p);
        store.take_index(&signed(&p.payload, &keys), None).unwrap();
    }
    // Only the first eight signatures are looked at.
    let strangers = |n: usize| {
        let mut keys = vec![("test-z".to_owned(), new_key()); n];
        keys.push(p.keys[0].clone());
        signed(&p.payload, &keys)
    };
    let root = tempfile::tempdir().unwrap();
    let mut store = open(root.path(), &p);
    let ninth = store.take_index(&strangers(8), None);
    assert_eq!(ninth, Err(Refused::Signature));
    store.take_index(&strangers(7), None).unwrap();
    let built_in = built_in_keys();
    assert_eq!(built_in.len(), 2);
    assert_ne!(built_in[0].public_key, built_in[1].public_key);
    for key in built_in {
        ed25519_dalek::VerifyingKey::from_bytes(&key.public_key).unwrap();
    }
}

#[test]
fn an_older_index_or_the_same_seq_with_other_content_is_refused_also_after_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let keys = p.keys.clone();
    let with_keys = |mut q: Publisher| {
        q.keys.clone_from(&keys);
        q.index()
    };
    let older = with_keys(Publisher::with(&[(ONE, "1.0.0")]).seq(4));
    let changed = with_keys(Publisher::with(&[(ONE, "1.0.1")]).seq(5));
    for _ in 0..2 {
        assert_eq!(
            store.take_index(&older, None),
            Err(Refused::Older { got: 4, trusted: 5 })
        );
        assert_eq!(store.take_index(&changed, None), Err(Refused::Changed(5)));
        // The same index again is fine, and so is a newer one.
        store.take_index(&p.index(), None).unwrap();
        store = open(root.path(), &p);
    }
    let newer = with_keys(Publisher::with(&[(ONE, "1.0.1")]).seq(6));
    store.take_index(&newer, None).unwrap();
    assert_eq!(store.seq(), Some(6));
}

#[test]
fn a_crash_between_the_two_writes_leaves_the_older_index_in_use() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    fetch(&store, &p);
    // `trusted.json` of seq 7 was written, `index.json` was not.
    let mut next = Publisher::with(&[(ONE, "1.0.0"), (ONE, "1.1.0")]).seq(7);
    next.keys.clone_from(&p.keys);
    let payload = serde_json::to_vec(&next.payload).unwrap();
    std::fs::write(
        saved(root.path()).join("trusted.json"),
        json!({"seq": 7, "sha256": sha(&payload)}).to_string(),
    )
    .unwrap();
    let mut store = open(root.path(), &p);
    assert_eq!(versions(&store.choose()), ["sample.one@1.0.0"]);
    // What was saved loads; what is fetched still may not go back.
    assert!(matches!(
        store.take_index(&p.index(), None),
        Err(Refused::Older { got: 5, trusted: 7 })
    ));
    store.take_index(&next.index(), None).unwrap();
    assert_eq!(versions(&fetch(&store, &next)), ["sample.one@1.1.0"]);
}

#[test]
fn a_missing_or_damaged_mark_is_taken_from_the_saved_index() {
    for damage in [
        None,
        Some("{"),
        Some("{\"seq\": 1}"),
        Some("{\"seq\": 1, \"sha256\": \"0\"}"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let p = Publisher::with(&[(ONE, "1.0.0")]);
        open(root.path(), &p).take_index(&p.index(), None).unwrap();
        let mark = saved(root.path()).join("trusted.json");
        match damage {
            None => std::fs::remove_file(&mark).unwrap(),
            Some(text) => std::fs::write(&mark, text).unwrap(),
        }
        let mut store = open(root.path(), &p);
        assert_eq!(store.seq(), Some(5));
        let mut older = Publisher::with(&[(ONE, "1.0.0")]).seq(4);
        older.keys.clone_from(&p.keys);
        assert!(matches!(
            store.take_index(&older.index(), None),
            Err(Refused::Older { .. })
        ));
        let mut changed = Publisher::with(&[(ONE, "1.0.1")]);
        changed.keys.clone_from(&p.keys);
        assert_eq!(
            store.take_index(&changed.index(), None),
            Err(Refused::Changed(5))
        );
    }
}

#[test]
fn a_damaged_index_gives_no_flows_and_the_floor_still_holds() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), Some("\"e1\"")).unwrap();
    fetch(&store, &p);
    assert_eq!(store.etag().as_deref(), Some("\"e1\""));
    std::fs::write(saved(root.path()).join("index.json"), b"{").unwrap();
    // What was loaded stays; only a new start has none.
    assert!(!store.reload());
    assert_eq!(versions(&store.choose()), ["sample.one@1.0.0"]);
    assert_eq!(store.etag(), None);
    let mut store = open(root.path(), &p);
    let chosen = store.choose();
    assert!(chosen.loaded.no_index && chosen.loaded.flows.is_empty());
    assert_eq!(store.etag(), None);
    let mut older = Publisher::with(&[(ONE, "1.0.0")]).seq(4);
    older.keys.clone_from(&p.keys);
    assert!(matches!(
        store.take_index(&older.index(), None),
        Err(Refused::Older { .. })
    ));
    store.take_index(&p.index(), None).unwrap();
    assert_eq!(versions(&store.choose()), ["sample.one@1.0.0"]);
}

#[test]
fn an_etag_is_used_only_with_the_index_it_came_with() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    assert_eq!(store.etag(), None);
    store.take_index(&p.index(), Some("\"e1\"")).unwrap();
    assert_eq!(open(root.path(), &p).etag().as_deref(), Some("\"e1\""));
    // With keys that no longer sign it, the saved index is not usable, so neither is its ETag.
    let other = Publisher::new();
    assert_eq!(open(root.path(), &other).etag(), None);
    // The next index came without one.
    let mut next = Publisher::with(&[(ONE, "1.0.1")]).seq(6);
    next.keys.clone_from(&p.keys);
    store.take_index(&next.index(), None).unwrap();
    assert_eq!(store.etag(), None);
}

#[test]
fn only_a_well_formed_etag_is_kept_and_sent() {
    let longest = format!("\"{}\"", "a".repeat(254));
    let too_long = format!("\"{}\"", "a".repeat(255));
    for (etag, usable) in [
        ("\"e1\"", true),
        ("W/\"e1\"", true),
        ("\"\"", true),
        ("\"!#~\"", true),
        (longest.as_str(), true),
        (too_long.as_str(), false),
        ("*", false),
        ("", false),
        ("\"", false),
        ("e1", false),
        ("\"e1", false),
        ("e1\"", false),
        ("w/\"e1\"", false),
        ("\"e1\", \"e2\"", false),
        ("\"e1\"\"e2\"", false),
        ("\"e 1\"", false),
        ("\"e\u{e9}\"", false),
        ("\"e\u{7f}\"", false),
        ("\"e\r\nx: y\"", false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let p = Publisher::with(&[(ONE, "1.0.0")]);
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), Some(etag)).unwrap();
        let file = saved(root.path()).join("index.etag.json");
        assert_eq!(file.exists(), usable, "{etag:?} is saved");
        let expected = usable.then_some(etag);
        assert_eq!(store.etag().as_deref(), expected, "{etag:?}");
        // One that is on disk all the same, beside the right index.
        let index = sha(&p.index());
        let on_disk = json!({"etag": etag, "index_sha256": index}).to_string();
        std::fs::write(&file, on_disk).unwrap();
        assert_eq!(store.etag().as_deref(), expected, "{etag:?} from disk");
        store.drop_etag();
        assert_eq!(open(root.path(), &p).etag(), None);
    }
}

#[test]
fn an_etag_that_cannot_be_saved_or_dropped_does_not_fail_the_index() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    // A folder where the file goes: neither written nor removed.
    let in_the_way = saved(root.path()).join("index.etag.json/x");
    std::fs::create_dir_all(&in_the_way).unwrap();
    let mut next = Publisher::with(&[(ONE, "1.0.1")]).seq(6);
    next.keys.clone_from(&p.keys);
    let _lock = act_own::test_lock();
    let (sink, seen) = act_own::collect();
    store.take_index(&next.index(), Some("\"e2\"")).unwrap();
    store.drop_etag();
    // An ETag that was never saved: nothing to remove, so no act.
    let nothing = tempfile::tempdir().unwrap();
    open(nothing.path(), &p).drop_etag();
    assert!(act_own::flush());
    drop(sink);
    assert!(in_the_way.exists());
    assert_eq!(store.etag(), None);
    // Both failures are recorded as failed: the save of the ETag, and its removal.
    let acts = seen.lock().unwrap().clone();
    let etag_file =
        serde_json::to_vec_pretty(&json!({"etag": "\"e2\"", "index_sha256": sha(&next.index())}));
    let failed = |ty: &str| {
        acts.iter()
            .filter(|a| a.event_type == ty && a.payload["status"] == "failed")
            .map(|a| a.payload["bytes"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        failed("ACT.STATE.WRITTEN"),
        [json!(etag_file.unwrap().len())],
        "{acts:?}"
    );
    assert_eq!(failed("ACT.STATE.REMOVED"), [Value::Null], "{acts:?}");
    let saved = open(root.path(), &p);
    assert_eq!(
        saved.choose().wanted[0].path(),
        "flows/sample.one/1.0.1.json"
    );
}

/// `enabled: false` is the person's switch: a version under it that fails to load leaves the
/// flow broken and still off, never back on the built-in path. Coding and debug read only
/// "turned off" to refuse new work (`devrun_start`), as the explicit-off devruns test pins.
#[test]
fn a_flow_turned_off_whose_version_fails_to_load_stays_off() {
    const CODING: &str = tamma_workflows::devruns::coding::LOCAL_WORKFLOW_ID;
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    p.add_bytes(CODING, "1.0.0", b"{".to_vec(), json!({"engine": ">=1"}));
    p.payload["flows"][CODING]["enabled"] = json!(false);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert!(versions(&chosen).is_empty());
    assert_eq!(
        chosen.loaded.broken(CODING).unwrap().reason,
        "this app can run none of its published versions"
    );
    assert!(chosen.loaded.is_turned_off(CODING));
    assert_eq!(
        chosen.loaded.turned_off,
        BTreeSet::from([CODING.to_owned()])
    );
}

/// `enabled` is read before anything else in an entry: an exact JSON `false` keeps the flow off
/// even when the rest of its entry is unusable (its `active` is not listed, or a path is not the
/// contract's). The string `"false"` is no switch: that entry is broken, and its switch is
/// recorded as unreadable (`switch_unreadable`), never as turned off: no one turned it off.
/// Coding and debug read that as held, like off (`garbled_switch`); every other flow is
/// broken, so off already.
#[test]
fn an_unusable_entry_that_says_false_is_off_and_one_that_says_the_string_is_broken_and_unreadable()
{
    const CODING: &str = tamma_workflows::devruns::coding::LOCAL_WORKFLOW_ID;
    const DEBUG: &str = tamma_workflows::devruns::debug::LOCAL_WORKFLOW_ID;
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::with(&[(CODING, "1.0.0"), (DEBUG, "1.0.0"), (ONE, "1.0.0")]);
    let flows = &mut p.payload["flows"];
    flows[CODING]["enabled"] = json!(false);
    flows[CODING]["active"] = json!("9.0.0");
    flows[DEBUG]["enabled"] = json!(false);
    flows[DEBUG]["versions"]["1.0.0"]["path"] = json!("elsewhere.json");
    flows[ONE]["enabled"] = json!("false");
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = store.choose();
    for id in [CODING, DEBUG, ONE] {
        assert_eq!(
            chosen.loaded.broken(id).unwrap().reason,
            "its entry in the flow index is not usable",
            "{id}"
        );
    }
    assert_eq!(
        chosen.loaded.turned_off,
        BTreeSet::from([CODING.to_owned(), DEBUG.to_owned()])
    );
    assert_eq!(
        chosen.loaded.switch_unreadable,
        BTreeSet::from([ONE.to_owned()])
    );
}

/// Main's ruling on #1116: a switch present but not a boolean (`"false"`, `"yes"`, `0`, `null`,
/// an object) is unreadable, for coding and debug as for any flow. A missing `enabled` is on,
/// and an entry broken in another way has a readable switch: neither is recorded. A valid
/// switch published later clears it.
#[test]
fn garbled_switch() {
    const UNUSABLE_ENTRY: &str = "its entry in the flow index is not usable";
    const CODING: &str = tamma_workflows::devruns::coding::LOCAL_WORKFLOW_ID;
    const DEBUG: &str = tamma_workflows::devruns::debug::LOCAL_WORKFLOW_ID;
    for garbled in [
        json!("false"),
        json!("yes"),
        json!(0),
        json!(null),
        json!({}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut p = Publisher::with(&[(CODING, "1.0.0"), (DEBUG, "1.0.0"), (ONE, "1.0.0")]);
        p.payload["flows"][CODING]["enabled"] = garbled.clone();
        // Broken another way, switch absent: not unreadable.
        p.payload["flows"][DEBUG]["active"] = json!("9.0.0");
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        let chosen = fetch(&store, &p);
        assert_eq!(
            chosen.loaded.switch_unreadable,
            BTreeSet::from([CODING.to_owned()]),
            "{garbled}"
        );
        assert!(chosen.loaded.turned_off.is_empty(), "{garbled}");
        assert_eq!(
            chosen.loaded.broken(CODING).map(|b| b.reason.as_str()),
            Some(UNUSABLE_ENTRY),
            "{garbled}"
        );
        assert!(chosen.loaded.broken(DEBUG).is_some(), "{garbled}");

        p.payload["seq"] = json!(p.payload["seq"].as_u64().unwrap() + 1);
        p.payload["flows"][CODING]["enabled"] = json!(true);
        store.take_index(&p.index(), None).unwrap();
        let chosen = fetch(&store, &p);
        assert!(chosen.loaded.switch_unreadable.is_empty(), "{garbled}");
        // The entry is usable again (what its version loads as is another matter).
        assert_ne!(
            chosen.loaded.broken(CODING).map(|b| b.reason.as_str()),
            Some(UNUSABLE_ENTRY),
            "{garbled}"
        );
    }
}

#[test]
fn a_version_that_is_not_text_gives_way_to_the_next_older_one() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::with(&[(ONE, "1.0.0")]);
    // One wrong byte inside the title: replaced by another character it would load.
    let mut bytes = serde_json::to_vec(&flow(ONE, "1.1.0")).unwrap();
    let title = bytes.windows(6).position(|w| w == b"Sample").unwrap();
    bytes[title] = 0xff;
    p.add_bytes(ONE, "1.1.0", bytes, json!({"engine": ">=1"}));
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert_eq!(versions(&chosen), ["sample.one@1.0.0"]);
    assert_eq!(chosen.skipped.len(), 1);
    assert_eq!(chosen.skipped[0].reason, "its file is not text");
}

#[test]
fn the_notice_tells_flows_that_have_not_come_from_flows_this_app_cannot_run() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let mut store = open(root.path(), &p);
    assert_eq!(store.choose().notice(), Some(Notice::Missing));
    store.take_index(&p.index(), None).unwrap();
    assert_eq!(store.choose().notice(), None, "the store has no flows");
    p.add(TWO, "1.0.0", &flow(TWO, "1.0.0"), next_engine());
    p.payload["seq"] = json!(6);
    store.take_index(&p.index(), None).unwrap();
    assert_eq!(store.choose().notice(), Some(Notice::Unusable));
    // One of them may still work once it is here.
    p.add(ONE, "1.0.0", &flow(ONE, "1.0.0"), json!({"engine": ">=1"}));
    p.payload["seq"] = json!(7);
    store.take_index(&p.index(), None).unwrap();
    assert_eq!(store.choose().notice(), Some(Notice::Missing));
    assert_eq!(fetch(&store, &p).notice(), None, "one flow runs");
}

#[test]
fn bytes_other_than_the_index_lists_hold_back_only_their_flow_and_never_an_older_version() {
    let root = tempfile::tempdir().unwrap();
    let p = Publisher::with(&[(ONE, "1.0.0"), (ONE, "1.1.0"), (TWO, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let wanted = store.choose().wanted;
    let good = &p.files[&wanted[0].path()];
    let mut same_size = good.clone();
    same_size[0] = b' ';
    for bytes in [&same_size[..], &good[1..], b""] {
        assert_eq!(
            store.take_version(&wanted[0], bytes),
            Err(Refused::WrongBytes)
        );
    }
    // The right bytes under another size than the index says are not what it lists.
    let mut q = Publisher::with(&[(ONE, "1.1.0")]);
    q.payload["flows"][ONE]["versions"]["1.1.0"]["size"] = json!(good.len() + 1);
    let other = tempfile::tempdir().unwrap();
    let mut sized = open(other.path(), &q);
    sized.take_index(&q.index(), None).unwrap();
    assert_eq!(
        sized.take_version(&sized.choose().wanted[0], good),
        Err(Refused::WrongBytes)
    );
    fetch(&store, &p);
    // Changed on disk later, the same.
    let file = saved(root.path()).join("flows/sample.one/1.1.0.json");
    for damage in [same_size, vec![b' '; MAX_VERSION_BYTES + 1]] {
        std::fs::write(&file, damage).unwrap();
        let chosen = open(root.path(), &p).choose();
        assert_eq!(versions(&chosen), ["sample.two@1.0.0"]);
        assert_eq!(chosen.loaded.downloading, BTreeSet::from([ONE.into()]));
        assert_eq!(chosen.wanted[0].path(), "flows/sample.one/1.1.0.json");
    }
}

#[test]
fn a_version_this_app_cannot_run_gives_way_to_the_next_older_one() {
    let newer = format!("it needs a newer engine than {ENGINE_API_VERSION}");
    let newer = newer.as_str();
    let one = json!({"engine": ">=1"});
    let good = flow(ONE, "1.1.0");
    let edited = |edit: &dyn Fn(&mut Value)| {
        let mut doc = good.clone();
        edit(&mut doc);
        doc
    };
    let starts = edited(&|d| d["requires"]["flows"] = json!({"sample.two": "^1.0"}));
    let misspelled = edited(&|d| d["triggers"] = json!({"project-opend": {}}));
    for (doc, requires, why) in [
        (&good, next_engine(), newer),
        (
            &good,
            json!({"engine": format!(">={ENGINE_API_VERSION}.1")}),
            newer,
        ),
        (&good, json!({"engine": "1"}), newer),
        (&good, json!({"engine": 1}), newer),
        (
            &good,
            json!({"engine": ">=1", "gateway": ">=1"}),
            "it requires something this app does not know",
        ),
        (
            &misspelled,
            one.clone(),
            "a trigger has a name that nothing fires",
        ),
        // Until a run can pin the flows it starts, the loader refuses a version that lists one.
        (
            &starts,
            one.clone(),
            "requires.flows lists a flow no step starts",
        ),
        (
            &flow(ONE, "1.0.9"),
            one.clone(),
            "its file holds another version",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut p = Publisher::with(&[(ONE, "1.0.0")]);
        p.add(ONE, "1.1.0", doc, requires);
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        let chosen = fetch(&store, &p);
        assert_eq!(versions(&chosen), ["sample.one@1.0.0"], "{why}");
        assert_eq!(chosen.skipped.len(), 1);
        assert_eq!(chosen.skipped[0].version.to_string(), "1.1.0");
        let reason = &chosen.skipped[0].reason;
        assert!(reason.contains(why), "{reason}");
    }
    // A requirement with more numbers that says no more is met, and so is none at all.
    for requires in [
        json!({"engine": format!(">={ENGINE_API_VERSION}.0.0")}),
        json!({"engine": ">=0.9"}),
        json!({}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut p = Publisher::new();
        p.add(ONE, "1.1.0", &good, requires);
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        assert_eq!(versions(&fetch(&store, &p)), ["sample.one@1.1.0"]);
    }
}

#[test]
fn nothing_newer_than_active_runs_and_a_flow_with_no_version_left_is_off() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::with(&[(ONE, "1.0.0"), (ONE, "1.1.0")]);
    p.payload["flows"][ONE]["active"] = json!("1.0.0");
    p.add(TWO, "1.0.0", &flow(TWO, "1.0.0"), next_engine());
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert_eq!(versions(&chosen), ["sample.one@1.0.0"]);
    let off = chosen.loaded.broken(TWO).unwrap();
    assert_eq!(
        off.reason,
        "this app can run none of its published versions"
    );
    assert_eq!(off.version.as_deref(), Some("1.0.0"));
}

#[test]
fn an_unusable_entry_is_only_that_flow() {
    let edits: [(&str, Edit<'_>); 9] = [
        ("a path outside", &|e| {
            e["versions"]["1.0.0"]["path"] = json!("../../x.json")
        }),
        ("another flow's path", &|e| {
            e["versions"]["1.0.0"]["path"] = json!("flows/sample.two/1.0.0.json")
        }),
        ("no hash", &|e| {
            e["versions"]["1.0.0"]["sha256"] = json!(null)
        }),
        ("no size", &|e| e["versions"]["1.0.0"]["size"] = json!("1")),
        ("no requires", &|e| {
            e["versions"]["1.0.0"]["requires"] = json!(null)
        }),
        ("no versions", &|e| e["versions"] = json!(null)),
        ("a version that is not one", &|e| {
            let v = e["versions"]["1.0.0"].clone();
            e["versions"]["1.0"] = v;
        }),
        ("active not listed", &|e| e["active"] = json!("3.0.0")),
        ("no active", &|e| e["active"] = json!(null)),
    ];
    for (what, edit) in edits {
        let root = tempfile::tempdir().unwrap();
        let mut p = Publisher::with(&[(ONE, "1.0.0"), (TWO, "1.0.0")]);
        edit(&mut p.payload["flows"][ONE]);
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        let chosen = fetch(&store, &p);
        assert_eq!(versions(&chosen), ["sample.two@1.0.0"], "{what}");
        let off = chosen.loaded.broken(ONE).unwrap();
        assert_eq!(
            off.reason, "its entry in the flow index is not usable",
            "{what}"
        );
    }
    // An id that is not one here is never asked for, nor joined to a path.
    for id in ["sample-note", "../../sample.x", "/sample.x"] {
        let root = tempfile::tempdir().unwrap();
        let p = Publisher::with(&[(id, "1.0.0"), (TWO, "1.0.0")]);
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        let wanted = store.choose().wanted;
        let wanted: Vec<_> = wanted.iter().map(|w| w.path()).collect();
        assert_eq!(wanted, ["flows/sample.two/1.0.0.json"], "{id}");
    }
}

#[test]
fn each_address_has_its_own_saved_set() {
    let root = tempfile::tempdir().unwrap();
    let mut test_store = Publisher::with(&[(ONE, "1.0.0")]).seq(900);
    test_store.payload["channel"] = json!("production");
    let mut folder = FlowStore::open(
        root.path(),
        "/tmp/store/production",
        "production",
        test_store.trusted(),
    );
    folder.take_index(&test_store.index(), None).unwrap();
    let mut real = open(root.path(), &test_store);
    assert_eq!(real.seq(), None);
    let mut p = Publisher::with(&[(ONE, "1.0.0")]);
    p.keys.clone_from(&test_store.keys);
    real.take_index(&p.index(), None).unwrap();
    assert_eq!(real.seq(), Some(5));
}

fn files(root: &Path) -> BTreeSet<String> {
    let flows = saved(root).join("flows");
    let mut out = BTreeSet::new();
    for dir in std::fs::read_dir(flows).unwrap().flatten() {
        for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
            let (id, name) = (dir.file_name(), file.file_name());
            out.insert(format!(
                "{}/{}",
                id.to_string_lossy(),
                name.to_string_lossy()
            ));
        }
    }
    out
}

#[test]
fn pruning_keeps_what_new_runs_and_unfinished_runs_use() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    fetch(&store, &p);
    for (seq, version) in [(6, "1.1.0"), (7, "1.2.0")] {
        p.add(ONE, version, &flow(ONE, version), json!({"engine": ">=1"}));
        p.payload["seq"] = json!(seq);
        store.take_index(&p.index(), None).unwrap();
        fetch(&store, &p);
    }
    // 1.3.0 has the right bytes but does not load: kept, or each check would fetch it again.
    let mut bad = flow(ONE, "1.3.0");
    bad["triggers"] = json!({"project-opend": {}});
    p.add(ONE, "1.3.0", &bad, json!({"engine": ">=1"}));
    p.payload["seq"] = json!(8);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert_eq!(versions(&chosen), ["sample.one@1.2.0"]);
    let running = BTreeSet::from([(ONE.to_owned(), "1.0.0".to_owned())]);
    store.prune(&chosen, &running);
    let kept = [
        "sample.one/1.0.0.json",
        "sample.one/1.2.0.json",
        "sample.one/1.3.0.json",
    ];
    assert_eq!(files(root.path()), kept.map(str::to_owned).into());
    store.prune(&chosen, &BTreeSet::new());
    let kept = ["sample.one/1.2.0.json", "sample.one/1.3.0.json"];
    assert_eq!(files(root.path()), kept.map(str::to_owned).into());
}

#[test]
fn a_start_says_why_there_is_no_flow_and_a_run_keeps_its_version_and_hash() {
    let root = tempfile::tempdir().unwrap();
    let h = Harness::new();
    let wf = h.open();
    let folder = h.base.join("project");
    std::fs::create_dir_all(&folder).unwrap();
    wf.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
    // The person's start: kept while its flow may still come.
    let start = |id: &str| {
        let ask = json!({"flow_id": id, "project_id": "proj", "trigger": "person-request",
                         "command_id": "ask-1"});
        wf.shared_flow_start(ask, "local:test").unwrap()
    };
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    wf.set_shared_flows(store.choose().loaded);
    // The store may still bring the flow: the start is kept, not refused.
    let not_fetched = start(ONE);
    assert_eq!(not_fetched["reason"], "flows_not_fetched");
    assert_eq!(not_fetched["held"], true);
    let held_id = not_fetched["held_id"].as_str().unwrap().to_owned();
    assert!(held_id.starts_with("held-"), "{held_id}");
    // Tamma's own start of the same flow is not kept: it says why, as before.
    let own = wf
        .shared_flow_run(
            json!({"flow_id": ONE, "project_id": "proj", "trigger": "person-request"}),
            "tamma:run-end",
        )
        .unwrap();
    assert_eq!(own["reason"], "flows_not_fetched");
    assert!(own.get("held").is_none(), "held: {}", own["held"]);
    store.take_index(&p.index(), None).unwrap();
    wf.set_shared_flows(store.choose().loaded);
    let waiting = start(ONE);
    assert_eq!(waiting["reason"], "flow_downloading");
    assert_eq!(
        (
            &waiting["skipped"],
            &waiting["held"],
            &waiting["workflow_id"]
        ),
        (&json!(true), &json!(true), &json!(null))
    );
    // The same ask again (its caller's same `command_id`) is the one kept.
    assert_eq!(waiting["held_id"], held_id.as_str());
    // The index does not list this one: it will not come, so nothing is kept.
    let absent = start(TWO);
    assert_eq!(absent["reason"], "flow_unavailable");
    assert!(absent.get("held").is_none(), "held: {}", absent["held"]);

    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let runs_of = |flow: &str| {
        let sql = "SELECT workflow_id FROM workflows WHERE definition_id = ?1";
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt.query_map([flow], |r| r.get::<_, String>(0)).unwrap();
        rows.map(Result::unwrap).collect::<Vec<_>>()
    };
    assert!(runs_of(ONE).is_empty());
    // The flow came: the kept start is made by itself, once for the two starts it kept.
    wf.set_shared_flows(fetch(&store, &p).loaded);
    let [id] = <[String; 1]>::try_from(runs_of(ONE)).unwrap();
    assert!(runs_of(TWO).is_empty());
    // Kept starts are made once: the next flows start nothing more.
    wf.set_shared_flows(fetch(&store, &p).loaded);
    assert_eq!(runs_of(ONE), std::slice::from_ref(&id));

    let row = |sql: &str| db.query_row(sql, [&id], |r| r.get::<_, String>(0)).unwrap();
    let params: Value =
        serde_json::from_str(&row("SELECT params FROM workflows WHERE workflow_id = ?1")).unwrap();
    assert_eq!(params["input"]["flow_version"], "1.0.0");
    let hash = sha(&p.files["flows/sample.one/1.0.0.json"]);
    assert_eq!(params["input"]["flow_sha256"], hash.as_str());
    for (status, used) in [
        ("running", true),
        ("waiting", true),
        ("escalated", true),
        ("completed", false),
        ("cancelled", false),
    ] {
        let set = "UPDATE workflows SET status = ?2 WHERE workflow_id = ?1";
        db.execute(set, [id.as_str(), status]).unwrap();
        let in_use = wf.flow_versions_in_use().unwrap();
        assert_eq!(
            in_use.contains(&(ONE.into(), "1.0.0".into())),
            used,
            "{status}"
        );
    }
}

#[test]
fn each_notice_is_said_once_until_a_flow_can_run_again() {
    let h = Harness::new();
    let wf = h.open();
    let both = [Notice::Missing, Notice::Unusable];
    for notice in both {
        assert!(!wf.say_flows(notice).unwrap(), "nobody has chatted yet");
    }
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Sure.".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 3,
    });
    let hello = json!({"text": "hello", "project_id": "proj"});
    wf.orc_chat(hello, "local:test").unwrap();
    for notice in both {
        assert!(wf.say_flows(notice).unwrap());
        assert!(!wf.say_flows(notice).unwrap());
    }
    drop(wf);
    let again = h.open();
    for notice in both {
        assert!(!again.say_flows(notice).unwrap(), "also after a restart");
    }
    // A flow ran in between, also when that was before a restart: each is told again, once.
    // Only a change is an event, not every check that finds a flow.
    again.flows_usable().unwrap();
    again.flows_usable().unwrap();
    let recovered = h.events_of("ORC.FLOWS.RECOVERED");
    assert_eq!(recovered, [json!({"notices": 2})]);
    drop(again);
    let later = h.open();
    for notice in both {
        assert!(later.say_flows(notice).unwrap());
        assert!(!later.say_flows(notice).unwrap());
    }
    let said = h.events_of("ORC.MESSAGE.APPENDED");
    for (kind, part) in [
        ("flows.missing", "I couldn't download"),
        ("flows.unusable", "If there's an update for Tamma"),
    ] {
        let said: Vec<_> = said.iter().filter(|m| m["kind"] == kind).collect();
        assert_eq!(said.len(), 2, "{kind}");
        for message in said {
            assert_eq!(message["projectId"], "proj");
            assert!(message["text"].as_str().unwrap().contains(part), "{kind}");
        }
    }
}

/// Flows loaded one by one from the signed store are still checked together for `load.leftovers`
/// cycles when `FlowStore::choose()` assembles the loaded set.
#[test]
fn a_cycle_between_two_flows_from_the_signed_store_is_refused() {
    let check_starting = |id: &str, target: &str| {
        let mut def = common::sample_check();
        def["id"] = json!(id);
        def["requires"]["flows"] = json!({ target: "^1.0" });
        def["stages"][2]["params"]["flow"] = json!(target);
        def
    };
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let req = json!({"engine": ">=2"});
    p.add(ONE, "1.0.0", &check_starting(ONE, TWO), req.clone());
    p.add(TWO, "1.0.0", &check_starting(TWO, ONE), req);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert!(
        chosen.loaded.flows.is_empty(),
        "cyclic flows must not load: {:?}",
        chosen
            .loaded
            .flows
            .iter()
            .map(|f| &f.id)
            .collect::<Vec<_>>()
    );
    for id in [ONE, TWO] {
        let broken = chosen
            .loaded
            .broken(id)
            .unwrap_or_else(|| panic!("{id} should be refused as a cycle"));
        assert!(
            broken.reason.contains("cycle"),
            "{id} unexpected reason: {}",
            broken.reason
        );
    }
}

/// `min_desktop` sits on the version entry beside `requires` (not inside it). The store picks
/// the newest listed version whose `min_desktop` is at or below the app's version, falling back
/// to `active` when no version fits; an entry without `min_desktop` counts as fitting only if it
/// is `active`.
#[test]
fn min_desktop_picks_newest_fitting_version_and_falls_back_to_active() {
    use tamma_workflows::shared_flows::FlowVersion;

    let ver = |s: &str| FlowVersion::try_from(s.to_owned()).unwrap();

    let mut p = Publisher::new();
    // Active stays at 1.0.0 (no `min_desktop`) for 0.1.69; 2.0.0 targets 0.1.70; 2.1.0 targets
    // 0.1.71; 3.0.0 is staged without `min_desktop` and is NOT active, so it must never be picked.
    p.add(ONE, "1.0.0", &flow(ONE, "1.0.0"), json!({"engine": ">=1"}));
    p.add(ONE, "2.0.0", &flow(ONE, "2.0.0"), json!({"engine": ">=1"}));
    p.add(ONE, "2.1.0", &flow(ONE, "2.1.0"), json!({"engine": ">=1"}));
    p.add(ONE, "3.0.0", &flow(ONE, "3.0.0"), json!({"engine": ">=1"}));
    p.payload["flows"][ONE]["active"] = json!("1.0.0");
    p.payload["flows"][ONE]["versions"]["2.0.0"]["min_desktop"] = json!("0.1.70");
    p.payload["flows"][ONE]["versions"]["2.1.0"]["min_desktop"] = json!("0.1.71");

    // 0.1.69: neither 2.0.0 nor 2.1.0 fits, and 3.0.0 has no min_desktop and isn't active -> 1.0.0
    let root69 = tempfile::tempdir().unwrap();
    let mut store69 = open(root69.path(), &p).with_app_version(ver("0.1.69"));
    store69.take_index(&p.index(), None).unwrap();
    let chosen69 = fetch(&store69, &p);
    assert_eq!(versions(&chosen69), vec![format!("{ONE}@1.0.0")]);
    // The versions passed over were for a newer app: not ones this app should have run.
    let newer: Vec<_> = chosen69
        .skipped
        .iter()
        .map(|s| (s.version.to_string(), s.for_newer_app))
        .collect();
    assert_eq!(
        newer,
        [("2.1.0".to_owned(), true), ("2.0.0".to_owned(), true)]
    );

    // 0.1.70: 2.0.0 fits, 2.1.0 does not, 3.0.0 has no min_desktop and isn't active -> 2.0.0
    let root70 = tempfile::tempdir().unwrap();
    let mut store70 = open(root70.path(), &p).with_app_version(ver("0.1.70"));
    store70.take_index(&p.index(), None).unwrap();
    let chosen70 = fetch(&store70, &p);
    assert_eq!(versions(&chosen70), vec![format!("{ONE}@2.0.0")]);

    // 0.1.71: 2.1.0 is the newest fitting version -> 2.1.0
    let root71 = tempfile::tempdir().unwrap();
    let mut store71 = open(root71.path(), &p).with_app_version(ver("0.1.71"));
    store71.take_index(&p.index(), None).unwrap();
    let chosen71 = fetch(&store71, &p);
    assert_eq!(versions(&chosen71), vec![format!("{ONE}@2.1.0")]);
}

/// A malformed `min_desktop` entry is skipped cleanly instead of failing the whole flow.
#[test]
fn malformed_min_desktop_is_skipped_and_falls_back_to_active() {
    use tamma_workflows::shared_flows::FlowVersion;

    let mut p = Publisher::new();
    p.add(ONE, "1.0.0", &flow(ONE, "1.0.0"), json!({"engine": ">=1"}));
    p.add(ONE, "2.0.0", &flow(ONE, "2.0.0"), json!({"engine": ">=1"}));
    p.payload["flows"][ONE]["active"] = json!("1.0.0");
    p.payload["flows"][ONE]["versions"]["2.0.0"]["min_desktop"] = json!("not-a-semver");

    let root = tempfile::tempdir().unwrap();
    let mut store =
        open(root.path(), &p).with_app_version(FlowVersion::try_from("0.1.70".to_owned()).unwrap());
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert_eq!(versions(&chosen), vec![format!("{ONE}@1.0.0")]);
    assert!(
        chosen.skipped.iter().any(|s| s.id == ONE
            && s.version.to_string() == "2.0.0"
            && s.reason.contains("min_desktop")
            && !s.for_newer_app),
        "{:?}",
        chosen.skipped
    );
}

/// `enabled`, the store's switch for a whole flow: `false` turns it off, `true` or none written
/// is on, and anything else makes the entry unusable. Off is not broken: its version is still
/// downloaded and loaded, a start runs nothing and says so, and the list shows why. Keys this
/// app does not know yet are not read.
#[test]
fn a_flow_the_store_turns_off_is_kept_and_listed_but_never_started() {
    const THREE: &str = "sample.three";
    const FOUR: &str = "sample.four";
    let root = tempfile::tempdir().unwrap();
    let h = Harness::new();
    let wf = h.open();
    let folder = h.base.join("project");
    std::fs::create_dir_all(&folder).unwrap();
    wf.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
    let start = |id: &str| {
        let ask = json!({"flow_id": id, "project_id": "proj", "trigger": "person-request"});
        wf.shared_flow_run(ask, "local:test").unwrap()
    };
    let mut p = Publisher::with(&[
        (ONE, "1.0.0"),
        (TWO, "1.0.0"),
        (THREE, "1.0.0"),
        (FOUR, "1.0.0"),
    ]);
    p.payload["flows"][ONE]["enabled"] = json!(false);
    p.payload["flows"][TWO]["enabled"] = json!(true);
    p.payload["flows"][TWO]["added_later"] = json!({"any": "thing"});
    p.payload["flows"][FOUR]["enabled"] = json!("false");
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert_eq!(
        versions(&chosen),
        ["sample.one@1.0.0", "sample.three@1.0.0", "sample.two@1.0.0"]
    );
    assert_eq!(chosen.loaded.turned_off, BTreeSet::from([ONE.to_owned()]));
    assert!(chosen.loaded.broken(ONE).is_none());
    assert_eq!(
        chosen.loaded.broken(FOUR).unwrap().reason,
        "its entry in the flow index is not usable"
    );
    wf.set_shared_flows(chosen.loaded);
    assert_eq!(
        start(ONE),
        json!({"flow_id": ONE, "skipped": true, "reason": "flow_turned_off", "turned_off": ONE,
               "why": "turned off in the flow store", "workflow_id": null})
    );
    for id in [TWO, THREE] {
        let started = start(id);
        assert_eq!(started["skipped"], false, "{id}: {started}");
    }
    let list = wf.workflow_list(json!({})).unwrap();
    let listed: Vec<&str> = list["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    assert!(
        !listed.contains(&ONE) && listed.contains(&TWO) && listed.contains(&THREE),
        "{listed:?}"
    );
    assert_eq!(
        list["unavailable"],
        json!([
            {"id": FOUR, "version": null, "reason": "flow_disabled",
             "text": "its entry in the flow index is not usable"},
            {"id": ONE, "version": "1.0.0", "reason": "flow_turned_off",
             "text": "turned off in the flow store"},
        ])
    );
    // Turned on again, the next start runs it.
    p.payload["flows"][ONE]["enabled"] = json!(true);
    let p = p.seq(6);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    assert!(chosen.loaded.turned_off.is_empty());
    wf.set_shared_flows(chosen.loaded);
    let started = start(ONE);
    assert_eq!(started["skipped"], false, "{started}");
}

// Prompts. The live production index (seq 96, 2026-12-23) lists every prompt in the hashed form
// STORE.md names; 0.1.70 took only the flat form, dropped all 403 without a log line, and told
// the person to go online. `LIVE_*` is one entry copied from that index, unchanged. Its text is
// not in this repository (prompts live only in Tam-ma/flows), so its bytes are never fetched here.

const LIVE_KEY: &str = "architect/_system";
const LIVE_PATH: &str =
    "prompts/architect/_system/f98eb676c24fd00c2ad153a640b8f43409b602066dc4b33b89454c1e57231f27.md";
const LIVE_SHA256: &str = "f98eb676c24fd00c2ad153a640b8f43409b602066dc4b33b89454c1e57231f27";
const LIVE_SIZE: u64 = 2380;

fn live_entry() -> Value {
    json!({"path": LIVE_PATH, "sha256": LIVE_SHA256, "size": LIVE_SIZE, "version": 5})
}

/// A made-up prompt text and its entry in `form` ("hashed" or "flat").
fn prompt_entry(key: &str, text: &[u8], form: &str) -> Value {
    let sha256 = sha(text);
    let path = match form {
        "hashed" => format!("prompts/{key}/{sha256}.md"),
        _ => format!("prompts/{key}.md"),
    };
    json!({"path": path, "sha256": sha256, "size": text.len(), "version": 1,
           "variables": ["items"]})
}

fn prompt_files(root: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                walk(&e.path(), base, out);
            } else {
                let rel = e.path().strip_prefix(base).unwrap().to_owned();
                out.insert(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = BTreeSet::new();
    let base = saved(root);
    walk(&base.join("prompts"), &base, &mut out);
    out
}

#[test]
fn prompt_entries_in_the_live_hashed_form_and_the_flat_form_are_taken() {
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let (plan, review) = (b"---\nversion: 1\n---\nPlan {{items}}.\n", b"Review it.\n");
    p.payload["prompts"] = json!({
        LIVE_KEY: live_entry(),
        "architect/plan-work": prompt_entry("architect/plan-work", plan, "hashed"),
        "senior_developer/code-review": prompt_entry("senior_developer/code-review", review, "flat"),
    });
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();

    let chosen = store.choose();
    assert!(
        chosen.refused_prompts.is_empty(),
        "{:?}",
        chosen.refused_prompts
    );
    assert_eq!(
        (chosen.prompts.listed, chosen.prompts.refused.len()),
        (3, 0)
    );
    let wanted: BTreeMap<_, _> = chosen
        .wanted_prompts
        .iter()
        .map(|w| (w.key.as_str(), w))
        .collect();
    // The live entry is wanted at the path the index names, with its sha256 and size.
    let live = wanted[LIVE_KEY];
    assert_eq!(live.path, LIVE_PATH);
    assert_eq!((live.sha256.as_str(), live.size), (LIVE_SHA256, LIVE_SIZE));
    assert_eq!(
        wanted["architect/plan-work"].path,
        format!("prompts/architect/plan-work/{}.md", sha(plan))
    );
    assert_eq!(
        wanted["senior_developer/code-review"].path,
        "prompts/senior_developer/code-review.md"
    );

    // Bytes other than the entry's are refused; the right ones load, in both forms.
    let plan_wanted = wanted["architect/plan-work"].clone();
    assert_eq!(
        store.take_prompt(&plan_wanted, b"other text"),
        Err(Refused::WrongBytes)
    );
    store.take_prompt(&plan_wanted, plan).unwrap();
    store
        .take_prompt(wanted["senior_developer/code-review"], review)
        .unwrap();
    let chosen = store.choose();
    let roles = chosen.prompts.to_role_map();
    assert_eq!(
        roles["roles/architect/plan-work"].as_bytes(),
        plan.as_slice()
    );
    assert_eq!(
        roles["roles/senior_developer/code-review"].as_bytes(),
        review.as_slice()
    );
    assert_eq!(
        chosen.prompts.prompts["architect/plan-work"].variables,
        ["items"]
    );
    assert_eq!(
        chosen.prompts.downloading,
        BTreeSet::from([LIVE_KEY.to_owned()])
    );

    // A new text of a prompt is a new object beside the old one; pruning keeps only the one in
    // use, and the flat file too.
    let plan2 = b"Plan {{items}} again.\n";
    p.payload["prompts"]["architect/plan-work"] =
        prompt_entry("architect/plan-work", plan2, "hashed");
    p.payload["seq"] = json!(6);
    store.take_index(&p.index(), None).unwrap();
    let wanted = store.choose().wanted_prompts;
    let next = wanted
        .iter()
        .find(|w| w.key == "architect/plan-work")
        .unwrap();
    store.take_prompt(next, plan2).unwrap();
    let chosen = store.choose();
    let old = format!("prompts/architect/plan-work/{}.md", sha(plan));
    let new = format!("prompts/architect/plan-work/{}.md", sha(plan2));
    let flat = "prompts/senior_developer/code-review.md".to_owned();
    assert_eq!(
        prompt_files(root.path()),
        BTreeSet::from([old, new.clone(), flat.clone()])
    );
    store.prune(&chosen, &BTreeSet::new());
    assert_eq!(prompt_files(root.path()), BTreeSet::from([new, flat]));

    // After a restart the same prompts load from disk.
    let again = open(root.path(), &p).choose();
    assert_eq!(again.prompts.to_role_map(), chosen.prompts.to_role_map());
}

#[test]
fn a_prompt_entry_whose_path_is_not_built_from_its_key_and_sha256_is_refused_with_its_reason() {
    use tamma_workflows::flow_store::PromptRefusal as R;
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let text = b"A prompt.\n";
    let good = sha(text);
    let other = sha(b"another text");
    let entry = |path: String| json!({"path": path, "sha256": good, "size": text.len()});
    p.payload["prompts"] = json!({
        "architect/ok": entry(format!("prompts/architect/ok/{good}.md")),
        // The path's sha256 is not the entry's.
        "architect/other-sha": entry(format!("prompts/architect/other-sha/{other}.md")),
        // The path's role or action is not the key's.
        "architect/role": entry(format!("prompts/developer/role/{good}.md")),
        "architect/action": entry(format!("prompts/architect/plan-work/{good}.md")),
        // Climbing out, extra segments, absolute or missing paths.
        "architect/dots": entry(format!("prompts/architect/../dots/{good}.md")),
        "architect/extra": entry(format!("prompts/architect/extra/more/{good}.md")),
        "architect/absolute": entry(format!("/prompts/architect/absolute/{good}.md")),
        "architect/no-md": entry(format!("prompts/architect/no-md/{good}")),
        "architect/no-path": {"sha256": good, "size": text.len()},
        // The key itself.
        "architect/sub/action": entry(format!("prompts/architect/sub/action/{good}.md")),
        "Architect/upper": entry(format!("prompts/Architect/upper/{good}.md")),
        "../escape": entry(format!("prompts/../escape/{good}.md")),
        // Names Windows keeps for devices, as role or action.
        "con/plan-work": entry(format!("prompts/con/plan-work/{good}.md")),
        "architect/nul": entry(format!("prompts/architect/nul/{good}.md")),
        "architect/com1": entry(format!("prompts/architect/com1/{good}.md")),
        "lpt9/review": entry(format!("prompts/lpt9/review/{good}.md")),
        // Only a single digit 1-9 makes a device name.
        "architect/com10": entry(format!("prompts/architect/com10/{good}.md")),
        "architect/lpt0": entry(format!("prompts/architect/lpt0/{good}.md")),
        // The other fields.
        "architect/upper-sha": {"path": format!("prompts/architect/upper-sha/{}.md",
                                good.to_uppercase()), "sha256": good.to_uppercase(), "size": 10},
        "architect/empty": {"path": format!("prompts/architect/empty/{good}.md"),
                            "sha256": good, "size": 0},
    });
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = store.choose();

    let refused: BTreeMap<_, _> = chosen
        .refused_prompts
        .iter()
        .map(|r| (r.key.as_str(), r.reason))
        .collect();
    let want = BTreeMap::from([
        ("../escape", R::Key),
        ("Architect/upper", R::Key),
        ("architect/absolute", R::Path),
        ("architect/com1", R::Key),
        ("architect/action", R::Path),
        ("architect/dots", R::Path),
        ("architect/empty", R::Size),
        ("architect/extra", R::Path),
        ("architect/no-md", R::Path),
        ("architect/no-path", R::Path),
        ("architect/nul", R::Key),
        ("architect/other-sha", R::Path),
        ("architect/role", R::Path),
        ("architect/sub/action", R::Key),
        ("architect/upper-sha", R::Sha256),
        ("con/plan-work", R::Key),
        ("lpt9/review", R::Key),
    ]);
    assert_eq!(refused, want);
    assert_eq!(
        (chosen.prompts.listed, chosen.prompts.refused.len()),
        (20, 17)
    );
    // Only the good one is wanted; a refused one is never downloaded or offered.
    let wanted: Vec<_> = chosen
        .wanted_prompts
        .iter()
        .map(|w| w.key.as_str())
        .collect();
    assert_eq!(
        wanted,
        ["architect/com10", "architect/lpt0", "architect/ok"]
    );
}

#[test]
fn prompts_that_are_not_an_object_are_one_refusal_and_a_missing_one_is_none() {
    use tamma_workflows::flow_store::PromptRefusal as R;
    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = store.choose();
    assert!(chosen.refused_prompts.is_empty());
    assert_eq!(
        (chosen.prompts.listed, chosen.prompts.refused.len()),
        (0, 0)
    );

    p.payload["prompts"] = json!([live_entry()]);
    p.payload["seq"] = json!(6);
    store.take_index(&p.index(), None).unwrap();
    let chosen = store.choose();
    let refused: Vec<_> = chosen
        .refused_prompts
        .iter()
        .map(|r| (r.key.as_str(), r.reason))
        .collect();
    assert_eq!(refused, [("*", R::NotAnObject)]);
    assert_eq!(chosen.prompts.refused, BTreeSet::from(["*".to_owned()]));
}

/// Each refused entry is logged by key and reason code, then one line with the count; never a
/// prompt's text or a file's bytes.
#[test]
fn refused_prompt_entries_are_logged_by_name_and_reason_with_a_count() {
    use std::sync::{Arc, Mutex};
    use tamma_workflows::flow_store::log_refused_prompts;

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let mut p = Publisher::new();
    let secret_text = b"THE PROMPT TEXT ITSELF\n";
    let mut flat_with_wrong_sha = prompt_entry("developer/implement", secret_text, "hashed");
    flat_with_wrong_sha["path"] =
        json!(format!("prompts/developer/implement/{}.md", sha(b"other")));
    p.payload["prompts"] = json!({
        LIVE_KEY: live_entry(),
        "developer/implement": flat_with_wrong_sha,
        "developer/../x": prompt_entry("developer/x", secret_text, "hashed"),
    });
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = store.choose();
    assert_eq!(
        (chosen.prompts.listed, chosen.prompts.refused.len()),
        (3, 2)
    );

    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let each: Vec<_> = chosen.refused_prompts.iter().collect();
        log_refused_prompts(&each, chosen.prompts.refused.len(), chosen.prompts.listed);
    });
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<_> = logs.lines().collect();
    assert_eq!(lines.len(), 3, "{logs}");
    let line = |key: &str| lines.iter().find(|l| l.contains(&format!("prompt={key} ")));
    assert!(
        line("developer/../x").is_some_and(|l| l.contains("reason=\"key_not_role_action\"")),
        "{logs}"
    );
    assert!(
        line("developer/implement")
            .is_some_and(|l| l.contains("reason=\"path_not_for_key_and_sha256\"")),
        "{logs}"
    );
    // The count comes last, once.
    assert!(
        lines[2].contains("refused=2") && lines[2].contains("listed=3"),
        "{logs}"
    );
    assert!(line(LIVE_KEY).is_none(), "{logs}");
    assert!(lines.iter().all(|l| l.contains("WARN")), "{logs}");
    assert!(!logs.contains("THE PROMPT TEXT"), "{logs}");
    assert!(!logs.contains(&sha(secret_text)), "{logs}");
}

/// A folder of the saved store that is a link is never followed by pruning, so nothing outside
/// the store is deleted, also one level deeper for the hashed prompt form.
#[cfg(unix)]
#[test]
fn pruning_never_follows_a_linked_folder() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("action")).unwrap();
    let kept = [
        outside.path().join("1.0.0.json"),
        outside.path().join("plan.md"),
        outside
            .path()
            .join("action")
            .join(format!("{}.md", sha(b"x"))),
    ];
    for file in &kept {
        std::fs::write(file, b"not the store's").unwrap();
    }
    let p = Publisher::with(&[(ONE, "1.0.0")]);
    let mut store = open(root.path(), &p);
    store.take_index(&p.index(), None).unwrap();
    let chosen = fetch(&store, &p);
    let saved = saved(root.path());
    std::fs::create_dir_all(saved.join("prompts")).unwrap();
    std::os::unix::fs::symlink(outside.path(), saved.join("prompts").join("linked")).unwrap();
    std::os::unix::fs::symlink(outside.path(), saved.join("flows").join("linked.flow")).unwrap();
    store.prune(&chosen, &BTreeSet::new());
    for file in &kept {
        assert!(file.exists(), "{}", file.display());
    }
    // What the store uses is still there.
    assert!(saved.join("flows").join(ONE).join("1.0.0.json").exists());
}

const OWN: &str = "sample.own";

/// What a flow whose starts are each their own run requires (`each_start_runs` is engine 2).
const OWN_REQUIRES: &str = ">=2";

/// A flow each start of which is its own run, with its own input.
fn own_run_flow(version: &str) -> Value {
    let mut doc = flow(OWN, version);
    doc["requires"]["engine"] = json!(OWN_REQUIRES);
    doc["triggers"] = json!({"person-request": {"each_start_runs": true}});
    doc
}

/// What the runs of `flow` were asked, in the order they started.
fn asked_of(h: &Harness, flow: &str) -> Vec<Value> {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT json_extract(params, '$.input.q') FROM workflows
             WHERE definition_id = ?1 ORDER BY rowid",
        )
        .unwrap();
    let rows = stmt
        .query_map([flow], |r| r.get::<_, Option<String>>(0))
        .unwrap();
    rows.map(|q| json!(q.unwrap())).collect()
}

/// The kept store flow starts, each row's columns in order, `held_id` first (no request id
/// reads as an empty one).
fn kept_rows(h: &Harness) -> Vec<Vec<String>> {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let mut stmt = db
        .prepare(
            "SELECT held_id, flow_id, project_id, trigger, COALESCE(request_id, ''), raw,
                    principal, held_at
             FROM held_flow_starts ORDER BY held_id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| (0..8).map(|i| r.get::<_, String>(i)).collect())
        .unwrap();
    rows.map(Result::unwrap).collect()
}

/// Review of #1124: starts the person made while the flow downloaded are kept in the database,
/// each on its own: each runs once when the flow comes, also across a restart, also when the
/// restart came after a start was made but before it was let go; a cancelled one never runs.
#[test]
fn kept_flow_starts_run_once_each_across_a_restart_and_a_cancelled_one_never() {
    let root = tempfile::tempdir().unwrap();
    let h = Harness::new();
    let folder = h.base.join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let opened = |h: &Harness| {
        let wf = h.open();
        let folder = folder.clone();
        wf.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(Some(folder.clone()))));
        wf
    };
    let mut p = Publisher::new();
    p.add(
        OWN,
        "1.0.0",
        &own_run_flow("1.0.0"),
        json!({"engine": OWN_REQUIRES}),
    );
    let mut store = open(root.path(), &p);
    let kept = |wf: &tamma_workflows::Workflows, q: &str| {
        let ask = json!({"flow_id": OWN, "project_id": "proj", "trigger": "person-request",
                         "input": {"q": q}});
        let answer = wf.shared_flow_start(ask, "local:test").unwrap();
        assert_eq!(answer["held"], true, "reason: {}", answer["reason"]);
        answer["held_id"].as_str().unwrap().to_owned()
    };

    let wf = opened(&h);
    wf.set_shared_flows(store.choose().loaded);
    let a = kept(&wf, "a");
    let b = kept(&wf, "b");
    let cancelled = kept(&wf, "c");
    assert_ne!(a, b);
    let answer = wf
        .workflow_cancel(json!({"workflow_id": cancelled}), "local:test")
        .unwrap();
    assert_eq!(answer["status"], "cancelled");
    let ids = |h: &Harness| -> BTreeSet<String> {
        kept_rows(h).into_iter().map(|r| r[0].clone()).collect()
    };
    assert_eq!(ids(&h), BTreeSet::from([a.clone(), b.clone()]));
    // A restart keeps them, and they are not made before the flow comes.
    drop(wf);
    let wf = opened(&h);
    wf.set_shared_flows(store.choose().loaded);
    store.take_index(&p.index(), None).unwrap();
    wf.set_shared_flows(store.choose().loaded);
    assert!(asked_of(&h, OWN).is_empty());
    assert_eq!(ids(&h), BTreeSet::from([a.clone(), b.clone()]));

    // The flow comes: each kept start runs once, in the order it was made.
    let before = kept_rows(&h);
    wf.set_shared_flows(fetch(&store, &p).loaded);
    assert_eq!(asked_of(&h, OWN), [json!("a"), json!("b")]);
    assert!(kept_rows(&h).is_empty());
    wf.set_shared_flows(fetch(&store, &p).loaded);
    assert_eq!(asked_of(&h, OWN), [json!("a"), json!("b")]);

    // A restart that came after the starts were made but before they were let go: made again,
    // they are the runs made before.
    drop(wf);
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for row in &before {
        db.execute(
            "INSERT INTO held_flow_starts
               (held_id, flow_id, project_id, trigger, request_id, raw, principal, held_at)
             VALUES (?1, ?2, ?3, ?4, NULLIF(?5, ''), ?6, ?7, ?8)",
            rusqlite::params_from_iter(row),
        )
        .unwrap();
    }
    let wf = opened(&h);
    wf.set_shared_flows(fetch(&store, &p).loaded);
    assert_eq!(asked_of(&h, OWN), [json!("a"), json!("b")]);
    assert!(kept_rows(&h).is_empty());
    // A kept start that was made is no longer one to cancel: the answer names its run.
    let made = wf
        .workflow_cancel(json!({"workflow_id": a}), "local:test")
        .unwrap_err();
    assert_eq!(
        made.stable_code(),
        Some(tamma_workflows::prompt_wait::HELD_START_STARTED)
    );
    let first: String = db
        .query_row(
            "SELECT workflow_id FROM workflows WHERE definition_id = ?1 ORDER BY rowid LIMIT 1",
            [OWN],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(made.data.as_ref().unwrap()["workflow_id"], json!(first));
}

/// The project the kept starts are for: an id no line's words could contain by chance.
const KEPT_PROJECT: &str = "shop-7f3a";

/// A store flow, kept, and the flow its store will bring; `folder`: the project has one.
struct Kept {
    h: Harness,
    _root: tempfile::TempDir,
    p: Publisher,
    store: FlowStore,
    folder: Option<PathBuf>,
}

impl Kept {
    fn new(folder: bool) -> Kept {
        let root = tempfile::tempdir().unwrap();
        let h = Harness::new();
        let folder = folder.then(|| {
            let folder = h.base.join("project");
            std::fs::create_dir_all(&folder).unwrap();
            folder
        });
        let mut p = Publisher::new();
        p.add(
            OWN,
            "1.0.0",
            &own_run_flow("1.0.0"),
            json!({"engine": OWN_REQUIRES}),
        );
        let mut store = open(root.path(), &p);
        store.take_index(&p.index(), None).unwrap();
        Kept {
            h,
            _root: root,
            p,
            store,
            folder,
        }
    }

    /// The app opened, the store's index here and the flow's file still downloading.
    fn opened(&self) -> tamma_workflows::Workflows {
        let wf = self.h.open();
        let folder = self.folder.clone();
        wf.set_registered_project_folder(std::sync::Arc::new(move |_| Ok(folder.clone())));
        wf.set_shared_flows(self.store.choose().loaded);
        wf
    }

    fn start(&self, wf: &tamma_workflows::Workflows, trigger: &str, q: &str) -> Value {
        let ask = json!({"flow_id": OWN, "project_id": KEPT_PROJECT, "trigger": trigger,
                         "input": {"q": q}});
        wf.shared_flow_start(ask, "local:test").unwrap()
    }

    fn arrive(&self, wf: &tamma_workflows::Workflows) {
        wf.set_shared_flows(fetch(&self.store, &self.p).loaded);
    }

    /// The lines said in the chat about kept starts, as `(kind, text)`.
    fn lines(&self) -> Vec<(String, String)> {
        self.h
            .events_of("ORC.MESSAGE.APPENDED")
            .into_iter()
            .filter(|p| {
                p["kind"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("flows.held"))
            })
            .map(|p| {
                (
                    p["kind"].as_str().unwrap().to_owned(),
                    p["text"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
}

/// Review of #1124: a kept start cancelled after the kept starts were read, before its turn
/// came, never runs; the cancel says it was cancelled.
#[test]
fn a_kept_start_cancelled_while_the_others_are_made_never_runs() {
    let k = Kept::new(true);
    let wf = k.opened();
    let a = k.start(&wf, "person-request", "a")["held_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = k.start(&wf, "person-request", "b")["held_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(a, b);
    let cancels = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (hook_wf, said) = (wf.clone(), cancels.clone());
    let (hook_a, hook_b) = (a.clone(), b.clone());
    wf.on_held_start_for_tests(std::sync::Arc::new(move |point: &str, id: &str| {
        // As the first is made, the other one (read already) is cancelled.
        if point == "before_start" && said.lock().unwrap().is_empty() {
            let other = if id == hook_a { &hook_b } else { &hook_a };
            let answer = hook_wf
                .workflow_cancel(json!({"workflow_id": other}), "local:test")
                .unwrap();
            said.lock().unwrap().push(answer["status"].clone());
        }
    }));
    k.arrive(&wf);
    assert_eq!(*cancels.lock().unwrap(), [json!("cancelled")]);
    // The first made is `a`, the older start.
    assert_eq!(asked_of(&k.h, OWN), [json!("a")]);
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
    assert_eq!(k.lines(), Vec::<(String, String)>::new());
}

/// Supervisor ruling on #1124: a kept start can be seen and cancelled the whole time it waits.
/// After a restart, asking again (the project opened) answers with every start kept for the
/// flow and project, and cancelling those means none runs when the flow comes.
#[test]
fn kept_starts_are_listed_and_cancelled_after_a_restart() {
    let k = Kept::new(true);
    let wf = k.opened();
    let first = k.start(&wf, "person-request", "a");
    assert_eq!(first["held"], true, "reason: {}", first["reason"]);
    let asked = first["held_id"].as_str().unwrap().to_owned();
    assert_eq!(first["held_ids"], json!([asked]));
    drop(wf);

    let wf = k.opened();
    let again = k.start(&wf, "project-opened", "a");
    assert_eq!(again["held"], true, "reason: {}", again["reason"]);
    let opened = again["held_id"].as_str().unwrap().to_owned();
    assert_ne!(opened, asked);
    assert_eq!(again["held_ids"], json!([asked, opened]));
    for id in [&asked, &opened] {
        let answer = wf
            .workflow_cancel(json!({"workflow_id": id}), "local:test")
            .unwrap();
        assert_eq!(answer["status"], "cancelled");
    }
    // Each cancel is recorded, by its ids only.
    let cancelled = k.h.events_of("WORKFLOW.HELD_START.CANCELLED");
    assert_eq!(
        cancelled,
        [
            json!({"heldId": asked, "flowId": OWN, "projectId": KEPT_PROJECT}),
            json!({"heldId": opened, "flowId": OWN, "projectId": KEPT_PROJECT}),
        ]
    );
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
    k.arrive(&wf);
    assert_eq!(asked_of(&k.h, OWN), Vec::<Value>::new());
    // Cancelled, it is not one to cancel again.
    let gone = wf
        .workflow_cancel(json!({"workflow_id": asked}), "local:test")
        .unwrap_err();
    assert_eq!(gone.code, tamma_core::ErrorCode::NotFound);
    assert_eq!(
        gone.stable_code(),
        Some(tamma_workflows::prompt_wait::HELD_START_GONE)
    );
}

/// Review of #1124: the flow arriving while a start is being kept (after the start found it
/// missing, before it was kept) still makes the start, once.
#[test]
fn a_flow_that_arrives_while_its_start_is_kept_still_starts_it() {
    let k = Kept::new(true);
    let wf = k.opened();
    let arrived = fetch(&k.store, &k.p).loaded;
    let (hook_wf, once) = (
        wf.clone(),
        std::sync::Arc::new(std::sync::Mutex::new(Some(arrived))),
    );
    wf.on_held_start_for_tests(std::sync::Arc::new(move |point: &str, _: &str| {
        if point == "before_hold" {
            if let Some(flows) = once.lock().unwrap().take() {
                hook_wf.set_shared_flows(flows);
            }
        }
    }));
    let answer = k.start(&wf, "person-request", "a");
    assert_eq!(answer["held"], false, "held_ids: {}", answer["held_ids"]);
    assert_eq!(answer["held_ids"], json!([]));
    // Its answer is the run it made (from its start's receipt), not a skip with no run.
    assert_eq!(answer["skipped"], false, "{answer}");
    let run = answer["workflow_id"].as_str().expect("the run it made");
    let status = wf.workflow_status(json!({"workflow_id": run})).unwrap();
    assert_eq!(status["definition_id"], OWN, "{status}");
    assert!(answer["held_id"].as_str().is_some(), "{answer}");
    assert_eq!(asked_of(&k.h, OWN), [json!("a")]);
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
    k.arrive(&wf);
    assert_eq!(asked_of(&k.h, OWN), [json!("a")]);
}

/// Review of #1124: a kept start that ends without a run says why in its project's chat, one
/// line by its reason, with no ids or paths (failed); one whose project is gone says nothing,
/// and makes no chat for that project (L7).
#[test]
fn a_kept_start_that_ends_without_a_run_says_why() {
    use tamma_workflows::prompt_wait::HeldStartEnd;
    let line = |end: HeldStartEnd| (end.kind().to_owned(), end.text().to_owned());

    // Its project is no longer on this computer: let go, and only logged.
    let k = Kept::new(false);
    let wf = k.opened();
    k.start(&wf, "person-request", "a");
    k.arrive(&wf);
    assert_eq!(asked_of(&k.h, OWN), Vec::<Value>::new());
    assert_eq!(k.lines(), Vec::<(String, String)>::new());
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
    let db = rusqlite::Connection::open(k.h.config().dir.join("workflows.sqlite")).unwrap();
    for table in ["orc_state", "orc_messages"] {
        let rows: i64 = db
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE project_id = ?1"),
                [KEPT_PROJECT],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }

    // Failed: the start itself failed.
    let k = Kept::new(true);
    let wf = k.opened();
    k.start(&wf, "person-request", "a");
    k.h.faults.arm("flows.held_start", 1);
    k.arrive(&wf);
    assert_eq!(k.h.faults.remaining("flows.held_start"), 0);
    assert_eq!(asked_of(&k.h, OWN), Vec::<Value>::new());
    assert_eq!(k.lines(), [line(HeldStartEnd::Failed)]);
    // Neither the kept start's id nor the project's id is in what the person reads.
    let kept = k.h.events_of("WORKFLOW.HELD_START.KEPT");
    let id = kept[0]["heldId"].as_str().unwrap();
    let lines = k.lines();
    assert!(!lines[0].1.contains(id) && !lines[0].1.contains(KEPT_PROJECT));
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
}

/// Review of #1124 (L10): starts of a flow whose every start is its own run are kept each on
/// its own, the same input or not: two asks are two starts, and two runs. Only the caller's
/// same `command_id` again is the one start kept.
#[test]
fn two_same_asks_of_a_flow_whose_starts_are_each_their_own_run_stay_two() {
    let k = Kept::new(true);
    let wf = k.opened();
    let held = |answer: Value| answer["held_id"].as_str().unwrap().to_owned();
    let first = held(k.start(&wf, "person-request", "a"));
    let second = held(k.start(&wf, "person-request", "a"));
    assert_ne!(first, second);
    let ask = json!({"flow_id": OWN, "project_id": KEPT_PROJECT, "trigger": "person-request",
                     "input": {"q": "b"}, "command_id": "ask-b"});
    let b = held(wf.shared_flow_start(ask.clone(), "local:test").unwrap());
    assert_eq!(held(wf.shared_flow_start(ask, "local:test").unwrap()), b);
    assert_eq!(kept_rows(&k.h).len(), 3);
    k.arrive(&wf);
    assert_eq!(asked_of(&k.h, OWN), [json!("a"), json!("a"), json!("b")]);
    assert_eq!(kept_rows(&k.h), Vec::<Vec<String>>::new());
}
