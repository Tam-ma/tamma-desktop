//! Durable consumer cursors for `wait` / `listen`.
//!
//! A cursor is scoped to `(server, tenant, project, agent, mode, filter)`; its file name is a
//! digest of that scope, so two scopes never share state. Each mode holds its own OS file lock
//! for the lifetime of the consumer process (released automatically if the process dies), and
//! the cursor is replaced atomically (temp file + fsync + rename). The cursor advances only
//! after the handler succeeded, so a crash between delivery and checkpoint redelivers —
//! handlers must deduplicate by event id.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::crypto::sha256_hex;
use crate::error::{LawhError, Result};

/// Consumer mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Wait,
    Listen,
}

/// Cursor scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorScope {
    pub server: String,
    pub tenant: String,
    pub project: String,
    pub agent: String,
    pub mode: Mode,
    pub filter: String,
}

impl CursorScope {
    fn file_stem(&self) -> Result<String> {
        Ok(sha256_hex(serde_json::to_string(self)?.as_bytes())[..32].to_owned())
    }
}

/// Directory of cursor files.
#[derive(Debug, Clone)]
pub struct CursorStore {
    dir: PathBuf,
}

/// An exclusive, process-lifetime claim on one scope.
#[derive(Debug)]
pub struct CursorLock {
    _lock: File,
    path: PathBuf,
    scope: CursorScope,
}

#[derive(Debug, Serialize, Deserialize)]
struct CursorFile {
    scope: CursorScope,
    seq: i64,
}

impl CursorStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<CursorStore> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(CursorStore { dir })
    }

    /// Takes the scope's lock without blocking (`LAWH.CURSOR.LOCKED` if another consumer
    /// holds it).
    pub fn lock(&self, scope: &CursorScope) -> Result<CursorLock> {
        let stem = scope.file_stem()?;
        let lock_path = self.dir.join(format!("{stem}.lock"));
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(LawhError::conflict(
                    "LAWH.CURSOR.LOCKED",
                    "another consumer holds this cursor",
                ));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        }
        Ok(CursorLock {
            _lock: file,
            path: self.dir.join(format!("{stem}.json")),
            scope: scope.clone(),
        })
    }
}

impl CursorLock {
    /// The stored sequence (`None` when never initialized).
    pub fn read(&self) -> Result<Option<i64>> {
        match fs::read(&self.path) {
            Ok(bytes) => {
                let f: CursorFile = serde_json::from_slice(&bytes)?;
                if f.scope != self.scope {
                    return Err(LawhError::internal("cursor scope mismatch"));
                }
                Ok(Some(f.seq))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Atomically replaces the cursor.
    pub fn advance(&self, seq: i64) -> Result<()> {
        write_atomic(
            &self.path,
            &serde_json::to_vec(&CursorFile {
                scope: self.scope.clone(),
                seq,
            })?,
        )
    }

    /// One consume step: fetch after the cursor (initializing from `head` when missing),
    /// hand each event to `handler`, advance only past successfully handled events.
    pub fn consume(
        &self,
        head: i64,
        fetch: &mut dyn FnMut(i64) -> Result<Vec<(i64, Value)>>,
        handler: &mut dyn FnMut(i64, &Value) -> std::result::Result<(), String>,
    ) -> Result<usize> {
        let after = match self.read()? {
            Some(s) => s,
            None => {
                self.advance(head)?;
                head
            }
        };
        let mut handled = 0;
        for (seq, event) in fetch(after)? {
            if handler(seq, &event).is_err() {
                break;
            }
            self.advance(seq)?;
            handled += 1;
        }
        Ok(handled)
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
