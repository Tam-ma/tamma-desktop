//! Ending a run on Tamma AI after it was cancelled here, shared by requirements, debug and
//! coding runs.
//!
//! A cancelled run keeps its token until the server confirms the end, so a cancel that did not
//! reach the server is sent again on the next resume. Only one sender runs per run at a time.
//! An overlapping request (a resume, a child's stop, or a reply that brought a newer token
//! while the cancel was being sent) only marks the run. The sender then goes round again with
//! whatever token is stored at that point.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::service::lock;

/// How many times one sender sends a run's cancel before leaving the rest to the next resume.
const MAX_CANCEL_SENDS: usize = 4;

/// Holds a run's place in the in-flight map while its sender works. The sender disarms it
/// under the lock when it gives the place up. An armed guard (only after a panic) clears the
/// place when it drops.
struct InFlight<'a> {
    map: &'a Mutex<HashMap<String, bool>>,
    run_id: &'a str,
    armed: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.armed {
            lock(self.map).remove(self.run_id);
        }
    }
}

/// Sends `run_id`'s cancel until the server confirms the end, or the sends run out.
///
/// `in_flight` maps a run whose cancel is being sent to "asked again meanwhile". `unconfirmed`
/// reads the token still waiting for the server's confirmation (`None` once it is confirmed).
/// `send` sends one cancel with that token and records the end when the server confirms it.
pub(crate) fn send_cancel(
    in_flight: &Mutex<HashMap<String, bool>>,
    run_id: &str,
    unconfirmed: impl Fn() -> Option<String>,
    send: impl Fn(&str),
) {
    {
        let mut map = lock(in_flight);
        if let Some(again) = map.get_mut(run_id) {
            *again = true;
            return;
        }
        map.insert(run_id.to_owned(), false);
    }
    let mut guard = InFlight {
        map: in_flight,
        run_id,
        armed: true,
    };
    for attempt in 1..=MAX_CANCEL_SENDS {
        let pending = unconfirmed();
        if let Some(token) = &pending {
            send(token);
        }
        // Go round again when someone asked for the cancel meanwhile, or when a token is
        // still unconfirmed and it is newer than the one just sent. A request that lands after
        // `now` was read is still seen here, under the lock. The next round reads the token
        // again and sends nothing if none is left.
        let now = unconfirmed();
        let mut map = lock(in_flight);
        let asked_again = map.get(run_id).copied().unwrap_or(false);
        // On the last send, give the place up under this same lock even if asked again: a
        // request landing between an unlock here and a later cleanup would be swallowed. The
        // token stays stored, so the next resume sends it.
        if attempt < MAX_CANCEL_SENDS && (asked_again || (now.is_some() && now != pending)) {
            map.insert(run_id.to_owned(), false);
            continue;
        }
        map.remove(run_id);
        guard.armed = false;
        return;
    }
}

impl crate::service::Workflows {
    /// How many runs have a server-side cancel being sent right now (requirements, debug and
    /// coding). Tests check that no sender leaves its place behind.
    #[doc(hidden)]
    pub fn remote_cancels_in_flight(&self) -> usize {
        lock(&self.requirements_cancels_in_flight).len()
            + lock(&self.devrun_cancels_in_flight).len()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// One run's stored token and what was sent, as a sender sees them.
    #[derive(Default)]
    struct Run {
        token: RefCell<Option<String>>,
        sent: RefCell<Vec<String>>,
        reads: Cell<usize>,
    }

    impl Run {
        fn with(token: &str) -> Run {
            let r = Run::default();
            *r.token.borrow_mut() = Some(token.into());
            r
        }

        fn read(&self) -> Option<String> {
            self.reads.set(self.reads.get() + 1);
            self.token.borrow().clone()
        }

        /// The server confirms the end: the token is forgotten if it is still the one sent.
        fn confirm(&self, token: &str) {
            self.sent.borrow_mut().push(token.into());
            let mut t = self.token.borrow_mut();
            if t.as_deref() == Some(token) {
                *t = None;
            }
        }
    }

    fn request(map: &Mutex<HashMap<String, bool>>, run: &Run) {
        send_cancel(map, "r", || run.read(), |t| run.confirm(t));
    }

    #[test]
    fn a_confirmed_cancel_is_sent_once_and_the_place_is_freed() {
        let map = Mutex::new(HashMap::new());
        let run = Run::with("t1");
        request(&map, &run);
        assert_eq!(*run.sent.borrow(), ["t1"]);
        assert!(lock(&map).is_empty());
    }

    #[test]
    fn a_request_and_a_newer_token_while_sending_are_both_sent_by_the_one_sender() {
        let map = Mutex::new(HashMap::new());
        let run = Run::with("t1");
        let nested = Cell::new(false);
        send_cancel(
            &map,
            "r",
            || run.read(),
            |t| {
                if !nested.replace(true) {
                    // While the first send is out: a resume asks again (it only marks the
                    // run), and a reply stores a newer token that also asks.
                    request(&map, &run);
                    *run.token.borrow_mut() = Some("t2".into());
                    request(&map, &run);
                    assert_eq!(lock(&map).get("r"), Some(&true));
                }
                run.confirm(t);
            },
        );
        assert_eq!(*run.sent.borrow(), ["t1", "t2"]);
        assert!(run.token.borrow().is_none());
        assert!(lock(&map).is_empty());
    }

    #[test]
    fn a_request_that_lands_after_the_last_read_is_not_lost() {
        let map = Mutex::new(HashMap::new());
        let run = Run::with("t1");
        // The read after the first send sees no token. Right after that read, a reply stores
        // a newer token and asks again, before the sender takes the lock.
        send_cancel(
            &map,
            "r",
            || {
                let v = run.read();
                if run.reads.get() == 2 {
                    *run.token.borrow_mut() = Some("t2".into());
                    request(&map, &run);
                }
                v
            },
            |t| run.confirm(t),
        );
        assert_eq!(*run.sent.borrow(), ["t1", "t2"]);
        assert!(lock(&map).is_empty());
    }

    #[test]
    fn a_cancel_the_server_did_not_confirm_is_left_for_the_next_resume() {
        let map = Mutex::new(HashMap::new());
        let run = Run::with("t1");
        send_cancel(
            &map,
            "r",
            || run.read(),
            |t| run.sent.borrow_mut().push(t.into()),
        );
        assert_eq!(*run.sent.borrow(), ["t1"]);
        assert_eq!(run.token.borrow().as_deref(), Some("t1"));
        assert!(lock(&map).is_empty());
    }

    #[test]
    fn a_sender_that_gave_its_place_up_never_clears_a_newer_senders_place() {
        let map = Mutex::new(HashMap::new());
        let run = Run::with("t1");
        request(&map, &run);
        // A newer sender holds the place now. The first sender's guard is gone and did not
        // remove it a second time.
        lock(&map).insert("r".into(), true);
        let held = InFlight {
            map: &map,
            run_id: "r",
            armed: false,
        };
        drop(held);
        assert_eq!(lock(&map).get("r"), Some(&true));
    }

    #[test]
    fn sends_that_run_out_free_the_place() {
        let map = Mutex::new(HashMap::new());
        let n = Cell::new(0);
        // Every read sees a newer token: the sender stops after its sends run out.
        send_cancel(
            &map,
            "r",
            || {
                n.set(n.get() + 1);
                Some(format!("t{}", n.get()))
            },
            |_| {},
        );
        assert!(lock(&map).is_empty());
    }

    #[test]
    fn a_request_after_the_last_send_starts_a_new_sender() {
        let map = Mutex::new(HashMap::new());
        let sends = Cell::new(0);
        let reads = Cell::new(0);
        // Every read sees a newer token, so the sender uses all its sends and gives the place up
        // under the lock on the last one. A request arriving right after must find the place
        // free and send itself, not be marked on a place that is about to be cleared.
        send_cancel(
            &map,
            "r",
            || {
                reads.set(reads.get() + 1);
                Some(format!("t{}", reads.get()))
            },
            |_| sends.set(sends.get() + 1),
        );
        assert_eq!(sends.get(), MAX_CANCEL_SENDS);
        assert!(
            lock(&map).is_empty(),
            "the last send frees the place itself"
        );
        send_cancel(
            &map,
            "r",
            || Some("late".into()),
            |_| sends.set(sends.get() + 1),
        );
        assert_eq!(
            sends.get(),
            MAX_CANCEL_SENDS + 1,
            "the late request was sent"
        );
    }
}
