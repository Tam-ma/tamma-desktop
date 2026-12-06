//! Shared helpers for store B's integration tests.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::Value;
use tamma_context::{project_dir_name, thread_dir_name, ContextConfig, ThreadKey, TurnOutput};

/// Waits until the writer has finished everything queued before it, seals included: a read
/// goes through the same thread, after them.
pub async fn settle(store: &tamma_context::ContextStore) {
    let probe = tamma_context::ContextRef::parse("ctx:v1:_settle:t:none:0").unwrap();
    assert!(store.read(&probe).await.is_err());
}

pub fn ctx(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("context")
}

pub fn quick() -> ContextConfig {
    ContextConfig {
        batch_window: std::time::Duration::from_millis(5),
        ..Default::default()
    }
}

pub fn out(project: &str, thread: &str, data: Value) -> TurnOutput {
    let mut out = TurnOutput::new(Some(project), ThreadKey::thread(thread), data);
    out.turn_id = Some(format!("turn-{thread}"));
    out
}

pub fn project_path(ctx: &Path, project: &str) -> PathBuf {
    ctx.join(project_dir_name(project))
}

pub fn thread_path(ctx: &Path, project: &str, area: &str, thread: &str) -> PathBuf {
    project_path(ctx, project)
        .join(area)
        .join(thread_dir_name(&ThreadKey::thread(thread)))
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

/// The one live segment of a thread.
pub fn live_seg(ctx: &Path, project: &str, thread: &str) -> PathBuf {
    let segs = files(&thread_path(ctx, project, "live", thread));
    assert_eq!(segs.len(), 1, "{segs:?}");
    segs.into_iter().next().unwrap()
}

pub fn sealed(ctx: &Path, project: &str, thread: &str) -> Vec<PathBuf> {
    files(&thread_path(ctx, project, "sealed", thread))
}

pub fn index(ctx: &Path, project: &str) -> rusqlite::Connection {
    rusqlite::Connection::open(project_path(ctx, project).join("index.sqlite")).unwrap()
}

pub fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

pub fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Text of `len` bytes that compresses well but is not one repeated byte.
pub fn big_text(seed: &str, len: usize) -> String {
    let mut s = String::with_capacity(len + 16);
    let mut i = 0u64;
    while s.len() < len {
        s.push_str(&format!("{seed} line {i}\n"));
        i += 1;
    }
    s.truncate(len);
    s
}
