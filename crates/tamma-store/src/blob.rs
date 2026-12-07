//! Content-addressed blob files under `<state root>/blobs/`.
//!
//! Layout: `blobs/<first two hex chars>/<sha256 hex>`. A write goes to a private temp file in
//! `blobs/tmp/`, is fsynced, atomically renamed into place, and the parent directory is fsynced
//! so the name is durable *before* any SQLite row references it. Identical content always lands
//! on the same path, which gives deduplication for free. The SQLite `blobs` index (owned by the
//! store writer) tracks retention class, references and LRU order.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Result, StoreError};

/// Whether a blob may be evicted under storage pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    /// Durable document/checkpoint/effect inputs. Never evicted.
    Required,
    /// Logs, scrollback and render caches. LRU-evicted beyond the expendable cap.
    Expendable,
}

impl Retention {
    pub fn as_str(self) -> &'static str {
        match self {
            Retention::Required => "required",
            Retention::Expendable => "expendable",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "required" => Ok(Retention::Required),
            "expendable" => Ok(Retention::Expendable),
            other => Err(StoreError::Corrupt(format!(
                "unknown retention class `{other}`"
            ))),
        }
    }
}

/// A durable pointer to blob content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// Lowercase hex SHA-256 of the content.
    pub digest: String,
    pub size: u64,
    pub retention: Retention,
}

/// Result of looking a blob up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobLookup {
    Present(Vec<u8>),
    /// Known to the index but evicted (or lost) — callers render it as an expired artifact.
    Expired,
    /// Never stored.
    Missing,
}

/// Lowercase hex SHA-256.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn is_valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// File-level operations for the blob directory.
#[derive(Debug, Clone)]
pub struct BlobFiles {
    dir: PathBuf,
}

impl BlobFiles {
    pub fn new(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(dir.join("tmp"))?;
        Ok(BlobFiles { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path_for(&self, digest: &str) -> PathBuf {
        self.dir.join(&digest[..2]).join(digest)
    }

    /// Durably writes `data`; returns its digest and whether a file was created or replaced.
    pub fn write(&self, data: &[u8]) -> io::Result<(String, bool)> {
        let digest = sha256_hex(data);
        let dest = self.path_for(&digest);
        if existing_regular_file_matches(&dest, data.len() as u64, &digest) {
            return Ok((digest, false));
        }
        let tmp = self
            .dir
            .join("tmp")
            .join(format!("{}.part", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = private_create(&tmp)?;
            file.write_all(data)?;
            file.sync_all()?;
            drop(file);
            let parent = dest.parent().unwrap_or(&self.dir);
            fs::create_dir_all(parent)?;
            fs::rename(&tmp, &dest)?;
            sync_dir(parent)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map(|()| (digest, true))
    }

    /// Reads and verifies a blob. `Ok(None)` when the file does not exist.
    pub fn read_verified(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        match fs::read(self.path_for(digest)) {
            Ok(bytes) => {
                if sha256_hex(&bytes) == digest {
                    Ok(Some(bytes))
                } else {
                    Err(StoreError::BlobCorrupt {
                        digest: digest.to_owned(),
                    })
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn exists(&self, digest: &str) -> bool {
        self.path_for(digest).is_file()
    }

    pub fn remove(&self, digest: &str) -> io::Result<()> {
        match fs::remove_file(self.path_for(digest)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Deletes abandoned temp files from interrupted writes.
    pub fn sweep_tmp(&self) -> io::Result<usize> {
        let mut removed = 0;
        for entry in fs::read_dir(self.dir.join("tmp"))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Every published digest on disk.
    pub fn list(&self) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        for shard in fs::read_dir(&self.dir)? {
            let shard = shard?;
            let name = shard.file_name();
            let name = name.to_string_lossy();
            if name.len() != 2 || !shard.file_type()?.is_dir() {
                continue;
            }
            for file in fs::read_dir(shard.path())? {
                let file = file?;
                let digest = file.file_name().to_string_lossy().into_owned();
                if is_valid_digest(&digest) && digest.starts_with(name.as_ref()) {
                    out.push(digest);
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

fn existing_regular_file_matches(dest: &Path, expected_len: u64, expected_digest: &str) -> bool {
    let Ok(file) = tamma_core::private_dir::open_regular_nofollow(dest) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() != expected_len {
        return false;
    }
    let mut existing_digest = Sha256::new();
    let mut bounded = file.take(expected_len.saturating_add(1));
    match io::copy(&mut bounded, &mut existing_digest) {
        Ok(copied) => {
            copied == expected_len && hex::encode(existing_digest.finalize()) == expected_digest
        }
        Err(_) => false,
    }
}

fn private_create(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    // NTFS makes renames durable with the file metadata; directory handles cannot be fsynced.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_is_content_addressed_and_deduplicated() {
        let tmp = tempfile::tempdir().unwrap();
        let files = BlobFiles::new(tmp.path()).unwrap();
        let (d1, created1) = files.write(b"hello").unwrap();
        let (d2, created2) = files.write(b"hello").unwrap();
        assert_eq!(d1, d2);
        assert!(created1 && !created2);
        assert_eq!(d1, sha256_hex(b"hello"));
        assert_eq!(files.read_verified(&d1).unwrap().unwrap(), b"hello");
        assert_eq!(files.list().unwrap(), vec![d1.clone()]);
        assert!(files.path_for(&d1).starts_with(tmp.path().join(&d1[..2])));
    }

    #[test]
    fn detects_corruption_and_sweeps_temp() {
        let tmp = tempfile::tempdir().unwrap();
        let files = BlobFiles::new(tmp.path()).unwrap();
        let (d, _) = files.write(b"payload").unwrap();
        fs::write(files.path_for(&d), b"tampered").unwrap();
        assert!(matches!(
            files.read_verified(&d),
            Err(StoreError::BlobCorrupt { .. })
        ));
        fs::write(tmp.path().join("tmp/abandoned.part"), b"x").unwrap();
        assert_eq!(files.sweep_tmp().unwrap(), 1);
        assert_eq!(files.read_verified(&sha256_hex(b"nope")).unwrap(), None);
    }

    #[test]
    fn write_replaces_equal_length_corrupt_content() {
        let tmp = tempfile::tempdir().unwrap();
        let files = BlobFiles::new(tmp.path()).unwrap();
        let (digest, _) = files.write(b"hello").unwrap();
        fs::write(files.path_for(&digest), b"world").unwrap();

        assert_eq!(files.write(b"hello").unwrap(), (digest.clone(), true));
        assert_eq!(files.read_verified(&digest).unwrap().unwrap(), b"hello");
    }

    #[cfg(unix)]
    #[test]
    fn write_replaces_symlink_pointing_to_matching_content() {
        let tmp = tempfile::tempdir().unwrap();
        let files = BlobFiles::new(tmp.path()).unwrap();
        let digest = sha256_hex(b"hello");
        let target = tmp.path().join("external.txt");
        fs::write(&target, b"hello").unwrap();
        let dest = files.path_for(&digest);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &dest).unwrap();

        assert_eq!(files.write(b"hello").unwrap(), (digest.clone(), true));
        let meta = fs::symlink_metadata(&dest).unwrap();
        assert!(meta.file_type().is_file());
        assert!(!meta.file_type().is_symlink());
        assert_eq!(files.read_verified(&digest).unwrap().unwrap(), b"hello");
    }
}
