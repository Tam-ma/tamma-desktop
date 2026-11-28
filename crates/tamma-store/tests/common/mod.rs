#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use serde_json::Value;
use tamma_core::command::Boundary;
use tamma_core::{CommandId, EventFilter, EventType, NewEvent, PrincipalId, RequestDigest, Seq};
use tamma_store::{AppendRequest, CommandIdentity, Store, StoreConfig};

#[derive(Debug)]
pub struct Fixture {
    pub dir: tempfile::TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        Fixture {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn db(&self) -> PathBuf {
        self.dir.path().join("tamma.db")
    }

    pub fn blobs(&self) -> PathBuf {
        self.dir.path().join("blobs")
    }

    pub fn open(&self) -> Store {
        self.open_with(StoreConfig::default())
    }

    pub fn open_with(&self, config: StoreConfig) -> Store {
        Store::open_at(&self.db(), &self.blobs(), config).unwrap()
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

pub fn ev(event_type: &str, payload: Value, tags: &[(&str, &str)]) -> NewEvent {
    let mut e = NewEvent::new(EventType::parse(event_type).unwrap(), payload);
    for (k, v) in tags {
        e = e.with_tag(k, v).unwrap();
    }
    e
}

pub fn principal() -> PrincipalId {
    PrincipalId::local_user(1000)
}

pub fn command(id: CommandId, params: &Value) -> CommandIdentity {
    CommandIdentity {
        principal: principal(),
        command_id: id,
        digest: RequestDigest::compute("command.submit", params),
    }
}

pub fn boundary_on(tag: (&str, &str), after: Seq) -> Boundary {
    Boundary {
        selectors: vec![EventFilter::tagged(tag.0, tag.1).unwrap()],
        after_seq: after,
    }
}

pub fn append_one(store: &Store, e: NewEvent) -> Seq {
    let out = store.append(AppendRequest::events(vec![e])).unwrap();
    out.events[0].seq
}
