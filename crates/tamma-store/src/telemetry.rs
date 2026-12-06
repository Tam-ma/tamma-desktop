//! Store resource telemetry (D2-6): file sizes, checkpoint status, event counts and append
//! throughput, plus explicit WAL checkpoint control for the daemon's self-healing engine.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tamma_core::Seq;

/// `PRAGMA wal_checkpoint(...)` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointMode {
    /// Copies as many frames as possible without blocking readers or the writer.
    Passive,
    /// Waits for readers, copies everything and blocks new writers meanwhile.
    Full,
    /// Like `Full`, then waits until readers move to the new WAL so it restarts from the top.
    Restart,
    /// Like `Restart`, then truncates the WAL file to zero bytes.
    Truncate,
}

impl CheckpointMode {
    pub(crate) fn pragma(self) -> &'static str {
        match self {
            CheckpointMode::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
            CheckpointMode::Full => "PRAGMA wal_checkpoint(FULL)",
            CheckpointMode::Restart => "PRAGMA wal_checkpoint(RESTART)",
            CheckpointMode::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
        }
    }
}

/// Result of one checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointReport {
    pub mode: CheckpointMode,
    /// `true` when a reader or writer prevented a complete checkpoint.
    pub busy: bool,
    pub log_frames: i64,
    pub checkpointed_frames: i64,
    pub wal_bytes_before: u64,
    pub wal_bytes_after: u64,
    pub elapsed_ms: u64,
    pub at: String,
}

/// Append throughput counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppendStats {
    pub appends_total: u64,
    pub events_total: u64,
    /// Events per second over the recent window.
    pub recent_events_per_sec: f64,
    pub recent_window_ms: u64,
    /// Slowest single append (writer-thread time) since open.
    pub max_append_ms: u64,
}

/// Structured store telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreTelemetry {
    pub store_id: String,
    pub head: Seq,
    pub event_count: u64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub shm_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    pub freelist_pages: u64,
    pub appends: AppendStats,
    pub last_checkpoint: Option<CheckpointReport>,
    pub writer_queue_capacity: usize,
}

/// How much the event history holds, for the Storage page. Bytes per family are the stored
/// payload lengths (what the family's events carry), not pages on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventStats {
    pub event_count: u64,
    /// Events recorded at or after each requested cutoff, in the order given.
    pub since: Vec<EventGrowth>,
    /// One row per event family (the first segment of the type), largest first.
    pub families: Vec<EventFamily>,
}

/// Events recorded since a cutoff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventGrowth {
    /// RFC 3339 cutoff (inclusive).
    pub cutoff: String,
    pub events: u64,
    pub payload_bytes: u64,
}

/// Events of one family (`PROVIDER_RUN`, `WORKFLOW`, …).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFamily {
    pub family: String,
    pub events: u64,
    pub payload_bytes: u64,
}

/// Live blobs by retention class.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUsage {
    pub required_count: u64,
    pub required_bytes: u64,
    pub expendable_count: u64,
    pub expendable_bytes: u64,
}

const WINDOW: Duration = Duration::from_secs(60);
const MAX_SAMPLES: usize = 4096;

/// Rolling counters updated by the writer path.
#[derive(Debug)]
pub(crate) struct StatsState {
    appends_total: u64,
    events_total: u64,
    max_append: Duration,
    recent: VecDeque<(Instant, u64)>,
}

impl Default for StatsState {
    fn default() -> Self {
        StatsState {
            appends_total: 0,
            events_total: 0,
            max_append: Duration::ZERO,
            recent: VecDeque::new(),
        }
    }
}

impl StatsState {
    pub(crate) fn record(&mut self, events: u64, took: Duration) {
        self.appends_total += 1;
        self.events_total += events;
        self.max_append = self.max_append.max(took);
        let now = Instant::now();
        if self.recent.len() >= MAX_SAMPLES {
            self.recent.pop_front();
        }
        self.recent.push_back((now, events));
        while self
            .recent
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > WINDOW)
        {
            self.recent.pop_front();
        }
    }

    pub(crate) fn snapshot(&self) -> AppendStats {
        let now = Instant::now();
        let recent: Vec<&(Instant, u64)> = self
            .recent
            .iter()
            .filter(|(t, _)| now.duration_since(*t) <= WINDOW)
            .collect();
        let events: u64 = recent.iter().map(|(_, n)| n).sum();
        let span = recent
            .first()
            .map_or(Duration::ZERO, |(t, _)| now.duration_since(*t))
            .max(Duration::from_millis(1));
        AppendStats {
            appends_total: self.appends_total,
            events_total: self.events_total,
            recent_events_per_sec: if events == 0 {
                0.0
            } else {
                (events as f64 / span.as_secs_f64() * 10.0).round() / 10.0
            },
            recent_window_ms: u64::try_from(span.as_millis()).unwrap_or(u64::MAX),
            max_append_ms: u64::try_from(self.max_append.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/rolling_stats.rs"]
mod rolling_stats;
