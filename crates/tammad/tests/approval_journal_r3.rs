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

/// The records a journal still holds open (journaled, not marked done) that carry `marker`.
fn open_in_journal(home: &Home, marker: &str) -> usize {
    let text = std::fs::read_to_string(journal_path(home)).unwrap_or_default();
    let mut open = std::collections::BTreeMap::new();
    for line in text.lines() {
        let Ok(line) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(done) = line["d"].as_u64() {
            open.remove(&done);
        } else if let Some(seq) = line["s"].as_u64() {
            if line["r"]["payload"]["marker"] == marker {
                open.insert(seq, ());
            }
        }
    }
    open.len()
}

/// Item 2, and round 4's bounded flush. The daemon's shutdown flushes the approval writer
/// before it closes the store, for at most about two seconds. The daemon starts on a journal
/// with a backlog and is stopped at once: every record is then in the store or still open in
/// the journal (never lost), and the starts after it store the rest, each once. A shutdown that
/// skips `flush_store` closes the store under the writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f13_the_daemons_shutdown_writes_the_queued_records_before_the_store_closes() {
    const BACKLOG: usize = 3000;
    let home = Home::new();
    seed_journal(&home, "r3-flush", BACKLOG);
    let daemon = home.start().await;
    daemon.shutdown().await;
    let mut stored = stored_with(&home, "r3-flush");
    let mut open = open_in_journal(&home, "r3-flush");
    assert!(
        stored > 0,
        "the first shutdown stored nothing ({stored} stored, {open} open)"
    );
    assert_eq!(
        stored + open,
        BACKLOG,
        "after start 1: {stored} in the store and {open} open in the journal"
    );
    // Keep restarting while the open count strictly goes down; fail immediately if any restart
    // loses records or makes no progress.
    let mut restart = 1usize;
    while open > 0 {
        restart += 1;
        let prev_open = open;
        let daemon = home.start().await;
        daemon.shutdown().await;
        stored = stored_with(&home, "r3-flush");
        open = open_in_journal(&home, "r3-flush");
        assert_eq!(
            stored + open,
            BACKLOG,
            "after restart {restart}: {stored} in the store and {open} open in the journal"
        );
        assert!(
            open < prev_open,
            "restart {restart} made no progress: {stored} in the store and {open} open in the journal (was {prev_open} open)"
        );
    }
    assert_eq!(
        stored, BACKLOG,
        "records in the store after {restart} starts ({stored} stored, {open} open)"
    );
    assert_eq!(
        open, 0,
        "records still open after {restart} starts ({stored} stored, {open} open)"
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
