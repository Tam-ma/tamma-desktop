//! Request heads read from a loopback listener that anything on this computer may connect to.
//!
//! Tamma's one-shot local listeners (the screen check's preview server, a sign-in's callback)
//! have one real client, the browser, among whatever else connects: any program can open
//! connections to a loopback port as fast as it likes, and send nothing or a byte at a time.
//! [`RequestHeads`] reads every connection's request head without blocking, so one that says
//! nothing (or says it slowly) never holds up the browser's, and keeps the number it holds
//! bounded without dropping a request that has arrived:
//!
//! * Its own thread accepts connections as they come, so a burst never fills the kernel's
//!   backlog (which macOS caps at 128) and refuses the browser's connect. On Unix it waits in
//!   `poll`, so the kernel wakes it for the first connection of a burst rather than a timer
//!   that a busy computer stretches (Windows naps a millisecond). A pass takes at most
//!   [`ACCEPTS_PER_PASS`] of them, so a flood can't keep a pass from ending, and the caller's stop
//!   flag and deadline are looked at between passes.
//! * Every connection held is read before any is let go, so a request sent whole is handed back
//!   in the pass that takes it.
//! * Every connection has the same window, from when it was accepted, to send its whole head;
//!   past it the connection is closed, whether it sent nothing or part of a head.
//! * Past the cap the oldest go first: the ones closest to the end of their window. Sending a
//!   byte and stalling buys a connection nothing.
//! * Every connection accepted and not yet handed back holds a place in the process's shared
//!   [`descriptors::listeners`] budget; with none free, connections wait in the kernel's backlog
//!   until one is.
//!
//! [`RefusalLog`] keeps a flood of refused requests from growing the log without bound.

use crate::descriptors::{self, Budget, Permit};
use std::io::Read;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Connections a pass takes; the rest wait, accepted, for the next pass.
pub const ACCEPTS_PER_PASS: usize = 16;

/// The longest request head read; one this long is handed back as it is. Heads are read a
/// kilobyte at a time, so one handed back may run up to a kilobyte past this.
pub const MAX_HEAD_BYTES: usize = 8192;

/// The listen backlog asked for (the system may give less: macOS caps it at 128).
pub const BACKLOG: i32 = 1024;

/// How long the accepting thread naps when every place in the budget is taken, after an accept
/// or `poll` error, or (on Windows, which has no wait here) when nothing is waiting.
const ACCEPT_NAP: Duration = Duration::from_millis(1);

/// On Unix, the longest the accepting thread waits in `poll` before it looks at its stop flag
/// again, and so the longest a drop waits for it. A connection ends the wait at once.
#[cfg(unix)]
const STOP_CHECK_MS: u16 = 50;

/// Accepted connections waiting for a pass; past this the accepting thread waits, and new
/// connections wait in the kernel's backlog. The shared budget bounds them too, with every other
/// listener's.
const ACCEPTED_QUEUE: usize = 1024;

/// A loopback listener on a port the system picks, with a [`BACKLOG`] backlog.
pub fn bind_loopback() -> std::io::Result<TcpListener> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    socket.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())?;
    socket.listen(BACKLOG)?;
    Ok(socket.into())
}

/// A connection and what it sent before its head ended (a blank line), it reached
/// [`MAX_HEAD_BYTES`], or it stopped. `head` may be empty: the peer closed having sent nothing.
/// Its `Debug` shows only the head's length: the head may hold a secret header, a sign-in's code
/// or a connect ticket.
pub struct RequestHead {
    pub stream: TcpStream,
    pub head: Vec<u8>,
}

impl std::fmt::Debug for RequestHead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestHead")
            .field("head_bytes", &self.head.len())
            .finish_non_exhaustive()
    }
}

/// What one [`RequestHeads::pass`] found.
#[derive(Debug, Default)]
pub struct Pass {
    /// Heads that arrived, oldest connection first.
    pub heads: Vec<RequestHead>,
    /// The pass took all it may, so more may be waiting: the caller should not wait.
    pub busy: bool,
}

/// A connection whose head is arriving, and its place in the budget. No `Debug`: the head may
/// hold a secret.
struct Held {
    stream: TcpStream,
    since: Instant,
    head: Vec<u8>,
    _place: Permit,
}

/// An accepted connection on its way to a pass.
type Accepted = (TcpStream, Instant, Permit);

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

/// The thread that accepts connections for a [`RequestHeads`], and how to stop it.
struct Acceptor {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Waits until a connection is waiting on `listener`, or at most [`STOP_CHECK_MS`]. Blocking in
/// `poll`, the thread is woken by the kernel when the first connection of a burst arrives,
/// however busy the computer is with other work; a timed nap is not (macOS coalesces short
/// timers and the scheduler may run the thread late), and a burst then fills the backlog.
#[cfg(unix)]
fn wait_for_connection(listener: &TcpListener) {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::os::fd::AsFd;
    let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
    let polled = poll(&mut fds, PollTimeout::from(STOP_CHECK_MS));
    if let Some(nap) = nap_after_poll(polled) {
        std::thread::sleep(nap);
    }
}

/// What the thread does after `poll` returns, before it looks at its stop flag and accepts
/// again: a connection, the timeout and a signal (`EINTR`) go straight back; any other error
/// naps [`ACCEPT_NAP`] first, so an error that persists can't spin the thread.
#[cfg(unix)]
fn nap_after_poll(polled: nix::Result<i32>) -> Option<Duration> {
    match polled {
        Ok(_) | Err(nix::errno::Errno::EINTR) => None,
        Err(_) => Some(ACCEPT_NAP),
    }
}

#[cfg(not(unix))]
fn wait_for_connection(_listener: &TcpListener) {
    std::thread::sleep(ACCEPT_NAP);
}

/// The connections a loopback listener holds while their request heads arrive.
pub struct RequestHeads {
    held: Vec<Held>,
    window: Duration,
    cap: usize,
    accepted: Receiver<Accepted>,
    acceptor: Acceptor,
}

impl std::fmt::Debug for RequestHeads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestHeads")
            .field("held", &self.held.len())
            .field("window", &self.window)
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

impl RequestHeads {
    /// Starts accepting on `listener` on a thread of its own. A connection gets `window` from
    /// when it is accepted to send its head; at most `cap` are held between passes. The listener
    /// closes when this is dropped. Connections take their places from the process's shared
    /// budget. An error if the listener can't be made non-blocking or the system refuses a
    /// thread.
    pub fn new(listener: TcpListener, window: Duration, cap: usize) -> std::io::Result<Self> {
        Self::with_budget(listener, window, cap, descriptors::listeners().clone())
    }

    /// [`RequestHeads::new`], taking places from `budget`. A head handed back gives its place
    /// back: the caller answers it.
    pub fn with_budget(
        listener: TcpListener,
        window: Duration,
        cap: usize,
        budget: Arc<Budget>,
    ) -> std::io::Result<Self> {
        // Not blocking, so the thread never waits in `accept` for a connection that may not
        // come: it waits in `wait_for_connection`, which ends within `STOP_CHECK_MS` on Unix
        // (`ACCEPT_NAP` elsewhere), and then looks at its stop flag.
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, accepted) = sync_channel(ACCEPTED_QUEUE);
        let stopped = stop.clone();
        let thread = std::thread::Builder::new()
            .name("loopback-accept".into())
            .spawn(move || {
                while !stopped.load(Ordering::SeqCst) {
                    let Some(taken) = budget.try_take() else {
                        // Every place taken: connections wait in the backlog for one.
                        std::thread::sleep(ACCEPT_NAP);
                        continue;
                    };
                    match listener.accept() {
                        Ok((stream, _)) => {
                            // The receiver is gone only once the owner is: nothing to accept for.
                            if tx.send((stream, Instant::now(), taken)).is_err() {
                                break;
                            }
                        }
                        // Nothing waiting: release the place so other listeners sharing the
                        // budget can use it, and wait for the next connection.
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            drop(taken);
                            wait_for_connection(&listener);
                        }
                        // Out of descriptors, say: release the place and nap briefly.
                        Err(_) => {
                            drop(taken);
                            std::thread::sleep(ACCEPT_NAP);
                        }
                    }
                }
            })?;
        Ok(Self {
            held: Vec::new(),
            window,
            cap,
            accepted,
            acceptor: Acceptor {
                stop,
                thread: Some(thread),
            },
        })
    }

    /// Connections held now, each still sending its head.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Takes up to [`ACCEPTS_PER_PASS`] accepted connections, reads every connection held, and
    /// hands back the heads that arrived. Connections past their window are closed with nothing
    /// said, and then the held ones are brought back to the cap, oldest first.
    pub fn pass(&mut self) -> Pass {
        let mut taken = 0;
        while taken < ACCEPTS_PER_PASS {
            let Ok(next) = self.accepted.try_recv() else {
                break;
            };
            self.hold(next);
            taken += 1;
        }
        let now = Instant::now();
        let mut heads = Vec::new();
        let mut kept = Vec::with_capacity(self.held.len());
        for mut held in self.held.drain(..) {
            match held.read() {
                Arrival::More if now.duration_since(held.since) < self.window => kept.push(held),
                // Too slow, whether it said nothing or part of a head: closed with nothing said.
                Arrival::More => {}
                // Handed back: its place goes back with `held`'s other parts.
                Arrival::Done => heads.push(RequestHead {
                    stream: held.stream,
                    head: held.head,
                }),
            }
        }
        // Oldest first already: held in the order they were accepted.
        let excess = kept.len().saturating_sub(self.cap);
        kept.drain(..excess);
        self.held = kept;
        Pass {
            heads,
            busy: taken == ACCEPTS_PER_PASS,
        }
    }

    /// Waits up to `timeout` for a connection to be accepted, for the next pass to take.
    pub fn wait(&mut self, timeout: Duration) {
        if let Ok(next) = self.accepted.recv_timeout(timeout) {
            self.hold(next);
        }
    }

    fn hold(&mut self, (stream, since, place): Accepted) {
        let _ = stream.set_nonblocking(true);
        self.held.push(Held {
            stream,
            since,
            head: Vec::new(),
            _place: place,
        });
    }
}

impl Drop for RequestHeads {
    fn drop(&mut self) {
        self.acceptor.stop.store(true, Ordering::SeqCst);
        // A sender blocked on a full queue sees the queue gone.
        let (_, empty) = sync_channel(0);
        drop(std::mem::replace(&mut self.accepted, empty));
        // The accepting thread sees the stop flag once its wait ends (within `STOP_CHECK_MS`
        // on Unix, a nap elsewhere) and closes the listener.
        let _ = self.acceptor.thread.take().map(JoinHandle::join);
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
        let l = bind_loopback().unwrap();
        let addr = l.local_addr().unwrap().to_string();
        (l, addr)
    }

    /// Passes until `want` connections are held or have been handed back.
    fn settle(heads: &mut RequestHeads, want: usize) -> Vec<RequestHead> {
        let mut out = Vec::new();
        let started = Instant::now();
        while heads.held() + out.len() < want && started.elapsed() < Duration::from_secs(5) {
            out.extend(heads.pass().heads);
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    /// Passes until `want` heads have been handed back.
    fn handed(heads: &mut RequestHeads, want: usize) -> Vec<RequestHead> {
        let mut out = Vec::new();
        let started = Instant::now();
        while out.len() < want && started.elapsed() < Duration::from_secs(5) {
            out.extend(heads.pass().heads);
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
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 4).unwrap();
        let silent: Vec<TcpStream> = (0..20)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        let mut real = TcpStream::connect(&addr).unwrap();
        real.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let mut got = Vec::new();
        for _ in 0..3 {
            got.extend(heads.pass().heads);
        }
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].head, b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(heads.held(), 4);
        drop(silent);
    }

    #[test]
    fn a_pass_accepts_a_bounded_number_and_says_more_may_be_waiting() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 1000).unwrap();
        let _conns: Vec<TcpStream> = (0..ACCEPTS_PER_PASS + 5)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        let first = heads.pass();
        assert!(first.busy);
        assert_eq!(heads.held(), ACCEPTS_PER_PASS);
        let second = heads.pass();
        assert!(!second.busy);
        assert_eq!(heads.held(), ACCEPTS_PER_PASS + 5);
    }

    /// The shepherd's call (round 6): past the cap the oldest go, whatever they have sent, so
    /// sending a byte and stalling keeps no connection ahead of a newer one.
    #[test]
    fn past_the_cap_the_oldest_go_even_when_they_have_sent_part_of_a_head() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 3).unwrap();
        let mut partial: Vec<TcpStream> = (0..3)
            .map(|_| {
                let mut s = TcpStream::connect(&addr).unwrap();
                s.write_all(b"GET /").unwrap();
                s
            })
            .collect();
        let _ = settle(&mut heads, 3);
        // Read the partial heads before the silent ones arrive.
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass();
        let mut silent: Vec<TcpStream> =
            (0..3).map(|_| TcpStream::connect(&addr).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass();
        assert_eq!(heads.held(), 3);
        assert!(
            partial.iter_mut().all(closed),
            "an older connection that had sent part of its head was kept"
        );
        assert!(
            silent.iter_mut().all(|s| !closed(s)),
            "a newer silent connection went before an older one"
        );
    }

    #[test]
    fn a_partial_head_past_its_window_is_closed_like_a_silent_one() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_millis(100), 64).unwrap();
        let mut partial = TcpStream::connect(&addr).unwrap();
        partial.write_all(b"GET /").unwrap();
        let _ = settle(&mut heads, 1);
        std::thread::sleep(Duration::from_millis(150));
        assert!(heads.pass().heads.is_empty());
        assert_eq!(heads.held(), 0);
        assert!(closed(&mut partial));
    }

    #[test]
    fn a_burst_bigger_than_the_backlog_is_accepted_while_no_pass_runs() {
        let (l, addr) = listener();
        // A budget of its own, so other tests' connections can't take places this one needs.
        let mut heads =
            RequestHeads::with_budget(l, Duration::from_secs(60), 64, Budget::new(1024)).unwrap();
        // macOS gives at most 128 of the backlog asked for; the accepting thread takes them as
        // they come, so a burst of 600 with no pass running is never refused.
        let burst: Vec<std::io::Result<TcpStream>> =
            (0..600).map(|_| TcpStream::connect(&addr)).collect();
        assert!(burst.iter().all(|c| c.is_ok()), "a connect was refused");
        let mut real = TcpStream::connect(&addr).unwrap();
        real.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        let mut got = Vec::new();
        let started = Instant::now();
        while got.is_empty() && started.elapsed() < Duration::from_secs(5) {
            got.extend(
                heads
                    .pass()
                    .heads
                    .into_iter()
                    .filter(|h| !h.head.is_empty()),
            );
        }
        assert_eq!(got.len(), 1);
    }

    /// Passes for `long`, and the most places `budget` had taken at once meanwhile.
    fn most_in_use(heads: &mut RequestHeads, budget: &Budget, long: Duration) -> usize {
        let started = Instant::now();
        let mut most = 0;
        while started.elapsed() < long {
            let _ = heads.pass();
            most = most.max(budget.in_use());
            std::thread::sleep(Duration::from_millis(5));
        }
        most
    }

    /// The listeners' share of a 32-file limit is 8 places: a flood of 40 silent connections
    /// never has more than 8 accepted at once, and the ones that wait in the backlog are accepted
    /// as the first are closed.
    #[test]
    fn connections_past_the_budget_wait_in_the_backlog_until_a_place_is_free() {
        let budget = Budget::new(descriptors::listener_share(32));
        assert_eq!(budget.limit(), 8);
        let (l, addr) = listener();
        let mut heads =
            RequestHeads::with_budget(l, Duration::from_millis(300), 64, budget.clone()).unwrap();
        let mut flood: Vec<TcpStream> = (0..40)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        let most = most_in_use(&mut heads, &budget, Duration::from_millis(200));
        assert_eq!(most, 8, "the budget was not used, or was passed");
        assert!(heads.held() <= 8);
        // The first held reach the end of their window and are closed; the next take their places.
        let most = most_in_use(&mut heads, &budget, Duration::from_millis(500));
        assert!(most <= 8, "{most} places taken of 8");
        assert!(
            closed(&mut flood[0]),
            "the first connection was never closed"
        );
        assert!(
            !closed(&mut flood[39]),
            "the last connection was closed before it was accepted and its window ran"
        );
    }

    #[test]
    fn listeners_sharing_a_budget_hold_no_more_than_it_together() {
        let budget = Budget::new(4);
        let (la, a_addr) = listener();
        let (lb, b_addr) = listener();
        let window = Duration::from_secs(60);
        let mut a = RequestHeads::with_budget(la, window, 64, budget.clone()).unwrap();
        let mut b = RequestHeads::with_budget(lb, window, 64, budget.clone()).unwrap();
        let _flood: Vec<TcpStream> = (0..10)
            .flat_map(|_| [TcpStream::connect(&a_addr), TcpStream::connect(&b_addr)])
            .map(Result::unwrap)
            .collect();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(300) {
            let _ = (a.pass(), b.pass());
            assert!(budget.in_use() <= 4);
            assert!(
                a.held() + b.held() <= 4,
                "the listeners held more than their budget together"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(budget.in_use(), 4, "the budget was not used");
    }

    #[test]
    fn a_head_handed_back_gives_its_place_back() {
        let budget = Budget::new(1);
        let (l, addr) = listener();
        let mut heads =
            RequestHeads::with_budget(l, Duration::from_secs(60), 64, budget.clone()).unwrap();
        let mut first = TcpStream::connect(&addr).unwrap();
        let mut second = TcpStream::connect(&addr).unwrap();
        second.write_all(b"GET /second HTTP/1.1\r\n\r\n").unwrap();
        take_next(&mut heads);
        let _ = most_in_use(&mut heads, &budget, Duration::from_millis(100));
        assert_eq!(
            heads.held(),
            1,
            "a second connection was accepted with no place for it"
        );
        first.write_all(b"GET /first HTTP/1.1\r\n\r\n").unwrap();
        let got = handed(&mut heads, 2);
        let heads_got: Vec<&[u8]> = got.iter().map(|h| h.head.as_slice()).collect();
        assert_eq!(
            heads_got,
            [
                &b"GET /first HTTP/1.1\r\n\r\n"[..],
                &b"GET /second HTTP/1.1\r\n\r\n"[..]
            ],
            "the second connection did not get the first's place back"
        );
    }

    #[test]
    fn dropping_gives_back_every_place() {
        let budget = Budget::new(8);
        let (l, addr) = listener();
        let mut heads =
            RequestHeads::with_budget(l, Duration::from_secs(60), 64, budget.clone()).unwrap();
        let _flood: Vec<TcpStream> = (0..20)
            .map(|_| TcpStream::connect(&addr).unwrap())
            .collect();
        let _ = most_in_use(&mut heads, &budget, Duration::from_millis(100));
        assert_eq!(budget.in_use(), 8);
        drop(heads);
        assert_eq!(
            budget.in_use(),
            0,
            "places held after the listener was dropped"
        );
    }

    #[test]
    fn waiting_takes_a_connection_as_soon_as_it_is_accepted() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 64).unwrap();
        let started = Instant::now();
        heads.wait(Duration::from_millis(100));
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(heads.held(), 0);
        let _c = TcpStream::connect(&addr).unwrap();
        let started = Instant::now();
        heads.wait(Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(heads.held(), 1);
    }

    #[test]
    fn dropping_closes_the_listener() {
        let (l, addr) = listener();
        let heads = RequestHeads::new(l, Duration::from_secs(60), 64).unwrap();
        assert!(TcpStream::connect(&addr).is_ok());
        drop(heads);
        assert!(
            TcpStream::connect(&addr).is_err(),
            "still listening after the drop"
        );
    }

    /// The accepting thread waits in `poll` for a connection that never comes: a drop still
    /// ends it (the wait gives up within `STOP_CHECK_MS` and the thread sees the stop flag).
    #[test]
    fn dropping_wakes_a_thread_waiting_for_a_connection_that_never_comes() {
        let (l, _addr) = listener();
        let heads = RequestHeads::new(l, Duration::from_secs(60), 64).unwrap();
        // Long enough for the thread to find nothing waiting and settle into its wait.
        std::thread::sleep(Duration::from_millis(50));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(heads);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the drop is still waiting for the accepting thread"
        );
    }

    /// After `poll`: a connection, the timeout or a signal go straight back to the loop; any
    /// other error naps first, so one that persists can't spin the accepting thread.
    #[cfg(unix)]
    #[test]
    fn a_poll_error_other_than_a_signal_naps_before_the_next_try() {
        use nix::errno::Errno;
        assert_eq!(nap_after_poll(Ok(1)), None);
        assert_eq!(nap_after_poll(Ok(0)), None);
        assert_eq!(nap_after_poll(Err(Errno::EINTR)), None);
        assert_eq!(nap_after_poll(Err(Errno::EBADF)), Some(ACCEPT_NAP));
        assert_eq!(nap_after_poll(Err(Errno::ENOMEM)), Some(ACCEPT_NAP));
    }

    #[test]
    fn past_the_cap_with_every_connection_partway_the_oldest_go() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 2).unwrap();
        let mut conns = Vec::new();
        for _ in 0..4 {
            let mut s = TcpStream::connect(&addr).unwrap();
            s.write_all(b"GET /").unwrap();
            conns.push(s);
            // One at a time, so their order is known.
            std::thread::sleep(Duration::from_millis(30));
            let _ = heads.pass();
        }
        assert_eq!(heads.held(), 2);
        assert!(closed(&mut conns[0]) && closed(&mut conns[1]));
        assert!(!closed(&mut conns[2]) && !closed(&mut conns[3]));
    }

    #[test]
    fn a_connection_past_its_window_is_closed_and_one_that_stops_is_handed_back() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_millis(100), 64).unwrap();
        let mut slow = TcpStream::connect(&addr).unwrap();
        let quits = TcpStream::connect(&addr).unwrap();
        let _ = settle(&mut heads, 2);
        drop(quits);
        std::thread::sleep(Duration::from_millis(50));
        let handed = heads.pass().heads;
        assert_eq!(handed.len(), 1);
        assert!(handed[0].head.is_empty());
        std::thread::sleep(Duration::from_millis(100));
        assert!(heads.pass().heads.is_empty());
        assert_eq!(heads.held(), 0);
        assert!(closed(&mut slow));
    }

    #[test]
    fn a_head_that_never_ends_is_handed_back_at_its_limit() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 64).unwrap();
        let mut s = TcpStream::connect(&addr).unwrap();
        s.write_all(&[b'a'; MAX_HEAD_BYTES]).unwrap();
        let handed = handed(&mut heads, 1);
        assert_eq!(handed.len(), 1);
        assert_eq!(handed[0].head.len(), MAX_HEAD_BYTES);
    }

    /// Review of #580 (round 6): with every held connection having sent a byte and stalled (64 of
    /// them cost an attacker nothing), "silent connections go first" closes the browser's the
    /// moment it is held: it is silent until its request arrives, a moment after it connects.
    /// Here the real client connects, is accepted, and sends its whole request 30 ms later.
    #[test]
    fn rev580r6_slow_connections_at_the_cap_do_not_close_a_real_one_that_has_not_spoken_yet() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 4).unwrap();
        let _slow: Vec<TcpStream> = (0..4)
            .map(|_| {
                let mut s = TcpStream::connect(&addr).unwrap();
                s.write_all(b"G").unwrap();
                s
            })
            .collect();
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass();
        assert_eq!(heads.held(), 4);
        let mut real = TcpStream::connect(&addr).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let _ = heads.pass();
        std::thread::sleep(Duration::from_millis(30));
        let _ = real.write_all(b"GET / HTTP/1.1\r\n\r\n");
        std::thread::sleep(Duration::from_millis(50));
        let mut got = Vec::new();
        for _ in 0..3 {
            got.extend(heads.pass().heads);
        }
        assert_eq!(
            got.iter().map(|h| h.head.clone()).collect::<Vec<_>>(),
            vec![b"GET / HTTP/1.1\r\n\r\n".to_vec()],
            "the real connection was closed before it sent its request"
        );
    }

    /// Review of #580 (round 6): `RequestHead`'s derived `Debug` prints the request head's bytes,
    /// which carry the preview server's secret header, a sign-in's code and state, a connect
    /// ticket. Nothing may be able to print them (as `OriginHeader` was changed to be).
    #[test]
    fn rev580r6_a_request_head_does_not_print_what_it_carries() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 4).unwrap();
        let mut s = TcpStream::connect(&addr).unwrap();
        let head = b"GET /?code=SECRETCODE HTTP/1.1\r\nX-Tamma-Preview: SECRETTOKEN\r\n\r\n";
        s.write_all(head).unwrap();
        let pass = handed(&mut heads, 1);
        assert_eq!(pass.len(), 1);
        let printed = format!("{:?}", pass[0]);
        let as_numbers = format!("{:?}", &head[..]);
        let as_numbers = as_numbers.trim_matches(['[', ']']);
        assert!(
            !printed.contains(as_numbers) && !printed.contains("SECRETTOKEN"),
            "Debug of a request head prints its bytes: {} chars",
            printed.len()
        );
    }

    /// Takes the next accepted connection (the accepting thread's, waited for by event, not by
    /// a pause) and fails if none arrives.
    fn take_next(heads: &mut RequestHeads) {
        let before = heads.held();
        heads.wait(Duration::from_secs(10));
        assert_eq!(heads.held(), before + 1, "no connection was accepted");
    }

    /// Review of #580 (round 7): connections made together are held in the order they were
    /// accepted, and a pass over the cap closes the oldest of them, as many as it takes.
    #[test]
    fn rev580r7_a_pass_over_the_cap_closes_the_oldest_in_the_order_accepted() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 2).unwrap();
        let mut conns: Vec<TcpStream> =
            (0..4).map(|_| TcpStream::connect(&addr).unwrap()).collect();
        for _ in 0..4 {
            take_next(&mut heads);
        }
        assert_eq!(heads.held(), 4);
        let _ = heads.pass();
        assert_eq!(heads.held(), 2);
        assert!(closed(&mut conns[0]), "the oldest was kept");
        assert!(closed(&mut conns[1]), "the second oldest was kept");
        assert!(!closed(&mut conns[2]), "a newer connection went first");
        assert!(!closed(&mut conns[3]), "the newest went");
    }

    /// Review of #580 (round 7): with the cap exactly full of connections that have sent a byte
    /// and stalled, a real one that arrives takes the oldest's place, and its request, sent in two
    /// parts, is handed back.
    #[test]
    fn rev580r7_at_exactly_the_cap_a_slow_head_costs_the_oldest_its_place_not_the_newest() {
        let (l, addr) = listener();
        let mut heads = RequestHeads::new(l, Duration::from_secs(60), 3).unwrap();
        let mut slow: Vec<TcpStream> = (0..3)
            .map(|_| {
                let mut s = TcpStream::connect(&addr).unwrap();
                s.write_all(b"G").unwrap();
                s
            })
            .collect();
        for _ in 0..3 {
            take_next(&mut heads);
        }
        let _ = heads.pass();
        assert_eq!(heads.held(), 3);
        let mut real = TcpStream::connect(&addr).unwrap();
        real.write_all(b"GET / HT").unwrap();
        take_next(&mut heads);
        let _ = heads.pass();
        assert_eq!(heads.held(), 3);
        real.write_all(b"TP/1.1\r\n\r\n").unwrap();
        let got = handed(&mut heads, 1);
        assert_eq!(got.len(), 1, "the real request was not handed back");
        assert_eq!(got[0].head, b"GET / HTTP/1.1\r\n\r\n");
        assert!(closed(&mut slow[0]), "the oldest slow connection was kept");
        assert!(!closed(&mut slow[1]) && !closed(&mut slow[2]));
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
