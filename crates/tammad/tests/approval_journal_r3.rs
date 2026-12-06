//! Review round 3 of #578: the approval journal, through a real daemon and a real store.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Home;
use tamma_core::Seq;
use tamma_store::{EventQuery, Store, StoreConfig};

fn journal_path(home: &Home) -> std::path::PathBuf {
    home.root
        .path()
        .join("journal")
        .join("approval-records.jsonl")
}

/// A journal a killed daemon left behind: `count` records, none marked done.
fn seed_journal(home: &Home, marker: &str, count: usize) {
    let path = journal_path(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut text = String::new();
    for i in 0..count {
        text.push_str(
            &serde_json::json!({
                "s": i,
                "r": {
                    "event_type": "PROVIDER_RUN.TURN.STREAMED",
                    "payload": {"marker": marker, "i": i},
                    "tags": [],
                },
            })
            .to_string(),
        );
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();
}

/// How many events in the store at `home` carry `marker`.
fn stored_with(home: &Home, marker: &str) -> usize {
    let store = Store::open(&home.root, StoreConfig::default()).unwrap();
    let mut after = Seq::ZERO;
    let mut found = 0;
    loop {
        let page = store.read_page(&EventQuery::after(after)).unwrap();
        let Some(last) = page.events.last() else {
            break;
        };
        after = last.seq;
        found += page
            .events
            .iter()
            .filter(|e| e.payload["marker"] == marker)
            .count();
    }
    store.shutdown();
    found
}

/// Item 2. The daemon's own shutdown flushes the approval writer before it closes the store.
/// The daemon starts on a journal with a backlog and is stopped at once: every record must be
/// in the store, and the journal empty, when it has stopped. A shutdown that skips
/// `flush_store` closes the store under the writer: records are refused and stay in the
/// journal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f13_the_daemons_shutdown_writes_the_queued_records_before_the_store_closes() {
    const BACKLOG: usize = 3000;
    let home = Home::new();
    seed_journal(&home, "r3-flush", BACKLOG);
    let daemon = home.start().await;
    daemon.shutdown().await;
    assert_eq!(
        stored_with(&home, "r3-flush"),
        BACKLOG,
        "records in the store"
    );
    let left = std::fs::read_to_string(journal_path(&home)).unwrap();
    assert!(
        left.is_empty(),
        "records still in the journal: {} bytes",
        left.len()
    );
}

/// F3. A record that reached the store but was not marked done (the kill came between the two)
/// is replayed at the next start, and the store takes it again: the append has no command
/// identity, so nothing recognises it. One answered approval becomes two audit records.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f3_a_replayed_record_that_is_already_in_the_store_is_not_stored_twice() {
    let home = Home::new();
    seed_journal(&home, "r3-dup", 1);
    let daemon = home.start().await;
    daemon.shutdown().await;
    assert_eq!(stored_with(&home, "r3-dup"), 1, "the first replay");
    // What a kill between the store write and the done mark leaves: the same line again.
    seed_journal(&home, "r3-dup", 1);
    let daemon = home.start().await;
    daemon.shutdown().await;
    assert_eq!(
        stored_with(&home, "r3-dup"),
        1,
        "the record was stored once before the kill"
    );
}
