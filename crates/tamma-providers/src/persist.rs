//! Atomic JSON persistence (write temp → fsync → rename → fsync dir). Every write is recorded
//! as Tamma's own act ([`tamma_core::act_events::STATE_WRITTEN`]).

use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::error::HubError;

pub fn write_atomic(path: &Path, value: &impl Serialize) -> Result<(), HubError> {
    write_bytes_atomic(path, &serde_json::to_vec_pretty(value)?)
}

/// Writes `bytes` to `path` as [`write_atomic`] does: owner-only, all or nothing. Records the
/// write, or its failure, as Tamma's own act.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), HubError> {
    let written = (|| -> Result<(), HubError> {
        let dir = path
            .parent()
            .ok_or_else(|| HubError::internal("state path has no parent"))?;
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".state-{}.tmp", uuid::Uuid::new_v4()));
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        replace_with(
            &tmp,
            path,
            |a, b| std::fs::rename(a, b),
            |t| std::fs::remove_file(t),
        )?;
        #[cfg(unix)]
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    record_state_written(path, bytes.len(), written.is_ok());
    written
}

/// [`tamma_core::act_events::STATE_WRITTEN`] for one write. Repeated saves of one file fold
/// into a count (the hub saves after every change).
fn record_state_written(path: &Path, bytes: usize, ok: bool) {
    let shown = tamma_core::act_events::shown_path(&path.to_string_lossy(), None);
    let mut body = serde_json::Map::new();
    body.insert("path".into(), serde_json::json!(shown));
    body.insert("bytes".into(), serde_json::json!(bytes));
    body.insert(
        "status".into(),
        serde_json::json!(if ok { "ok" } else { "failed" }),
    );
    tamma_core::act_own::record(tamma_core::act_own::OwnAct {
        event_type: tamma_core::act_events::STATE_WRITTEN,
        action_id: "fs.write",
        // Folded per file: the key stays in memory, never in the event.
        key: path.to_string_lossy().into_owned(),
        body,
        fold: true,
    });
}

/// Moves the written temporary file over `path`. When that fails the temporary file is
/// removed; when it cannot be, the error says so beside the rename's own.
fn replace_with(
    tmp: &Path,
    path: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    remove: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), HubError> {
    let Err(e) = rename(tmp, path) else {
        return Ok(());
    };
    let mut err = HubError::from(e);
    if let Err(left) = remove(tmp) {
        let name = tmp
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        err.message = format!(
            "{}; the temporary file {name} could not be removed: {}",
            err.message,
            left.kind()
        );
    }
    Err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_core::act_events as act;

    /// Every state file Tamma writes is recorded as its own act: which file (as an act event
    /// shows a path), how many bytes, and whether it was written.
    #[test]
    fn a_state_write_is_recorded_as_tammas_own_act() {
        let _lock = tamma_core::act_own::test_lock();
        let (sink, seen) = tamma_core::act_own::collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        // A size no other test's state has: the sink is process-wide, and a path outside the
        // home folder shows only as redacted.
        let content = format!("{{\"pad\":\"{}\"}}", "x".repeat(7911));
        write_bytes_atomic(&path, content.as_bytes()).unwrap();
        assert!(tamma_core::act_own::flush());
        drop(sink);
        let shown = act::shown_path(&path.to_string_lossy(), None);
        let events = seen.lock().unwrap().clone();
        let written: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == act::STATE_WRITTEN && e.payload["bytes"] == 7921)
            .collect();
        assert_eq!(written.len(), 1, "{events:?}");
        let stored = &written[0].payload;
        assert!(stored.get("dropped").is_none(), "{stored}");
        let p = act::full(act::STATE_WRITTEN, stored);
        assert_eq!(p["actionId"], "fs.write");
        assert_eq!(p["path"], shown);
        assert_eq!(p["status"], "ok");
        assert_eq!(p["actor"], "tamma");
        assert_eq!(p["decidedBy"], "tamma");
        assert_eq!(p["decision"], "auto");
        assert_eq!(std::fs::read(&path).unwrap(), content.as_bytes());
    }

    /// A rename that fails, leaving a temporary file that cannot be removed, reports both:
    /// the removal's failure is never dropped. A removed one reports the rename alone.
    #[test]
    fn a_failed_rename_reports_a_temporary_file_it_could_not_remove() {
        let tmp = Path::new("providers/.state-x.tmp");
        let path = Path::new("providers/state.json");
        let refused = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let busy = || std::io::Error::from(std::io::ErrorKind::ResourceBusy);

        let err = replace_with(tmp, path, |_, _| Err(refused()), |_| Err(busy())).unwrap_err();
        assert!(err.message.contains("permission denied"), "{}", err.message);
        assert!(
            err.message.contains(".state-x.tmp could not be removed"),
            "{}",
            err.message
        );
        assert!(err.message.contains("resource busy"), "{}", err.message);

        let err = replace_with(tmp, path, |_, _| Err(refused()), |_| Ok(())).unwrap_err();
        assert!(err.message.contains("permission denied"), "{}", err.message);
        assert!(
            !err.message.contains("could not be removed"),
            "{}",
            err.message
        );

        replace_with(tmp, path, |_, _| Ok(()), |_| Err(busy())).unwrap();
    }
}
