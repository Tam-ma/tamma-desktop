//! "No space left on device": the typed `disk.full` outcome (#200).
//!
//! An agent, a tool or Tamma itself that runs out of disk space stops with this outcome instead
//! of a generic failure. It never fails silently, and it never moves the work to another disk
//! without saying so: the outcome names the cleanup action that frees space
//! ([`CLEANUP_ACTION`]) and the steps that do it ([`FREE_SPACE_FLOW`]).
//!
//! Only this module reads the error or its text; everything downstream matches the typed kind.

/// The outcome's stable name.
pub const OUTCOME: &str = "disk.full";

/// The action the outcome offers: clear the build outputs Tamma knows can be rebuilt.
pub const CLEANUP_ACTION: &str = "cache.clear.rebuildable";

/// The steps of the Free space flow. Each is a storage call; which rows to clear is the
/// caller's choice (the agent picks the tools, the person confirms).
///
/// | Step | Call |
/// |---|---|
/// | `measure` | `storage.refresh` |
/// | `show` | `storage.report` (sizes per category and the free space on each disk) |
/// | `confirm` | `storage.clear.preview` (what will go, with a token) |
/// | `clear` | `storage.clear` (that token) |
/// | `re-measure` | started by the clear itself |
pub const FREE_SPACE_FLOW: [&str; 5] = ["measure", "show", "confirm", "clear", "re-measure"];

/// ENOSPC on Unix-like systems (Linux, macOS and the BSDs all use 28).
#[cfg(unix)]
const ENOSPC: i32 = 28;
/// `ERROR_HANDLE_DISK_FULL` and `ERROR_DISK_FULL` on Windows.
#[cfg(windows)]
const WIN_DISK_FULL: [i32; 2] = [39, 112];

/// Whether `e` is the system saying the disk is full.
pub fn is_no_space(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::StorageFull {
        return true;
    }
    match e.raw_os_error() {
        #[cfg(unix)]
        Some(code) => code == ENOSPC,
        #[cfg(windows)]
        Some(code) => WIN_DISK_FULL.contains(&code),
        #[cfg(not(any(unix, windows)))]
        Some(_) => false,
        None => false,
    }
}

/// Whether a tool's failure text (stderr, an error line) says the disk is full: the C
/// library's "No space left on device", the `ENOSPC` code a Node tool prints, or the Windows
/// "There is not enough space on the disk".
pub fn mentions_no_space(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no space left on device")
        || lower.contains("not enough space on the disk")
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "ENOSPC")
}

/// The outcome as a small JSON object for an event or a reply: what happened and what frees
/// space. Never a path.
pub fn outcome_json() -> serde_json::Value {
    serde_json::json!({
        "outcome": OUTCOME,
        "offers": CLEANUP_ACTION,
        "flow": FREE_SPACE_FLOW,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_systems_no_space_errors_are_recognized() {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(is_no_space(&full));
        #[cfg(unix)]
        assert!(is_no_space(&std::io::Error::from_raw_os_error(28)));
        #[cfg(windows)]
        {
            assert!(is_no_space(&std::io::Error::from_raw_os_error(112)));
            assert!(is_no_space(&std::io::Error::from_raw_os_error(39)));
        }
        assert!(!is_no_space(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
        assert!(!is_no_space(&std::io::Error::from_raw_os_error(2)));
    }

    #[test]
    fn no_space_text_is_recognized_and_lookalikes_are_not() {
        for yes in [
            "error: failed to write `/x/target/debug/deps/a.rlib`: No space left on device (os error 28)",
            "npm ERR! code ENOSPC",
            "Error: ENOSPC: no space left on device, write",
            "There is not enough space on the disk. (os error 112)",
        ] {
            assert!(mentions_no_space(yes), "{yes}");
        }
        for no in [
            "",
            "rate limited",
            "ENOSPCX is not a code",
            "the workspace has space for more files",
        ] {
            assert!(!mentions_no_space(no), "{no}");
        }
    }

    #[test]
    fn the_outcome_names_the_cleanup_and_the_flow_and_no_path() {
        let v = outcome_json();
        assert_eq!(v["outcome"], "disk.full");
        assert_eq!(v["offers"], "cache.clear.rebuildable");
        assert_eq!(v["flow"][0], "measure");
        assert_eq!(v["flow"][4], "re-measure");
        assert!(!v.to_string().contains('/'));
    }
}
