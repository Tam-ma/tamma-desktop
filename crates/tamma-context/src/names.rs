//! Names: thread keys, `contextRef`s, and the hashed folder names on disk.
//!
//! Real ids are never path components. A project folder is the first 16 hex characters of
//! sha256 of its id, a thread folder the same of its thread key, and the index maps them back.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{ContextError, Result};

/// The project id of a turn that has no project.
pub const NO_PROJECT: &str = "_none";

const REF_PREFIX: &str = "ctx:v1:";

/// The unit that owns a sequence: `t:<thread_id>`, `w:<workflow_id>:<stage_id>` or `w:<workflow_id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ThreadKey(String);

impl ThreadKey {
    /// A Tamma thread turn (its route uses `workflow_id == thread_id`).
    pub fn thread(thread_id: &str) -> Self {
        ThreadKey(format!("t:{thread_id}"))
    }

    /// A workflow stage.
    pub fn stage(workflow_id: &str, stage_id: &str) -> Self {
        ThreadKey(format!("w:{workflow_id}:{stage_id}"))
    }

    /// Any other turn, such as a plain `provider.turn.start`.
    pub fn workflow(workflow_id: &str) -> Self {
        ThreadKey(format!("w:{workflow_id}"))
    }

    /// A key read back from the index, which only ever holds keys this crate wrote.
    pub(crate) fn from_stored(raw: String) -> Self {
        ThreadKey(raw)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn parse(raw: &str) -> Result<Self> {
        if raw.starts_with("t:") || raw.starts_with("w:") {
            Ok(ThreadKey(raw.to_owned()))
        } else {
            Err(ContextError::Invalid(format!(
                "`{raw}` is not a thread key"
            )))
        }
    }
}

impl fmt::Display for ThreadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The project id a record is filed under: `None` and `""` become [`NO_PROJECT`]. A `:` is
/// refused, because the `contextRef` uses it to find where the project id ends.
pub(crate) fn project_id(raw: Option<&str>) -> Result<String> {
    let id = raw.filter(|p| !p.is_empty()).unwrap_or(NO_PROJECT);
    if id.contains(':') {
        return Err(ContextError::Invalid(format!(
            "project id `{id}` contains `:`"
        )));
    }
    Ok(id.to_owned())
}

fn short_hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))[..16].to_owned()
}

/// The folder under `context/` that holds a project.
pub fn project_dir_name(project_id: &str) -> String {
    short_hash(project_id)
}

/// The folder under `live/` and `sealed/` that holds a thread's segments.
pub fn thread_dir_name(thread_key: &ThreadKey) -> String {
    short_hash(thread_key.as_str())
}

/// A sequence number as it appears in a file name: zero-padded so a plain sort sorts by seq.
pub(crate) fn pad(seq: u64) -> String {
    format!("{seq:020}")
}

/// The return link from a store A event to its B record: `ctx:v1:<project_id>:<thread_key>:<seq>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextRef {
    pub project_id: String,
    pub thread_key: ThreadKey,
    pub seq: u64,
}

impl ContextRef {
    pub fn parse(raw: &str) -> Result<Self> {
        let bad = || ContextError::Invalid(format!("`{raw}` is not a ctx:v1 reference"));
        let rest = raw.strip_prefix(REF_PREFIX).ok_or_else(bad)?;
        let (project, rest) = rest.split_once(':').ok_or_else(bad)?;
        let (key, seq) = rest.rsplit_once(':').ok_or_else(bad)?;
        let seq = seq.parse::<u64>().map_err(|_| bad())?;
        Ok(ContextRef {
            project_id: project_id(Some(project))?,
            thread_key: ThreadKey::parse(key)?,
            seq,
        })
    }
}

impl fmt::Display for ContextRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{REF_PREFIX}{}:{}:{}",
            self.project_id, self.thread_key, self.seq
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_keys_follow_the_spec() {
        assert_eq!(ThreadKey::thread("a").as_str(), "t:a");
        assert_eq!(ThreadKey::stage("w1", "s2").as_str(), "w:w1:s2");
        assert_eq!(ThreadKey::workflow("w1").to_string(), "w:w1");
    }

    #[test]
    fn context_refs_round_trip_with_colons_in_the_thread_key() {
        let r = ContextRef {
            project_id: "e2e".into(),
            thread_key: ThreadKey::stage("wf", "stage"),
            seq: 42,
        };
        assert_eq!(r.to_string(), "ctx:v1:e2e:w:wf:stage:42");
        assert_eq!(ContextRef::parse(&r.to_string()).unwrap(), r);
    }

    #[test]
    fn malformed_refs_are_invalid() {
        for raw in [
            "ctx:v2:p:t:a:1",
            "ctx:v1:p",
            "ctx:v1:p:t",
            "ctx:v1:p:t:a:x",
            "ctx:v1:p:z:a:1",
        ] {
            let parsed = ContextRef::parse(raw);
            assert!(matches!(parsed, Err(ContextError::Invalid(_))), "{raw}");
        }
        // An empty project is the "no project" id, which is valid.
        assert_eq!(
            ContextRef::parse("ctx:v1::t:a:1").unwrap().project_id,
            NO_PROJECT
        );
    }

    #[test]
    fn project_ids_default_and_refuse_colons() {
        assert_eq!(project_id(None).unwrap(), NO_PROJECT);
        assert_eq!(project_id(Some("")).unwrap(), NO_PROJECT);
        assert_eq!(project_id(Some("p1")).unwrap(), "p1");
        assert!(matches!(
            project_id(Some("a:b")),
            Err(ContextError::Invalid(_))
        ));
    }

    #[test]
    fn folder_names_are_short_hashes_and_seqs_sort() {
        let name = project_dir_name("e2e");
        assert_eq!(name.len(), 16);
        assert!(!name.contains("e2e"));
        assert_eq!(thread_dir_name(&ThreadKey::thread("x")).len(), 16);
        assert_eq!(pad(42), "00000000000000000042");
        assert!(pad(9) < pad(10));
    }
}
