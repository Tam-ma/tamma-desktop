//! The check of the git index for secret files (the `requires_clean_index` guard behind
//! `git diff`) is bounded by sizes, never by a clock: the same index gets the same answer on a
//! slow machine as on a fast one.
//!
//! Each case here runs with a walk budget of zero: a check that asked the clock would fail at
//! once. Each thing that must still ask has a control that differs only in that thing.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

#[path = "support/git_index.rs"]
mod git_index;
#[path = "support/gridcalc_v0154.rs"]
mod gridcalc;
use git_index::{index_v2, index_v2_of_size, index_v4, names, MAX_BYTES, MAX_ENTRIES};
use gridcalc::{git, layout, more, Layout};
use tamma_decide::matrix::Classification;

/// The line's classification with no time at all for walks.
fn with_no_time(l: &Layout, line: &str) -> Classification {
    l.classify_in(&l.git_ctx(true).with_walk_budget(Duration::ZERO), line)
}

fn index_path(l: &Layout) -> PathBuf {
    l.wt.join(".git/index")
}

#[track_caller]
fn diff_is_a_read(l: &Layout, what: &str) {
    let c = with_no_time(l, "git diff");
    assert_eq!((c.action_id.as_str(), c.level), ("git.read", 0), "{what}");
}

#[track_caller]
fn diff_asks(l: &Layout, what: &str) {
    let c = with_no_time(l, "git diff");
    assert_eq!((c.action_id.as_str(), c.level), ("shell.run", 85), "{what}");
}

#[test]
fn a_clean_index_is_a_read_however_slow_the_machine() {
    let l = layout();
    diff_is_a_read(&l, "a clean index");
}

/// Ask 44 failed on a slow Windows runner: `git diff` went to `shell.run` (85) once the clock
/// ran out. Its git parts are reads. (Off macOS and Linux other floors may hold other parts of
/// the line, so this looks at the git parts.)
#[test]
fn ask_44_git_parts_are_reads_however_slow_the_machine() {
    let l = layout();
    let c = with_no_time(&l, more::ASK44);
    let git_parts: Vec<_> = c
        .part_decisions
        .iter()
        .filter(|p| p.command == "git")
        .map(|p| (p.subcommand.as_deref(), p.action_id.as_str(), p.level))
        .collect();
    let diffs = git_parts.iter().filter(|p| p.0 == Some("diff")).count();
    assert!(diffs >= 2, "the line's diffs are read: {git_parts:?}");
    for part in &git_parts {
        assert_eq!((part.1, part.2), ("git.read", 0), "{git_parts:?}");
    }
}

#[test]
fn an_index_that_tracks_a_secret_file_asks() {
    let l = layout();
    std::fs::write(l.wt.join(".env"), "x\n").unwrap();
    diff_is_a_read(&l, "an untracked .env is not in the index");
    git(&l.wt, &["add", "-f", ".env"]);
    diff_asks(&l, "a tracked .env");
}

/// A full index is read to its last entry, and one entry more asks.
#[test]
fn an_index_is_read_up_to_the_entry_cap_and_asks_past_it() {
    let l = layout();
    let full = names(MAX_ENTRIES);
    std::fs::write(index_path(&l), index_v2(&full)).unwrap();
    diff_is_a_read(&l, "as many entries as the cap");

    let mut secret_last = full.clone();
    *secret_last.last_mut().unwrap() = "z/.env".into();
    std::fs::write(index_path(&l), index_v2(&secret_last)).unwrap();
    diff_asks(&l, "the last entry is a secret file");

    std::fs::write(index_path(&l), index_v2(&names(MAX_ENTRIES + 1))).unwrap();
    diff_asks(&l, "one entry past the cap");
}

#[test]
fn an_index_is_read_up_to_the_size_cap_and_asks_past_it() {
    let l = layout();
    std::fs::write(index_path(&l), index_v2_of_size(&names(3), MAX_BYTES)).unwrap();
    diff_is_a_read(&l, "as large as the cap");
    std::fs::write(index_path(&l), index_v2_of_size(&names(3), MAX_BYTES + 1)).unwrap();
    diff_asks(&l, "one byte past the cap");
}

/// A version 4 index shares name prefixes, so a small file can spell out far more names than
/// its size: the names it decodes to have the size cap too.
#[test]
fn a_small_index_that_decodes_to_more_names_than_the_size_cap_asks() {
    let l = layout();
    let name = "d/".repeat(2048);
    let fits = MAX_BYTES / name.len();
    for (entries, asks) in [(fits, false), (fits + 1, true)] {
        let index = index_v4(&name, entries);
        assert!(index.len() < MAX_BYTES / 10, "the file itself is small");
        std::fs::write(index_path(&l), index).unwrap();
        if asks {
            diff_asks(&l, "names past the size cap");
        } else {
            diff_is_a_read(&l, "names up to the size cap");
        }
    }
}

#[test]
fn an_index_that_cannot_be_read_asks() {
    let l = layout();
    diff_is_a_read(&l, "the index before");
    let index = index_path(&l);

    // A file this user may not open. Root may open any file, so root cannot check this one.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let before = std::fs::metadata(&index).unwrap().permissions();
        std::fs::set_permissions(&index, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&index).is_err() {
            diff_asks(&l, "an index this user may not open");
        }
        std::fs::set_permissions(&index, before).unwrap();
        diff_is_a_read(&l, "the same index, readable again");
    }

    std::fs::remove_file(&index).unwrap();
    std::fs::create_dir(&index).unwrap();
    diff_asks(&l, "a folder where the index should be");
}
