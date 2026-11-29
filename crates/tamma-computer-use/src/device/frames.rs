//! Frame metadata, the bounded latest-frame queue and pane geometry translation.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Device orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    Portrait,
    LandscapeLeft,
    LandscapeRight,
    PortraitUpsideDown,
}

/// Metadata carried by every frame. `timestamp_ms` is the capture time on the runtime clock
/// timeline (glass), so presentation minus capture is glass-to-glass latency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameMeta {
    /// The pinned device generation that produced the frame.
    pub generation: u64,
    pub seq: u64,
    pub orientation: Orientation,
    pub width: u32,
    pub height: u32,
    pub timestamp_ms: u64,
}

/// A frame reference; pixels travel on the session-scoped media stream, never command IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub meta: FrameMeta,
    pub bytes: usize,
}

/// Frame-rate and latency report.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameReport {
    pub generation: u64,
    pub received: u64,
    pub presented: u64,
    pub dropped_superseded: u64,
    pub dropped_stale: u64,
    pub queued: usize,
    pub presented_fps: f64,
    pub frame_age_ms: Option<u64>,
    pub glass_to_glass_p50_ms: Option<u64>,
    pub glass_to_glass_p95_ms: Option<u64>,
    /// Reported separately from local latency (remote Mac over SSH).
    pub link_latency_ms: Option<u64>,
    pub last: Option<FrameMeta>,
}

const RATE_WINDOW: usize = 240;

/// A bounded queue that keeps only the newest frames of the current generation and
/// orientation, dropping stale frames instead of blocking capture.
#[derive(Debug, Clone)]
pub struct LatestFrameQueue {
    capacity: usize,
    frames: VecDeque<Frame>,
    generation: u64,
    orientation: Orientation,
    received: u64,
    presented: u64,
    dropped_superseded: u64,
    dropped_stale: u64,
    last: Option<FrameMeta>,
    presented_at: VecDeque<u64>,
    latency: VecDeque<u64>,
}

impl LatestFrameQueue {
    pub fn new(capacity: usize, generation: u64, orientation: Orientation) -> Self {
        LatestFrameQueue {
            capacity: capacity.max(1),
            frames: VecDeque::new(),
            generation,
            orientation,
            received: 0,
            presented: 0,
            dropped_superseded: 0,
            dropped_stale: 0,
            last: None,
            presented_at: VecDeque::new(),
            latency: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Enqueues a frame; stale ones (old generation / orientation / out of order) are dropped.
    pub fn push(&mut self, frame: Frame) -> bool {
        self.received += 1;
        let newest_ts = self
            .frames
            .back()
            .map(|f| f.meta.timestamp_ms)
            .or(self.last.map(|m| m.timestamp_ms));
        let stale = frame.meta.generation != self.generation
            || frame.meta.orientation != self.orientation
            || newest_ts.is_some_and(|ts| frame.meta.timestamp_ms < ts);
        if stale {
            self.dropped_stale += 1;
            return false;
        }
        if self.frames.len() >= self.capacity {
            self.frames.pop_front();
            self.dropped_superseded += 1;
        }
        self.frames.push_back(frame);
        true
    }

    /// Presents the newest frame, discarding everything older.
    pub fn take_latest(&mut self, now_ms: u64) -> Option<FrameMeta> {
        let newest = self.frames.pop_back()?;
        self.dropped_superseded += self.frames.len() as u64;
        self.frames.clear();
        self.presented += 1;
        self.last = Some(newest.meta);
        push_bounded(&mut self.presented_at, now_ms);
        push_bounded(
            &mut self.latency,
            now_ms.saturating_sub(newest.meta.timestamp_ms),
        );
        Some(newest.meta)
    }

    /// Moves to a new generation / orientation; queued frames become stale.
    pub fn reset(&mut self, generation: u64, orientation: Orientation) {
        self.dropped_stale += self.frames.len() as u64;
        self.frames.clear();
        self.generation = generation;
        self.orientation = orientation;
    }

    pub fn report(&self, now_ms: u64, link_latency_ms: Option<u64>) -> FrameReport {
        let fps = match (self.presented_at.front(), self.presented_at.back()) {
            (Some(first), Some(last)) if self.presented_at.len() > 1 && last > first => {
                (self.presented_at.len() - 1) as f64 * 1000.0 / (last - first) as f64
            }
            _ => 0.0,
        };
        let mut sorted: Vec<u64> = self.latency.iter().copied().collect();
        sorted.sort_unstable();
        FrameReport {
            generation: self.generation,
            received: self.received,
            presented: self.presented,
            dropped_superseded: self.dropped_superseded,
            dropped_stale: self.dropped_stale,
            queued: self.frames.len(),
            presented_fps: (fps * 10.0).round() / 10.0,
            frame_age_ms: self.last.map(|m| now_ms.saturating_sub(m.timestamp_ms)),
            glass_to_glass_p50_ms: percentile(&sorted, 50),
            glass_to_glass_p95_ms: percentile(&sorted, 95),
            link_latency_ms,
            last: self.last,
        }
    }
}

fn push_bounded(q: &mut VecDeque<u64>, v: u64) {
    if q.len() >= RATE_WINDOW {
        q.pop_front();
    }
    q.push_back(v);
}

/// Nearest-rank percentile of a sorted slice.
pub fn percentile(sorted: &[u64], p: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (p * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// Current device geometry. `generation` bumps on rotation, replacement, disconnect, capture
/// denial and resume; input bound to an older generation is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Geometry {
    pub generation: u64,
    pub orientation: Orientation,
    pub width: u32,
    pub height: u32,
}

impl Geometry {
    /// Maps a point in an aspect-fit (letterboxed) pane to device coordinates.
    pub fn translate(&self, pane_w: u32, pane_h: u32, x: f64, y: f64) -> Option<(u32, u32)> {
        if pane_w == 0 || pane_h == 0 || self.width == 0 || self.height == 0 {
            return None;
        }
        let scale = (f64::from(pane_w) / f64::from(self.width))
            .min(f64::from(pane_h) / f64::from(self.height));
        let off_x = (f64::from(pane_w) - f64::from(self.width) * scale) / 2.0;
        let off_y = (f64::from(pane_h) - f64::from(self.height) * scale) / 2.0;
        let dx = (x - off_x) / scale;
        let dy = (y - off_y) / scale;
        if !(0.0..f64::from(self.width)).contains(&dx)
            || !(0.0..f64::from(self.height)).contains(&dy)
        {
            return None;
        }
        // Truncation is intended: the point lies inside the device rect.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some((dx as u32, dy as u32))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn frame(generation: u64, seq: u64, ts: u64, o: Orientation) -> Frame {
        Frame {
            meta: FrameMeta {
                generation,
                seq,
                orientation: o,
                width: 100,
                height: 200,
                timestamp_ms: ts,
            },
            bytes: 10,
        }
    }

    #[test]
    fn keeps_latest_and_drops_stale() {
        let mut q = LatestFrameQueue::new(2, 1, Orientation::Portrait);
        assert!(q.push(frame(1, 1, 10, Orientation::Portrait)));
        assert!(q.push(frame(1, 2, 20, Orientation::Portrait)));
        assert!(q.push(frame(1, 3, 30, Orientation::Portrait))); // evicts seq 1
        assert!(!q.push(frame(0, 4, 40, Orientation::Portrait))); // old generation
        assert!(!q.push(frame(1, 5, 5, Orientation::Portrait))); // out of order
        let m = q.take_latest(45).unwrap();
        assert_eq!(m.seq, 3);
        let r = q.report(50, None);
        assert_eq!(r.dropped_stale, 2);
        assert_eq!(r.dropped_superseded, 2);
        assert_eq!(r.glass_to_glass_p50_ms, Some(15));
        q.reset(1, Orientation::LandscapeLeft);
        assert!(!q.push(frame(1, 6, 60, Orientation::Portrait)));
    }

    #[test]
    fn letterbox_translation() {
        let g = Geometry {
            generation: 1,
            orientation: Orientation::Portrait,
            width: 100,
            height: 200,
        };
        // Pane 400x400: scale 2, x offset 100.
        assert_eq!(g.translate(400, 400, 200.0, 200.0), Some((50, 100)));
        assert_eq!(g.translate(400, 400, 50.0, 200.0), None);
        assert_eq!(percentile(&[1, 2, 3, 4], 95), Some(4));
    }
}
