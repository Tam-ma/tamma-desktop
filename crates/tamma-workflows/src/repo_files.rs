//! Writing documents' files into a run's own worktree without ever leaving it, all or
//! nothing. Every docs writer (the spec flow's, and the flows built on it) goes through
//! [`write_all`].
//!
//! * A path is relative and made of plain names only ([`safe_relative`]): no `..`, no root,
//!   no dot-folder or dot-file (`.git`, `.github`, `.tamma`, …), no name ending in a dot or a
//!   space, no 8.3 short name (`GITHUB~1`), and no Windows device name ([`reserved_name`]).
//! * Before anything is written, every path is checked ([`plan`]): no part of it may be a
//!   link (or, on Windows, a junction or other reparse point), a folder on the way may not be
//!   a file, and the file itself may not exist, except one whose bytes are exactly what an
//!   earlier docs step recorded writing (`replaceable`). One refusal means nothing is written.
//! * Then the files are written ([`write_planned`]): missing folders are created one at a
//!   time, a new file is created with `create_new`, and a replaced file is written to a new
//!   temporary file in its folder and renamed over the old one, so it is never missing.
//! * Each folder and file is recorded the moment it lands ([`WriteLog`]): one
//!   `WORKFLOW.DOCS.PATH_WRITTEN` event, and the file's SHA-256 in the step's own output, so a
//!   retry in the same worktree may replace it. A step that fails afterwards rolls its own
//!   changes back ([`WriteLog::roll_back`]) and records one `WORKFLOW.DOCS.ROLLED_BACK` event
//!   naming every path it wrote.
//!
//! The walk starts at the canonical worktree and accepts only plain names that are not links,
//! so a path cannot resolve outside it.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

/// Why the files were not written. None of them names the path (errors reach events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Not a plain relative path (`..`, a root, a dot name, a short name or a device name).
    Unsafe,
    /// A part of the path is a link or a junction.
    Outside,
    /// The file (or a folder on its way) exists and Tamma did not write it as it is now.
    Exists,
    /// The file system refused.
    Io,
}

/// A digit Windows reads in a `COM`/`LPT` device name: `1`–`9` and the superscripts `¹²³`.
fn device_digit(c: char) -> bool {
    matches!(c, '1'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}')
}

/// A Windows device name (`con`, `conin$`, `aux`, `com1`, `lpt²`, …), whatever its case and
/// extension: such a file cannot be created on Windows and opens the device instead.
pub(crate) fn reserved_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_lowercase();
    matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) || ["com", "lpt"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|n| {
            let mut chars = n.chars();
            chars.next().is_some_and(device_digit) && chars.next().is_none()
        })
    })
}

/// A name Windows would shorten or alias: one ending in a dot or a space (Windows drops
/// them), or with `~` and a digit in it (an 8.3 short name such as `GITHUB~1`, which can
/// name a dot-folder).
fn aliased_name(name: &str) -> bool {
    name.ends_with(['.', ' '])
        || name
            .as_bytes()
            .windows(2)
            .any(|w| w[0] == b'~' && w[1].is_ascii_digit())
}

/// A relative path of plain names that stays in the repository and out of its tool folders.
pub(crate) fn safe_relative(path: &str) -> bool {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.contains(['\\', ':', '\0'])
        || trimmed.starts_with('/')
    {
        return false;
    }
    Path::new(trimmed).components().all(|c| match c {
        Component::Normal(name) => name.to_str().is_some_and(|n| {
            !n.starts_with('.') && !n.trim().is_empty() && !reserved_name(n) && !aliased_name(n)
        }),
        _ => false,
    })
}

/// Whether `meta` is a link: a symbolic link, or on Windows any reparse point (a junction).
fn linked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// One file a docs step will write, checked before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Planned {
    /// The path relative to the worktree.
    pub path: String,
    /// The bytes to write.
    pub content: Vec<u8>,
    /// The bytes of the file it replaces (one Tamma wrote), or none for a new file.
    pub replaces: Option<Vec<u8>>,
}

/// Checks every file before any is written: see the module docs. One refusal refuses all.
pub(crate) fn plan(
    root: &Path,
    files: &[(String, String)],
    replaceable: impl Fn(&str, &[u8]) -> bool,
) -> Result<Vec<Planned>, Refused> {
    let root = root.canonicalize().map_err(|_| Refused::Io)?;
    let mut planned = Vec::with_capacity(files.len());
    for (path, content) in files {
        if !safe_relative(path) {
            return Err(Refused::Unsafe);
        }
        let path = path.trim_end_matches('/').to_owned();
        let mut at = root.clone();
        let mut missing = false;
        for part in Path::new(&path).components() {
            at.push(part);
            if missing {
                continue;
            }
            match std::fs::symlink_metadata(&at) {
                Ok(meta) if linked(&meta) => return Err(Refused::Outside),
                Ok(meta) if meta.is_dir() && at != root.join(&path) => {}
                Ok(meta) if meta.is_file() && at == root.join(&path) => {}
                // A folder on the way that is a file, or something other than a file where
                // the file goes.
                Ok(_) => return Err(Refused::Exists),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = true,
                Err(_) => return Err(Refused::Io),
            }
        }
        let replaces = if missing {
            None
        } else {
            let mut current = Vec::new();
            std::fs::File::open(&at)
                .and_then(|mut f| f.read_to_end(&mut current))
                .map_err(|_| Refused::Io)?;
            if !replaceable(&path, &current) {
                return Err(Refused::Exists);
            }
            Some(current)
        };
        planned.push(Planned {
            path,
            content: content.clone().into_bytes(),
            replaces,
        });
    }
    Ok(planned)
}

/// Writes what [`plan`] accepted, recording each folder and file as it lands. On an error the
/// caller rolls back what was recorded ([`WriteLog::roll_back`]).
pub(crate) fn write_planned(
    root: &Path,
    planned: &[Planned],
    log: &mut WriteLog<'_>,
) -> Result<(), Refused> {
    let root = root.canonicalize().map_err(|_| Refused::Io)?;
    for file in planned {
        let relative = Path::new(&file.path);
        let mut at = root.clone();
        let mut made = PathBuf::new();
        for part in relative.parent().into_iter().flat_map(Path::components) {
            at.push(part);
            made.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(meta) if meta.is_dir() && !linked(&meta) => {}
                Ok(meta) if linked(&meta) => return Err(Refused::Outside),
                Ok(_) => return Err(Refused::Exists),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&at).map_err(|_| Refused::Io)?;
                    log.record_doc_write(Wrote::Folder(made.to_string_lossy().into_owned()), None)?;
                }
                Err(_) => return Err(Refused::Io),
            }
        }
        let target = at.join(relative.file_name().ok_or(Refused::Unsafe)?);
        match &file.replaces {
            Some(previous) => log.put_over(
                &target,
                &file.content,
                Some(Wrote::Replaced {
                    path: file.path.clone(),
                    previous: previous.clone(),
                }),
            )?,
            None => {
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                let mut out = opts.open(&target).map_err(|e| match e.kind() {
                    std::io::ErrorKind::AlreadyExists => Refused::Exists,
                    _ => Refused::Io,
                })?;
                log.record_doc_write(Wrote::File(file.path.clone()), Some(&file.content))?;
                out.write_all(&file.content).map_err(|_| Refused::Io)?;
                out.sync_all().map_err(|_| Refused::Io)?;
            }
        }
    }
    Ok(())
}

/// Checks every file, then writes them all: nothing is written unless every path passes.
pub(crate) fn write_all(
    root: &Path,
    files: &[(String, String)],
    replaceable: impl Fn(&str, &[u8]) -> bool,
    log: &mut WriteLog<'_>,
) -> Result<(), Refused> {
    let planned = plan(root, files, replaceable)?;
    write_planned(root, &planned, log)
}

/// The event each change on disk records as it lands: no write is ever un-evented.
pub const PATH_WRITTEN_EVENT: &str = "WORKFLOW.DOCS.PATH_WRITTEN";
/// The one event a failed docs step records: every path it had written, and which of them it
/// rolled back.
pub const ROLLED_BACK_EVENT: &str = "WORKFLOW.DOCS.ROLLED_BACK";

/// One change a docs step made on disk, relative to the worktree, in the order it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wrote {
    /// A folder it created.
    Folder(String),
    /// A file it created.
    File(String),
    /// A file of its own (an earlier docs step's, unchanged) it replaced, with the old bytes.
    Replaced { path: String, previous: Vec<u8> },
}

impl Wrote {
    pub(crate) fn path(&self) -> &str {
        match self {
            Wrote::Folder(p) | Wrote::File(p) | Wrote::Replaced { path: p, .. } => p,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Wrote::Folder(_) => "folder",
            Wrote::File(_) => "file",
            Wrote::Replaced { .. } => "replaced",
        }
    }
}

/// What a rollback did: the paths it undid and the ones it had to keep.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RolledBack {
    pub undone: Vec<String>,
    pub kept: Vec<String>,
}

/// The per-write recorder every docs writer passes to [`write_all`]: it records each folder
/// and file as it lands and keeps the list, so a failed step can roll its own changes back
/// and name them.
pub(crate) struct WriteLog<'a> {
    sink: Option<(
        &'a crate::Workflows,
        &'a crate::engine::WorkflowRow,
        &'a str,
    )>,
    wrote: Vec<Wrote>,
}

impl<'a> WriteLog<'a> {
    pub(crate) fn new(
        workflows: &'a crate::Workflows,
        run: &'a crate::engine::WorkflowRow,
        stage_id: &'a str,
    ) -> Self {
        Self {
            sink: Some((workflows, run, stage_id)),
            wrote: Vec::new(),
        }
    }

    /// A log that keeps the list but records nothing (unit tests of the file rules).
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self {
            sink: None,
            wrote: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn wrote(&self) -> &[Wrote] {
        &self.wrote
    }

    /// Every path written so far, folders included, in order.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.wrote.iter().map(|w| w.path().to_owned()).collect()
    }

    /// Records one change the moment it lands: kept for a rollback; one
    /// [`PATH_WRITTEN_EVENT`]; and, for a file, its SHA-256 in the step's output (`hashes`),
    /// in the same transaction, so a retry may replace it. If this cannot be recorded the
    /// write fails, and the caller rolls it back.
    fn record_doc_write(&mut self, change: Wrote, content: Option<&[u8]>) -> Result<(), Refused> {
        let (path, kind) = (change.path().to_owned(), change.kind());
        self.wrote.push(change);
        let Some((workflows, run, stage_id)) = self.sink else {
            return Ok(());
        };
        let hash = content.map(digest);
        workflows
            .tx(|tx| {
                if let Some(hash) = &hash {
                    let mut outputs = crate::engine::load_workflow(tx, &run.workflow_id)?.outputs;
                    let stage = outputs
                        .entry(stage_id.to_owned())
                        .or_insert_with(|| json!({}));
                    if !stage["hashes"].is_object() {
                        stage["hashes"] = json!({});
                    }
                    stage["hashes"][path.as_str()] = Value::String(hash.clone());
                    tx.execute(
                        "UPDATE workflows SET outputs = ?2 WHERE workflow_id = ?1",
                        rusqlite::params![run.workflow_id, serde_json::to_string(&outputs)?],
                    )?;
                }
                crate::engine::wf_event(
                    tx,
                    PATH_WRITTEN_EVENT,
                    run,
                    "running",
                    json!({"stage_id": stage_id, "path": path, "kind": kind}),
                )
            })
            .map_err(|_| Refused::Io)
    }

    /// Puts `bytes` at `target` without the target ever being missing: a new temporary file
    /// in the same folder, renamed over it. `change` is recorded once it lands; a rollback
    /// restoring old bytes passes none, and records them in its own event.
    fn put_over(
        &mut self,
        target: &Path,
        bytes: &[u8],
        change: Option<Wrote>,
    ) -> Result<(), Refused> {
        let dir = target.parent().ok_or(Refused::Unsafe)?;
        let temp = dir.join(format!(".tamma-{}.tmp", uuid::Uuid::now_v7().simple()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        let written = opts.open(&temp).and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        });
        if written.is_err() || injected_rename_failure() || std::fs::rename(&temp, target).is_err()
        {
            let _ = std::fs::remove_file(&temp);
            return Err(Refused::Io);
        }
        match change {
            Some(change) => self.record_doc_write(change, Some(bytes)),
            None => Ok(()),
        }
    }

    /// Undoes every recorded change, newest first: removes the files and then the folders it
    /// created and puts back the bytes of a file it replaced. It never follows a link and
    /// never removes a folder that is not empty: what it cannot undo is kept and named. Then it
    /// records one [`ROLLED_BACK_EVENT`] with every path written, the failure's code, and what
    /// was undone and kept.
    pub(crate) fn roll_back(&mut self, root: &Path, code: &str) -> RolledBack {
        let mut done = RolledBack::default();
        let written = self.paths();
        for change in std::mem::take(&mut self.wrote).into_iter().rev() {
            let path = change.path().to_owned();
            let undone = match inside(root, &path) {
                None => false,
                Some(at) => match &change {
                    Wrote::Folder(_) => {
                        std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir() && !linked(&m))
                            && std::fs::remove_dir(&at).is_ok()
                    }
                    Wrote::File(_) => {
                        std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_file() && !linked(&m))
                            && std::fs::remove_file(&at).is_ok()
                    }
                    Wrote::Replaced { previous, .. } => {
                        std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_file() && !linked(&m))
                            && self.put_over(&at, previous, None).is_ok()
                    }
                },
            };
            if undone {
                done.undone.push(path);
            } else {
                done.kept.push(path);
            }
        }
        if let Some((workflows, run, stage_id)) = self.sink {
            // Best effort: the step's own failure is what the caller reports.
            let _ = workflows.tx(|tx| {
                crate::engine::wf_event(
                    tx,
                    ROLLED_BACK_EVENT,
                    run,
                    "running",
                    json!({
                        "stage_id": stage_id,
                        "error_code": code,
                        "written": written,
                        "rolled_back": done.undone,
                        "kept": done.kept,
                    }),
                )
            });
        }
        done
    }
}

#[cfg(test)]
thread_local! {
    /// Test seam: the next renames in [`WriteLog::put_over`] fail, as a full disk would.
    static FAIL_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test asked the rename to fail (always false outside tests).
fn injected_rename_failure() -> bool {
    #[cfg(test)]
    {
        FAIL_RENAME.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// `relative` inside the canonical `root`, if no folder on the way to it is a link.
fn inside(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut at = root.canonicalize().ok()?;
    let relative = Path::new(relative);
    for part in relative.parent().into_iter().flat_map(Path::components) {
        let Component::Normal(name) = part else {
            return None;
        };
        at.push(name);
        let meta = std::fs::symlink_metadata(&at).ok()?;
        if linked(&meta) || !meta.is_dir() {
            return None;
        }
    }
    Some(at.join(relative.file_name()?))
}

/// The hex SHA-256 of a file's bytes, as docs steps record what they wrote.
pub(crate) fn digest(content: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(content))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(p, c)| ((*p).to_owned(), (*c).to_owned()))
            .collect()
    }

    fn never(_: &str, _: &[u8]) -> bool {
        false
    }

    /// Every path under `root`, relative, sorted: what a refused step must leave unchanged.
    fn tree(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
                let meta = std::fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() && !linked(&meta) {
                    stack.push(path);
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn device_names_are_reserved_in_any_case_and_with_any_extension() {
        for name in [
            "con",
            "CON",
            "Aux.md",
            "nul.txt",
            "prn",
            "com1",
            "COM9.md",
            "lpt1",
            "lpt9.tar.gz",
            "con .md",
            "com\u{b9}",
            "COM\u{b2}.md",
            "lpt\u{b3}.txt",
            "conin$",
            "CONOUT$.md",
        ] {
            assert!(reserved_name(name), "{name}");
        }
        for name in [
            "console",
            "com0",
            "com10",
            "com\u{b9}\u{b9}",
            "lpt",
            "conin",
            "auxiliary.md",
            "invoice-export.md",
        ] {
            assert!(!reserved_name(name), "{name}");
        }
    }

    #[test]
    fn only_plain_relative_paths_outside_tool_folders_are_safe() {
        for ok in [
            "docs/epics",
            "docs/stories/a-1-b.md",
            "planning/epics/",
            "docs/v1.2/a.md",
            "docs/a~b.md",
        ] {
            assert!(safe_relative(ok), "{ok}");
        }
        for bad in [
            "",
            "/abs/epics",
            "../epics",
            "docs/../../x",
            ".github/workflows",
            "docs/.git/x",
            ".tamma/epics",
            ".ssh/epics",
            "docs/con.md",
            "docs/aux/x.md",
            "docs/conout$/x.md",
            "docs/com\u{b9}.md",
            "c:/epics",
            "C:foo",
            "\\\\server\\share",
            "\\..\\x",
            "docs\\epics",
            // Windows drops a trailing dot or space: `docs.` is `docs`, `x ` is `x`.
            "docs./a.md",
            "docs /a.md",
            "docs/a.md.",
            "docs/a.md ",
            // 8.3 short names can name another folder (`GITHUB~1` is `.github`).
            "GITHUB~1/workflows/x.md",
            "docs/EPICS~2/a.md",
            "docs/a~1.md",
        ] {
            assert!(!safe_relative(bad), "{bad}");
        }
    }

    #[test]
    fn each_folder_and_file_is_recorded_as_it_lands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/epics/a.md", "one"), ("docs/stories/b.md", "two")]);
        write_all(root, &batch, never, &mut log).unwrap();
        // The existing `docs` folder is not Tamma's: it is not recorded.
        assert_eq!(
            log.paths(),
            [
                "docs/epics",
                "docs/epics/a.md",
                "docs/stories",
                "docs/stories/b.md"
            ]
        );
        assert_eq!(std::fs::read(root.join("docs/epics/a.md")).unwrap(), b"one");
    }

    #[test]
    fn only_a_file_with_the_recorded_bytes_is_replaced_and_it_is_never_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_all(root, &files(&[("docs/a.md", "one")]), never, &mut log).unwrap();
        assert_eq!(
            write_all(root, &files(&[("docs/a.md", "two")]), never, &mut log),
            Err(Refused::Exists)
        );
        assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"one");
        let mut log = WriteLog::detached();
        write_all(
            root,
            &files(&[("docs/a.md", "two")]),
            |p, b| p == "docs/a.md" && b == b"one",
            &mut log,
        )
        .unwrap();
        assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"two");
        assert_eq!(
            log.wrote(),
            [Wrote::Replaced {
                path: "docs/a.md".into(),
                previous: b"one".to_vec()
            }]
        );
        // Replaced by a rename: no temporary file is left behind.
        assert_eq!(tree(root), ["docs", "docs/a.md"]);
    }

    #[test]
    fn a_replace_that_fails_leaves_the_old_file_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_all(root, &files(&[("docs/a.md", "one")]), never, &mut log).unwrap();
        FAIL_RENAME.with(|f| f.set(true));
        let mut log = WriteLog::detached();
        let result = write_all(root, &files(&[("docs/a.md", "two")]), |_, _| true, &mut log);
        FAIL_RENAME.with(|f| f.set(false));
        assert_eq!(result, Err(Refused::Io));
        // Never removed first: the old file is whole, and no temporary file is left.
        assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"one");
        assert_eq!(tree(root), ["docs", "docs/a.md"]);
        assert!(log.wrote().is_empty());
    }

    #[test]
    fn one_refused_path_means_nothing_is_written() {
        for (setup, batch, why) in [
            // A hand-written file where the second file goes.
            (
                &[("docs/b.md", "HUMAN")][..],
                &[("docs/new/a.md", "a"), ("docs/b.md", "b")][..],
                Refused::Exists,
            ),
            // A folder on the way that is a file.
            (
                &[("docs/epics", "a file")][..],
                &[("other/a.md", "a"), ("docs/epics/b.md", "b")][..],
                Refused::Exists,
            ),
            // A folder where the file goes.
            (
                &[("docs/b.md/keep", "x")][..],
                &[("docs/a.md", "a"), ("docs/b.md", "b")][..],
                Refused::Exists,
            ),
            // An unsafe name anywhere in the batch.
            (
                &[][..],
                &[("docs/a.md", "a"), (".github/b.md", "b")][..],
                Refused::Unsafe,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            for (path, content) in setup {
                std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
                std::fs::write(root.join(path), content).unwrap();
            }
            let before = tree(root);
            let mut log = WriteLog::detached();
            assert_eq!(write_all(root, &files(batch), never, &mut log), Err(why));
            assert!(log.wrote().is_empty(), "{batch:?}");
            assert_eq!(tree(root), before, "{batch:?}");
        }
    }

    #[test]
    fn a_write_that_fails_partway_is_rolled_back_to_what_was_there() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("docs/epics")).unwrap();
        std::fs::write(root.join("docs/epics/old.md"), "tamma's earlier file").unwrap();
        let batch = files(&[
            ("docs/epics/old.md", "new"),
            ("docs/stories/s/b.md", "b"),
            ("docs/stories/c.md", "c"),
        ]);
        let planned = plan(root, &batch, |_, _| true).unwrap();
        let before = tree(root);
        // The third file's place is taken after the check: the write stops there.
        std::fs::create_dir_all(root.join("docs/stories")).unwrap();
        std::fs::write(root.join("docs/stories/c.md"), "RACED").unwrap();
        let mut log = WriteLog::detached();
        assert_eq!(
            write_planned(root, &planned, &mut log),
            Err(Refused::Exists)
        );
        assert_eq!(
            log.paths(),
            ["docs/epics/old.md", "docs/stories/s", "docs/stories/s/b.md"]
        );
        let done = log.roll_back(root, "DOCS.FILE_EXISTS");
        assert_eq!(
            done.undone,
            ["docs/stories/s/b.md", "docs/stories/s", "docs/epics/old.md"]
        );
        assert!(done.kept.is_empty());
        assert_eq!(
            std::fs::read_to_string(root.join("docs/epics/old.md")).unwrap(),
            "tamma's earlier file"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("docs/stories/c.md")).unwrap(),
            "RACED"
        );
        let mut after = tree(root);
        after.retain(|p| !p.starts_with("docs/stories"));
        let mut expected = before;
        expected.retain(|p| !p.starts_with("docs/stories"));
        assert_eq!(after, expected);
        assert!(log.wrote().is_empty());
    }

    #[test]
    fn a_rollback_keeps_a_folder_someone_else_wrote_into() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_all(root, &files(&[("docs/s/b.md", "b")]), never, &mut log).unwrap();
        std::fs::write(root.join("docs/s/later.md"), "LATER").unwrap();
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.undone, ["docs/s/b.md"]);
        assert_eq!(done.kept, ["docs/s", "docs"]);
        assert!(root.join("docs/s/later.md").is_file());
    }

    #[test]
    fn a_rollback_removes_every_folder_it_made() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_all(root, &files(&[("docs/epics/a.md", "a")]), never, &mut log).unwrap();
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.undone, ["docs/epics/a.md", "docs/epics", "docs"]);
        assert!(done.kept.is_empty());
        assert!(tree(root).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_anywhere_on_the_path_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        // A linked folder on the way.
        std::os::unix::fs::symlink(outside.path(), root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("a/first.md", "1"), ("docs/epics/a.md", "x")]);
        assert_eq!(
            write_all(root, &batch, never, &mut log),
            Err(Refused::Outside)
        );
        assert!(!root.join("a").exists());
        // A linked file where the file goes.
        std::fs::remove_file(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("docs/epics")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("docs/epics/a.md")).unwrap();
        assert_eq!(
            write_all(root, &batch, |_, _| true, &mut log),
            Err(Refused::Outside)
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
        assert!(log.wrote().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_after_the_check_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let planned = plan(root, &files(&[("docs/a.md", "x")]), never).unwrap();
        std::fs::remove_dir(root.join("docs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        assert_eq!(
            write_planned(root, &planned, &mut log),
            Err(Refused::Outside)
        );
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        // And a folder on the way that became a file.
        std::fs::remove_file(root.join("docs")).unwrap();
        std::fs::write(root.join("docs"), "file").unwrap();
        assert_eq!(
            write_planned(root, &planned, &mut log),
            Err(Refused::Exists)
        );
        assert!(log.wrote().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_rollback_never_follows_a_link_put_in_place_of_a_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_all(root, &files(&[("docs/a.md", "a")]), never, &mut log).unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        std::fs::remove_file(root.join("docs/a.md")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("docs/a.md")).unwrap();
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.kept, ["docs/a.md", "docs"]);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
    }

    /// A junction (`mklink /J`), which needs no privilege.
    #[cfg(windows)]
    #[allow(clippy::disallowed_types)]
    fn junction(link: &Path, target: &Path) {
        let ok = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "mklink /J");
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_or_a_link_on_windows_is_refused_in_a_folder_and_at_the_file() {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let batch = files(&[("docs/epics/a.md", "x")]);
        // A junction, then a directory symlink, as the `docs` folder.
        let folder_links: [fn(&Path, &Path); 2] = [junction, |l, t| symlink_dir(t, l).unwrap()];
        for link in folder_links {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            link(&root.join("docs"), outside.path());
            let mut log = WriteLog::detached();
            assert_eq!(
                write_all(root, &batch, |_, _| true, &mut log),
                Err(Refused::Outside)
            );
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
        }
        // A junction to a folder, then a file symlink, where the file goes.
        let elsewhere = tempfile::tempdir().unwrap();
        let file_links: [fn(&Path, &Path); 2] = [
            |l, t| junction(l, t.parent().unwrap()),
            |l, t| symlink_file(t, l).unwrap(),
        ];
        for link in file_links {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("docs/epics")).unwrap();
            let target = elsewhere.path().join("victim.txt");
            std::fs::write(&target, "ORIGINAL").unwrap();
            link(&root.join("docs/epics/a.md"), &target);
            let mut log = WriteLog::detached();
            assert_eq!(
                write_all(root, &batch, |_, _| true, &mut log),
                Err(Refused::Outside)
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "ORIGINAL");
        }
    }
}
