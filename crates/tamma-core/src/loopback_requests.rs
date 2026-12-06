//! Request heads read from a loopback listener that anything on this computer may connect to.
//!
//! Tamma's one-shot local listeners (the screen check's preview server, a sign-in's callback)
//! have one real client, the browser, among whatever else connects: any program can open
//! connections to a loopback port as fast as it likes. [`RequestHeads`] reads every connection's
//! request head without blocking, so one that says nothing (or says it slowly) never holds up the
//! browser's, and keeps the number it holds bounded without dropping a request that has arrived:
//!
//! * A pass accepts at most [`ACCEPTS_PER_PASS`] connections. The rest wait in the kernel's
//!   backlog, so a flood can't keep a pass from ending, and the caller's stop flag and deadline
//!   are looked at between passes.
//! * Every connection held is read before any is let go, so a request sent whole is handed back
//!   in the pass that accepted it.
//! * Past the cap, connections that have sent nothing go first, oldest first. Only when every
//!   one held has sent part of a head do the oldest of those go.
//!
//! [`RefusalLog`] keeps a flood of refused requests from growing the log without bound.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Connections a pass accepts; the rest wait in the kernel's backlog for the next pass.
pub const ACCEPTS_PER_PASS: usize = 16;

/// The longest request head read; one this long is handed back as it is.
pub const MAX_HEAD_BYTES: usize = 8192;

/// A connection and what it sent before its head ended (a blank line), it reached
/// [`MAX_HEAD_BYTES`], or it stopped. `head` may be empty: the peer closed having sent nothing.
#[derive(Debug)]
pub struct RequestHead {
    pub stream: TcpStream,
    pub head: Vec<u8>,
}

/// What one [`RequestHeads::pass`] found.
#[derive(Debug, Default)]
pub struct Pass {
    /// Heads that arrived, oldest connection first.
    pub heads: Vec<RequestHead>,
    /// The pass accepted all it may, so more may be waiting: the caller should not sleep.
    pub busy: bool,
}

#[derive(Debug)]
struct Held {
    stream: TcpStream,
    since: Instant,
    head: Vec<u8>,
}

enum Arrival {
    More,
    Done,
}

impl Held {
    fn read(&mut self) -> Arrival {
        let mut chunk = [0u8; 1024];
        loop {
            match self.stream.read(&mut chunk) {
                Ok(n) if n > 0 => {
                    self.head.extend_from_slice(&chunk[..n]);
                    if self.head.len() >= MAX_HEAD_BYTES
                        || self.head.windows(4).any(|w| w == b"\r\n\r\n")
                    {
                        return Arrival::Done;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Arrival::More,
                // The peer stopped (or the connection broke): judge what arrived.
                _ => return Arrival::Done,
            }
        }
    }
}

/// The connections a loopback listener holds while their request heads arrive.
#[derive(Debug)]
pub struct RequestHeads {
    held: Vec<Held>,
    window: Duration,
    cap: usize,
}

impl RequestHeads {
    /// A connection gets `window` to send its head; at most `cap` are held between passes.
    pub fn new(window: Duration, cap: usize) -> Self {
        Self {
            held: Vec::new(),
            window,
            cap,
        }
    }

    /// Connections held now, each still sending its head.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Accepts up to [`ACCEPTS_PER_PASS`] connections from `listener` (which must be
    /// non-blocking), reads every connection held, and hands back the heads that arrived.
    /// Connections past their window are closed with nothing said, and then the held ones are
    /// brought back to the cap.
    pub fn pass(&mut self, listener: &TcpListener) -> Pass {
        let now = Instant::now();
        let mut accepted = 0;
        while accepted < ACCEPTS_PER_PASS {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            accepted += 1;
            let _ = stream.set_nonblocking(true);
            self.held.push(Held {
                stream,
                since: now,
                head: Vec::new(),
            });
        }
        let mut heads = Vec::new();
        let mut kept = Vec::with_capacity(self.held.len());
        for mut held in self.held.drain(..) {
            match held.read() {
                Arrival::More if now.duration_since(held.since) < self.window => kept.push(held),
                // Too slow: closed with nothing said.
                Arrival::More => {}
                Arrival::Done => heads.push(RequestHead {
                    stream: held.stream,
                    head: held.head,
                }),
            }
        }
        self.held = kept;
        self.shed();
        Pass {
            heads,
            busy: accepted == ACCEPTS_PER_PASS,
        }
    }

    /// Back to the cap: silent connections first, then the oldest, each oldest first.
    fn shed(&mut self) {
        let mut excess = self.held.len().saturating_sub(self.cap);
        self.held.retain(|held| {
            let goes = excess > 0 && held.head.is_empty();
            if goes {
                excess -= 1;
            }
            !goes
        });
        self.held.drain(..excess);
    }
}

/// Counts refused requests and says when to log them: the first at once, then at most one line
/// per interval carrying how many were refused since the last line.
#[derive(Debug)]
pub struct RefusalLog {
    interval: Duration,
    state: Mutex<RefusalState>,
}

#[derive(Debug)]
struct RefusalState {
    last: Option<Instant>,
    unlogged: u64,
}

impl RefusalLog {
    pub const fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Mutex::new(RefusalState {
                last: None,
                unlogged: 0,
            }),
        }
    }

    /// Counts one refusal at `now`. `Some(n)`: log now that `n` were refused since the last line.
    pub fn refused(&self, now: Instant) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.unlogged += 1;
        if state
            .last
            .is_some_and(|last| now.duration_since(last) < self.interval)
        {
            return None;
        }
        state.last = Some(now);
        Some(std::mem::take(&mut state.unlogged))
    }

    /// Refusals counted and not yet logged, now counted as logged: for a last line when the
    /// listener closes.
    pub fn take_unlogged(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut state.unlogged)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::io::Write;

    fn listener() -> (TcpListener, String) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let addr = l.local_addr().unwrap().to_string();
        (l, addr)
    }

    /// Passes until `want` connections are held or have been handed back.
    fn settle(heads: &mut RequestHeads, l: &TcpListener, want: usize) -> Vec<RequestHead> {
        let mut out = Vec::new();
        let started = Instant::now();
        while heads.held() + out.len() < want && started.elapsed() < Duration::from_secs(5) {
            out.extend(heads.pass(l).heads);
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    /// Passes until `want` heads have been handed back.
    fn handed(heads: &mut RequestHeads, l: &TcpListener, want: usize) -> Vec<RequestHead> {
        let mut out = Vec::new();
        let started = Instant::now();
        while out.len() < want && started.elapsed() < Duration::from_secs(5) {
            out.extend(heads.pass(l).heads);
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    /// Whether the server closed `s`: a read gives end-of-file (or a reset), not a timeout.
    fn closed(s: &mut TcpStream) -> bool {
        s.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut b = [0u8; 1];
        match s.read(&mut b) {
            Ok(0) => true,
            Ok(_) => false,
            Err(e) => !matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
        }
    }

    #[test]
    fn a_whole_request_is_handed_back_in_the_pass_that_accepts_it_even_past_the_cap() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_secs(60), 4);
        let silent: Vec<TcpStream> = (0..20)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        let mut real = TcpStream::connect(&addr).unwrap();
        real.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let mut got = Vec::new();
        for _ in 0..3 {
            got.extend(heads.pass(&l).heads);
        }
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].head, b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(heads.held(), 4);
        drop(silent);
    }

    #[test]
    fn a_pass_accepts_a_bounded_number_and_says_more_may_be_waiting() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_secs(60), 1000);
        let _conns: Vec<TcpStream> = (0..ACCEPTS_PER_PASS + 5)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        let first = heads.pass(&l);
        assert!(first.busy);
        assert_eq!(heads.held(), ACCEPTS_PER_PASS);
        let second = heads.pass(&l);
        assert!(!second.busy);
        assert_eq!(heads.held(), ACCEPTS_PER_PASS + 5);
    }

    #[test]
    fn past_the_cap_silent_connections_go_before_ones_that_have_sent_part_of_a_head() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_secs(60), 3);
        let mut partial: Vec<TcpStream> = (0..3)
            .map(|_| {
                let mut s = TcpStream::connect(&addr).unwrap();
                s.write_all(b"GET /").unwrap();
                s
            })
            .collect();
        let _ = settle(&mut heads, &l, 3);
        // Read the partial heads before the silent ones arrive.
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass(&l);
        let mut silent: Vec<TcpStream> =
            (0..3).map(|_| TcpStream::connect(&addr).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass(&l);
        assert_eq!(heads.held(), 3);
        assert!(
            silent.iter_mut().all(closed),
            "a silent connection was kept"
        );
        assert!(
            partial.iter_mut().all(|s| !closed(s)),
            "a connection that had sent part of its head went before a silent one"
        );
    }

    #[test]
    fn past_the_cap_with_every_connection_partway_the_oldest_go() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_secs(60), 2);
        let mut conns = Vec::new();
        for _ in 0..4 {
            let mut s = TcpStream::connect(&addr).unwrap();
            s.write_all(b"GET /").unwrap();
            conns.push(s);
            // One at a time, so their order is known.
            std::thread::sleep(Duration::from_millis(30));
            let _ = heads.pass(&l);
        }
        assert_eq!(heads.held(), 2);
        assert!(closed(&mut conns[0]) && closed(&mut conns[1]));
        assert!(!closed(&mut conns[2]) && !closed(&mut conns[3]));
    }

    #[test]
    fn a_connection_past_its_window_is_closed_and_one_that_stops_is_handed_back() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_millis(100), 64);
        let mut slow = TcpStream::connect(&addr).unwrap();
        let quits = TcpStream::connect(&addr).unwrap();
        let _ = settle(&mut heads, &l, 2);
        drop(quits);
        std::thread::sleep(Duration::from_millis(50));
        let handed = heads.pass(&l).heads;
        assert_eq!(handed.len(), 1);
        assert!(handed[0].head.is_empty());
        std::thread::sleep(Duration::from_millis(100));
        assert!(heads.pass(&l).heads.is_empty());
        assert_eq!(heads.held(), 0);
        assert!(closed(&mut slow));
    }

    #[test]
    fn a_head_that_never_ends_is_handed_back_at_its_limit() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(Duration::from_secs(60), 64);
        let mut s = TcpStream::connect(&addr).unwrap();
        s.write_all(&[b'a'; MAX_HEAD_BYTES]).unwrap();
        let handed = handed(&mut heads, &l, 1);
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].head.len(), MAX_HEAD_BYTES);
    }

    #[test]
    fn refusals_are_logged_at_once_then_once_an_interval_with_their_count() {
        let log = RefusalLog::new(Duration::from_secs(10));
        let t0 = Instant::now();
        assert_eq!(log.refused(t0), Some(1));
        for i in 1..100 {
            assert_eq!(log.refused(t0 + Duration::from_millis(i * 10)), None);
        }
        assert_eq!(log.refused(t0 + Duration::from_secs(10)), Some(100));
        assert_eq!(log.refused(t0 + Duration::from_secs(11)), None);
        assert_eq!(log.take_unlogged(), 1);
        assert_eq!(log.take_unlogged(), 0);
    }
}
