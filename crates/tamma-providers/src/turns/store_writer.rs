//! The turns' writes to the store, made after the answer is given.
//!
//! An automatic approval is answered first and recorded after: the record goes to a queue that
//! one thread writes to the store, in the order the events were sent, so a slow or blocked
//! store never delays an answer (g46). Everything the registry stores goes through the same
//! queue, so the records keep their order. A turn waits for its records when it finishes.
use std::sync::{mpsc, Mutex};

use crate::events::{EventSink, ProviderEvent};

enum Write {
    Event(ProviderEvent),
    /// Answered once every event sent before it is written.
    Flush(mpsc::Sender<()>),
}

/// Writes events to a store sink on a thread of its own, in the order they were sent.
pub(crate) struct StoreWriter {
    tx: Mutex<mpsc::Sender<Write>>,
}

impl StoreWriter {
    /// Starts the writer thread for `store`. The thread ends once the writer is dropped and
    /// everything sent before is written.
    pub(crate) fn spawn(store: EventSink) -> Self {
        let (tx, rx) = mpsc::channel::<Write>();
        std::thread::spawn(move || {
            for write in rx {
                match write {
                    Write::Event(event) => store(event),
                    Write::Flush(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { tx: Mutex::new(tx) }
    }

    /// Queues `event`; it does not wait for the store.
    pub(crate) fn send(&self, event: ProviderEvent) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Write::Event(event));
    }

    /// Waits until every event sent before is written.
    pub(crate) fn flush(&self) {
        let (done, written) = mpsc::channel();
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Write::Flush(done))
            .is_ok();
        if sent {
            let _ = written.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn events_are_written_in_order_and_a_flush_waits_for_them() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let sink = written.clone();
        let writer = StoreWriter::spawn(Arc::new(move |e: ProviderEvent| {
            // The first write waits until the test lets it through.
            if e.payload["n"] == 0 {
                let _ = gate.lock().unwrap().recv();
            }
            sink.lock().unwrap().push(e.payload["n"].as_u64().unwrap());
        }));
        for n in 0..3 {
            writer.send(ProviderEvent::new("T", json!({ "n": n })));
        }
        // Sending did not wait for the blocked store.
        assert!(written.lock().unwrap().is_empty());
        release.send(()).unwrap();
        writer.flush();
        assert_eq!(*written.lock().unwrap(), vec![0, 1, 2]);
    }
}
