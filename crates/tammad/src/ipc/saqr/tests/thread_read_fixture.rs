//! Pins the `thread.read` reply a paired phone receives to the fixture the Android decoder tests
//! read, so a change to the server's field types fails here before it silently breaks a client.
//! Regenerate after an intended wire change with `TAMMA_BLESS_FIXTURES=1 cargo test -p tammad
//! thread_read_reply_matches_the_mobile_fixture`.

use serde_json::{json, Value};
use std::path::PathBuf;

const FIXED_TIME: &str = "2026-01-01T00:00:00.000Z";

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../apps/android/core/domain/src/test/resources/fixtures/saqr/thread_read_reply.json",
    )
}

/// Replaces generated ids and timestamps with stable text while keeping every value's JSON type,
/// which is what the clients decode against.
fn stabilize(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                match v {
                    Value::String(s) if key.ends_with("_at") => *s = FIXED_TIME.into(),
                    Value::String(s) if key.ends_with("_id") => *s = format!("<{key}>"),
                    _ => stabilize(v),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(stabilize),
        _ => {}
    }
}

#[tokio::test]
async fn thread_read_reply_matches_the_mobile_fixture() {
    use super::super::{ServerState, StoreExecutor};
    use std::sync::{Arc, OnceLock};
    use tamma_saqr::{CommandExecutor, Origin, RemoteCommand};

    let dir = tempfile::tempdir().unwrap();
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let store = tamma_store::Store::open(&root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store.clone(),
        root.clone(),
        tokio_util::sync::CancellationToken::new(),
        std::time::Duration::from_secs(1),
    );
    let threads = Arc::new(
        tamma_threads::Threads::open(
            tamma_threads::ThreadsConfig::for_state_root(&root),
            tamma_threads::null_sink(),
        )
        .unwrap(),
    );
    state.threads = Some(threads.clone());
    let state = Arc::new(state);
    let cell = Arc::new(OnceLock::new());
    cell.set(Arc::downgrade(&state)).unwrap();
    let executor = StoreExecutor(store, cell);

    let thread_id = threads
        .call(
            "thread.create",
            "desktop",
            json!({"title":"Fixture thread"}),
        )
        .unwrap()["thread_id"]
        .as_str()
        .unwrap()
        .to_owned();
    threads
        .call(
            "thread.send",
            "desktop",
            json!({"thread_id":thread_id, "text":"Run the tests"}),
        )
        .unwrap();
    let database = rusqlite::Connection::open(root.path().join("threads/threads.sqlite")).unwrap();
    database
        .execute(
            "INSERT INTO thread_outputs (thread_id, attempt_id, kind, payload, created_at) VALUES (?1, NULL, 'summary', ?2, ?3)",
            rusqlite::params![thread_id, json!({"text":"Tests passed"}).to_string(), FIXED_TIME],
        )
        .unwrap();

    let mut reply = executor
        .execute(&RemoteCommand {
            device_id: "fixture-device".into(),
            device_label: "Fixture phone".into(),
            command_id: tamma_core::CommandId::generate().to_string(),
            method: "thread.read".into(),
            params: json!({"thread_id":thread_id}),
            origin: Origin::Held,
            generation: 1,
        })
        .unwrap();
    // The bug this guards: the database row id goes out as a JSON number, not a string.
    assert!(reply["outputs"][0]["output_id"].is_u64(), "{reply}");
    stabilize(&mut reply);

    let path = fixture_path();
    let rendered = serde_json::to_string_pretty(&reply).unwrap() + "\n";
    if std::env::var_os("TAMMA_BLESS_FIXTURES").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &rendered).unwrap();
    }
    let pinned: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        reply,
        pinned,
        "thread.read changed shape; if intended, rerun with TAMMA_BLESS_FIXTURES=1 and update the mobile decoders"
    );
}
