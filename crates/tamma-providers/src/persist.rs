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

/// [`tamma_core::act_events::STATE_WRITTEN`] for one write. Repeated successful saves of one
/// file fold into a count (the hub saves after every change). A failed save is never folded
/// into a success: it has its own key, and it is not marked foldable, so at its level in the
/// shipped matrix each failure is its own event.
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
        // Per file and status: the key stays in memory, never in the event.
        key: format!(
            "{}\0{}",
            path.to_string_lossy(),
            if ok { "ok" } else { "failed" }
        ),
        body,
        fold: ok,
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

    /// `bytes` bytes of state: a size no other test's state has, since the sink is
    /// process-wide and a path outside the home folder shows only as redacted.
    fn padded(bytes: usize) -> Vec<u8> {
        format!("{{\"pad\":\"{}\"}}", "x".repeat(bytes - 10)).into_bytes()
    }

    /// How many acts the recorded events of one size stand for, by status: each event is one
    /// act, or `coalesced` acts when it carries a folded burst.
    fn acts_by_status(events: &[tamma_core::act_own::OwnEvent], bytes: u64) -> (u64, u64) {
        let (mut ok, mut failed) = (0, 0);
        for e in events
            .iter()
            .filter(|e| e.event_type == act::STATE_WRITTEN && e.payload["bytes"] == bytes)
        {
            let n = e.payload["coalesced"].as_u64().unwrap_or(1);
            match e.payload["status"].as_str() {
                Some("ok") => ok += n,
                Some("failed") => failed += n,
                other => panic!("status {other:?}: {}", e.payload),
            }
        }
        (ok, failed)
    }

    /// A burst of saves folds per file: two state files that both show as redacted (outside
    /// the home folder) are counted apart, every write of each accounted for.
    #[test]
    fn saves_of_two_files_fold_per_file_even_when_both_show_redacted() {
        let _lock = tamma_core::act_own::test_lock();
        let (sink, seen) = tamma_core::act_own::collect_with_levels(matrix_level);
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.json"), dir.path().join("b.json"));
        for _ in 0..12 {
            write_bytes_atomic(&a, &padded(7001)).unwrap();
            write_bytes_atomic(&b, &padded(7002)).unwrap();
        }
        assert!(tamma_core::act_own::flush());
        drop(sink);
        let events = seen.lock().unwrap().clone();
        assert_eq!(acts_by_status(&events, 7001), (12, 0), "{events:?}");
        assert_eq!(acts_by_status(&events, 7002), (12, 0), "{events:?}");
        // Folded at `fs.write`'s real level: a burst, then a count, per file.
        let burst = tamma_core::act_own::BURST as usize + 1;
        assert!(events_of_size(&events, 7001) <= burst, "{events:?}");
        assert!(events_of_size(&events, 7002) <= burst, "{events:?}");
    }

    /// The shipped matrix's level, as the daemon's sink gives it: `fs.write` is above
    /// `COALESCE_MAX_LEVEL`, so only an act marked foldable folds.
    fn matrix_level(action_id: &str) -> Option<u8> {
        tamma_decide::matrix::effective_level(action_id).map(|(level, _)| level)
    }

    fn events_of_size(events: &[tamma_core::act_own::OwnEvent], bytes: u64) -> usize {
        events
            .iter()
            .filter(|e| e.event_type == act::STATE_WRITTEN && e.payload["bytes"] == bytes)
            .count()
    }

    /// A failed write is never folded into a later success: after ten saves, ten that fail
    /// (the folder refuses the temporary file) and one that succeeds again, the events still
    /// say ten failed.
    #[cfg(unix)]
    #[test]
    fn a_failed_save_is_reported_failed_even_inside_a_burst() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = tamma_core::act_own::test_lock();
        let (sink, seen) = tamma_core::act_own::collect_with_levels(matrix_level);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let content = padded(7003);
        for _ in 0..10 {
            write_bytes_atomic(&path, &content).unwrap();
        }
        let mode = |m| std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        for _ in 0..10 {
            assert!(write_bytes_atomic(&path, &content).is_err());
        }
        mode(0o700).unwrap();
        write_bytes_atomic(&path, &content).unwrap();
        assert!(tamma_core::act_own::flush());
        drop(sink);
        let events = seen.lock().unwrap().clone();
        assert_eq!(acts_by_status(&events, 7003), (11, 10), "{events:?}");
        // A failed save is not marked foldable: at `fs.write`'s real level each is its own event.
        let failed = events
            .iter()
            .filter(|e| e.payload["bytes"] == 7003 && e.payload["status"] == "failed")
            .count();
        assert_eq!(failed, 10, "{events:?}");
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
