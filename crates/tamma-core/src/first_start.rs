//! A program's first start after it is downloaded waits for the antivirus scan (Microsoft
//! Defender on Windows), which can take longer than a quick check such as `--version` allows;
//! once the scan is done it starts quickly. A check that timed out is tried again once with
//! [`FIRST_START_TIMEOUT`], so a person who opens Tamma right after installing a tool sees its
//! version rather than "Version check timed out". The daemon's check and Desktop's own use it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

/// How long the one retry of a timed-out check waits.
pub const FIRST_START_TIMEOUT: Duration = Duration::from_secs(30);

/// What identifies one build of an executable: replacing it, even in place, changes this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Build {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, i64, i64),
}

impl Build {
    fn of(meta: &std::fs::Metadata) -> Build {
        Build {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            unix: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        }
    }
}

/// Whether a check of `program` that timed out is tried again with [`FIRST_START_TIMEOUT`]:
/// once for each build of a program, so one that never answers costs the longer wait only
/// on its first check, not on every one.
pub fn retry_slow_start(program: &Path) -> bool {
    static RETRIED: Mutex<BTreeMap<PathBuf, Build>> = Mutex::new(BTreeMap::new());
    let Ok(meta) = std::fs::metadata(program) else {
        return true;
    };
    let build = Build::of(&meta);
    let mut retried = RETRIED.lock().unwrap_or_else(PoisonError::into_inner);
    retried.insert(program.to_path_buf(), build) != Some(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_build_of_a_program_is_tried_again_once() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tool");
        std::fs::write(&program, "one").unwrap();
        assert!(retry_slow_start(&program), "the first slow start");
        assert!(!retry_slow_start(&program), "the same build again");
        // An update (here a longer file) is a new build.
        std::fs::write(&program, "update").unwrap();
        assert!(retry_slow_start(&program));
        assert!(!retry_slow_start(&program));
        // Gone since it was found: its retry fails as "not found", as the first start did.
        let gone = dir.path().join("gone");
        assert!(retry_slow_start(&gone));
        assert!(retry_slow_start(&gone));
    }
}
