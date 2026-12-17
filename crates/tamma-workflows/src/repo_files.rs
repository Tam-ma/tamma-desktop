//! Writing documents' files into a run's own worktree without ever leaving it, all or
//! nothing. Every docs writer (the spec flow's, and the flows built on it) goes through
//! [`write_doc_files`].
//!
//! * A path is relative and made of plain names only ([`safe_relative`]): no `..`, no root,
//!   no dot-folder or dot-file (`.git`, `.github`, `.tamma`, …), no name ending in a dot or a
//!   space, no 8.3 short name (`GITHUB~1`), and no Windows device name ([`reserved_name`]).
//! * Before anything is written, every path is checked ([`plan`]): no part of it may be a
//!   link (or, on Windows, a junction or other reparse point), a folder on the way may not be
//!   a file, and the file itself may not exist, except one whose bytes are exactly what an
//!   earlier docs step recorded writing (`replaceable`). One refusal means nothing is written.
//! * Then the files are written ([`write_planned`]): missing folders are created one at a
//!   time, and each file is written whole to a new temporary file in its folder first: a new
//!   file is then linked into place (which fails if anything appeared there since the check),
//!   and a replaced file renamed over the old one, so a file is never partial or missing. On a
//!   disk without hard links (FAT, exFAT, some SMB shares) a new file is created in place with
//!   `create_new` instead, and removed again if writing it fails. A temporary file that
//!   cannot be removed fails the step and is named by its rollback; stale ones a crash left
//!   in the folders a step writes into are removed (and recorded) before it writes.
//! * Each folder and file is recorded the moment it lands ([`WriteLog`]): one
//!   `WORKFLOW.DOCS.PATH_WRITTEN` event, and the file's SHA-256 in the step's own output, so a
//!   retry in the same worktree may replace it. A step that fails afterwards rolls its own
//!   changes back ([`WriteLog::roll_back`]) and records one `WORKFLOW.DOCS.ROLLED_BACK` event
//!   naming every path it wrote. A rollback removes or restores a file only if its bytes
//!   still hash to what the step wrote: an edit saved before the rollback starts is kept, and
//!   named. (An edit saved between that check and the removal is not caught.)
//! * Two files at one path, or a file where another needs a folder, refuse the whole batch.
//!
//! The walk starts at the canonical worktree and accepts only plain names that are not links,
//! so a path cannot resolve outside it.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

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

/// A plain name: not empty, not a dot name, not a device name, not one Windows would alias.
fn plain(name: &str) -> bool {
    !name.trim().is_empty() && !name.starts_with('.') && !reserved_name(name) && !aliased_name(name)
}

/// A path relative to the worktree, split into its folder names and its file name, each of
/// them plain (see the module docs). Only [`RelPath::parse`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RelPath {
    folders: Vec<String>,
    name: String,
}

impl RelPath {
    /// Splits `path` (`/`-separated, a trailing `/` ignored), or refuses it: no root, no `\`,
    /// `:` or NUL, at most 1024 bytes, and every name plain.
    pub(crate) fn parse(path: &str) -> Option<Self> {
        let trimmed = path.trim_end_matches('/');
        if trimmed.len() > 1024 || trimmed.contains(['\\', ':', '\0']) {
            return None;
        }
        let (folders, name) = match trimmed.rsplit_once('/') {
            Some((folders, name)) => (folders.split('/').map(str::to_owned).collect(), name),
            None => (Vec::new(), trimmed),
        };
        let all_plain = folders.iter().all(|f: &String| plain(f)) && plain(name);
        all_plain.then(|| Self {
            folders,
            name: name.to_owned(),
        })
    }

    /// The path, `/`-separated.
    pub(crate) fn path(&self) -> String {
        let mut out = self.folders.join("/");
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&self.name);
        out
    }

    /// The folder this path's first `depth` folders name, as a path of its own.
    fn folder(&self, depth: usize) -> Self {
        Self {
            folders: self.folders[..depth].to_vec(),
            name: self.folders[depth].clone(),
        }
    }
}

/// A relative path of plain names that stays in the repository and out of its tool folders.
pub(crate) fn safe_relative(path: &str) -> bool {
    RelPath::parse(path).is_some()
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

/// Every failure of the file system or of the run's store is [`Refused::Io`]: one path.
impl From<std::io::Error> for Refused {
    fn from(_: std::io::Error) -> Self {
        Refused::Io
    }
}

impl From<crate::error::WorkflowError> for Refused {
    fn from(_: crate::error::WorkflowError) -> Self {
        Refused::Io
    }
}

/// `at`'s metadata (not following a link), or none if nothing is there.
fn meta(at: &Path) -> Result<Option<std::fs::Metadata>, Refused> {
    match std::fs::symlink_metadata(at) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A place where a test makes the file system fail (see [`fault`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Writing a file's bytes.
    Write,
    /// Renaming a temporary file over its target.
    Rename,
    /// Recording a change in the run's store.
    Record,
    /// Linking a temporary file into place, as on a disk without hard links (FAT, exFAT,
    /// some SMB shares): fails as unsupported.
    Link,
    /// Writing a new file in place when the disk has no hard links.
    DirectWrite,
    /// Removing a temporary file.
    Unlink,
    /// Removing a new file whose write in place failed.
    CleanUp,
}

#[cfg(test)]
thread_local! {
    /// Test seam: the faults a unit test asked for, one bit each.
    static FAULT: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Fails at `point` when a unit test asked for it, as a full disk, a closed store or a disk
/// without hard links would; outside tests, never.
fn fault(point: Fault) -> std::io::Result<()> {
    #[cfg(test)]
    if FAULT.with(std::cell::Cell::get) & (1 << point as u8) != 0 {
        let kind = match point {
            Fault::Link => std::io::ErrorKind::Unsupported,
            _ => std::io::ErrorKind::Other,
        };
        return Err(std::io::Error::new(kind, "injected"));
    }
    let _ = point;
    Ok(())
}

/// Whether a failed hard link means the disk cannot link (rather than that something is in
/// the way): then a new file is written in place instead.
fn cannot_link(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
    )
}

/// The name of a temporary file a docs step writes: `.tamma-<32 hex>.tmp`.
fn temp_name() -> String {
    format!(".tamma-{}.tmp", uuid::Uuid::now_v7().simple())
}

/// Whether `name` is exactly a docs step's temporary file name ([`temp_name`]).
fn is_temp_name(name: &str) -> bool {
    name.strip_prefix(".tamma-")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// `name` in the folder `folders` names, as a `/`-separated relative path.
fn joined(folders: &[String], name: &str) -> String {
    let mut path = folders.join("/");
    if !path.is_empty() {
        path.push('/');
    }
    path.push_str(name);
    path
}

/// One file a docs step will write, checked before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Planned {
    rel: RelPath,
    content: Vec<u8>,
    /// The bytes of the file it replaces (one Tamma wrote), or none for a new file.
    replaces: Option<Vec<u8>>,
}

/// The bytes at `rel` if a file is there; refuses a link on the way or at the file, a
/// folder on the way that is a file, and anything but a file where the file goes.
fn current(root: &Path, rel: &RelPath) -> Result<Option<Vec<u8>>, Refused> {
    let mut at = root.to_path_buf();
    for folder in &rel.folders {
        at.push(folder);
        match meta(&at)? {
            Some(m) if linked(&m) => return Err(Refused::Outside),
            Some(m) if m.is_dir() => {}
            Some(_) => return Err(Refused::Exists),
            None => return Ok(None),
        }
    }
    at.push(&rel.name);
    match meta(&at)? {
        Some(m) if linked(&m) => Err(Refused::Outside),
        Some(m) if m.is_file() => {
            let mut bytes = Vec::new();
            std::fs::File::open(&at)?.read_to_end(&mut bytes)?;
            Ok(Some(bytes))
        }
        Some(_) => Err(Refused::Exists),
        None => Ok(None),
    }
}

/// Checks every file before any is written: see the module docs. One refusal refuses all,
/// including two files at one path, or a file where another needs a folder (`x/a` and
/// `x/a/b`), compared without case as a case-insensitive disk would.
pub(crate) fn plan(
    root: &Path,
    files: &[(String, String)],
    replaceable: impl Fn(&str, &[u8]) -> bool,
) -> Result<Vec<Planned>, Refused> {
    let root = root.canonicalize()?;
    let mut planned = Vec::with_capacity(files.len());
    let mut taken: Vec<String> = Vec::with_capacity(files.len());
    for (path, content) in files {
        let rel = RelPath::parse(path).ok_or(Refused::Unsafe)?;
        let key = rel.path().to_lowercase();
        let clash = |a: &str, b: &str| a == b || b.starts_with(&format!("{a}/"));
        if taken.iter().any(|t| clash(t, &key) || clash(&key, t)) {
            return Err(Refused::Unsafe);
        }
        taken.push(key);
        let replaces = match current(&root, &rel)? {
            Some(bytes) if replaceable(&rel.path(), &bytes) => Some(bytes),
            Some(_) => return Err(Refused::Exists),
            None => None,
        };
        planned.push(Planned {
            rel,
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
    let root = root.canonicalize()?;
    // First, stale temporary files a crashed step left where these files go.
    let mut swept: Vec<&[String]> = Vec::new();
    for file in planned {
        if !swept.contains(&file.rel.folders.as_slice()) {
            swept.push(&file.rel.folders);
            log.sweep(&root, &file.rel.folders)?;
        }
    }
    for file in planned {
        let mut dir = root.clone();
        for (depth, folder) in file.rel.folders.iter().enumerate() {
            dir.push(folder);
            match meta(&dir)? {
                Some(m) if linked(&m) => return Err(Refused::Outside),
                Some(m) if m.is_dir() => {}
                Some(_) => return Err(Refused::Exists),
                None => {
                    std::fs::create_dir(&dir)?;
                    log.record_doc_write(Wrote::Folder(file.rel.folder(depth)))?;
                }
            }
        }
        let hash = digest(&file.content);
        match &file.replaces {
            Some(previous) => log.put_over(
                &dir,
                &file.rel.folders,
                &file.rel.name,
                &file.content,
                Some(Wrote::Replaced {
                    rel: file.rel.clone(),
                    hash,
                    previous: previous.clone(),
                }),
            )?,
            None => log.put_new(
                &dir,
                &file.rel.name,
                &file.content,
                Wrote::File {
                    rel: file.rel.clone(),
                    hash,
                },
            )?,
        }
    }
    Ok(())
}

/// Checks every file, then writes them all: nothing is written unless every path passes.
pub(crate) fn write_doc_files(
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
/// The one event a docs step that failed after writing records: every path it had written,
/// and which of them it rolled back and kept.
pub const ROLLED_BACK_EVENT: &str = "WORKFLOW.DOCS.ROLLED_BACK";

/// One change a docs step made on disk, in the order it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wrote {
    /// A folder it created.
    Folder(RelPath),
    /// A file it created, with the SHA-256 of what it wrote.
    File { rel: RelPath, hash: String },
    /// A file of its own (an earlier docs step's, unchanged) it replaced: the SHA-256 of what
    /// it wrote, and the old bytes.
    Replaced {
        rel: RelPath,
        hash: String,
        previous: Vec<u8>,
    },
}

impl Wrote {
    fn rel(&self) -> &RelPath {
        match self {
            Wrote::Folder(rel) | Wrote::File { rel, .. } | Wrote::Replaced { rel, .. } => rel,
        }
    }

    pub(crate) fn path(&self) -> String {
        self.rel().path()
    }

    fn hash(&self) -> Option<&str> {
        match self {
            Wrote::Folder(_) => None,
            Wrote::File { hash, .. } | Wrote::Replaced { hash, .. } => Some(hash),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Wrote::Folder(_) => "folder",
            Wrote::File { .. } => "file",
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

/// The per-write recorder every docs writer passes to [`write_doc_files`]: it records each
/// folder and file as it lands and keeps the list, so a failed step can roll its own changes
/// back and name them.
pub(crate) struct WriteLog<'a> {
    sink: Option<(
        &'a crate::Workflows,
        &'a crate::engine::WorkflowRow,
        &'a str,
    )>,
    wrote: Vec<Wrote>,
    /// Temporary files that could not be removed, relative to the worktree.
    stray: Vec<String>,
    /// Stale temporary files removed (unit tests read it).
    #[cfg(test)]
    swept: Vec<String>,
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
            stray: Vec::new(),
            #[cfg(test)]
            swept: Vec::new(),
        }
    }

    /// A log that keeps the list but records nothing (unit tests of the file rules).
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self {
            sink: None,
            wrote: Vec::new(),
            stray: Vec::new(),
            swept: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn wrote(&self) -> &[Wrote] {
        &self.wrote
    }

    /// Every path written so far, folders included, in order.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.wrote.iter().map(Wrote::path).collect()
    }

    /// Records one change the moment it lands: kept for a rollback; one
    /// [`PATH_WRITTEN_EVENT`]; and, for a file, its SHA-256 in the step's output (`hashes`),
    /// in the same transaction, so a retry may replace it. If this cannot be recorded the
    /// write fails, and the caller rolls it back.
    fn record_doc_write(&mut self, change: Wrote) -> Result<(), Refused> {
        let (path, kind) = (change.path(), change.kind());
        let hash = change.hash().map(str::to_owned);
        self.wrote.push(change);
        fault(Fault::Record)?;
        let Some((workflows, run, stage_id)) = self.sink else {
            return Ok(());
        };
        workflows.tx(|tx| {
            if let Some(hash) = &hash {
                set_hashes(tx, run, stage_id, |hashes| {
                    hashes.insert(path.clone(), Value::String(hash.clone()));
                })?;
            }
            crate::engine::wf_event(
                tx,
                PATH_WRITTEN_EVENT,
                run,
                "running",
                json!({"stage_id": stage_id, "path": path, "kind": kind}),
            )
        })?;
        Ok(())
    }

    /// Writes `bytes` whole to a new temporary file in `dir` (the folder `folders` names),
    /// then `land`s it at `dir`/`name`. The temporary file is removed either way; if it cannot
    /// be, it is kept in [`WriteLog::stray`] and named by the rollback.
    fn land(
        &mut self,
        dir: &Path,
        folders: &[String],
        name: &str,
        bytes: &[u8],
        land: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let temp_name = temp_name();
        let temp = dir.join(&temp_name);
        let landed = (|| {
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            fault(Fault::Write)?;
            out.write_all(bytes)?;
            out.sync_all()?;
            land(&temp, &dir.join(name))
        })();
        match fault(Fault::Unlink).and_then(|()| std::fs::remove_file(&temp)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                self.stray.push(joined(folders, &temp_name));
            }
            _ => {}
        }
        landed
    }

    /// After a change landed: an error if a temporary file was left behind, so the step fails
    /// and its rollback names it rather than commit it.
    fn no_stray(&self) -> Result<(), Refused> {
        if self.stray.is_empty() {
            Ok(())
        } else {
            Err(Refused::Io)
        }
    }

    /// Puts a new file at `dir`/`name` (never over anything that appeared there since the
    /// check): linked into place from a whole temporary file, so it appears whole or not at
    /// all. On a disk without hard links it is created in place instead
    /// ([`WriteLog::write_in_place`]).
    fn put_new(
        &mut self,
        dir: &Path,
        name: &str,
        bytes: &[u8],
        change: Wrote,
    ) -> Result<(), Refused> {
        let mut unlinkable = false;
        let folders = change.rel().folders.clone();
        let linked = self.land(dir, &folders, name, bytes, |temp, target| {
            let result = fault(Fault::Link).and_then(|()| std::fs::hard_link(temp, target));
            unlinkable = result.as_ref().is_err_and(cannot_link);
            result
        });
        match linked {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(Refused::Exists),
            Err(_) if unlinkable => self.write_in_place(&dir.join(name), &folders, name, bytes)?,
            other => other?,
        }
        self.record_doc_write(change)?;
        self.no_stray()
    }

    /// A new file written in place, for a disk without hard links: created with `create_new`
    /// (which refuses anything already there, a link included, so it never follows one),
    /// written and synced. If writing fails, the file it just created is removed before the
    /// error returns, so no partial file is left; if it cannot be removed, it is kept in
    /// [`WriteLog::stray`] and named by the rollback, as a temporary file is.
    fn write_in_place(
        &mut self,
        target: &Path,
        folders: &[String],
        name: &str,
        bytes: &[u8],
    ) -> Result<(), Refused> {
        let mut out = match OpenOptions::new().write(true).create_new(true).open(target) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(Refused::Exists),
            other => other?,
        };
        let written = fault(Fault::DirectWrite)
            .and_then(|()| out.write_all(bytes))
            .and_then(|()| out.sync_all());
        if let Err(e) = written {
            drop(out);
            match fault(Fault::CleanUp).and_then(|()| std::fs::remove_file(target)) {
                Err(gone) if gone.kind() != std::io::ErrorKind::NotFound => {
                    self.stray.push(joined(folders, name));
                }
                _ => {}
            }
            return Err(e.into());
        }
        Ok(())
    }

    /// Puts `bytes` at `dir`/`name` without the file ever being missing: a whole temporary
    /// file renamed over it. `change` is recorded once it lands; a rollback restoring old
    /// bytes passes none (with the folders it is in), and records them in its own event.
    fn put_over(
        &mut self,
        dir: &Path,
        folders: &[String],
        name: &str,
        bytes: &[u8],
        change: Option<Wrote>,
    ) -> Result<(), Refused> {
        self.land(dir, folders, name, bytes, |temp, target| {
            fault(Fault::Rename)?;
            std::fs::rename(temp, target)
        })?;
        match change {
            Some(change) => {
                self.record_doc_write(change)?;
                self.no_stray()
            }
            None => Ok(()),
        }
    }

    /// Removes stale temporary files a crashed docs step left in `folders`
    /// (`.tamma-<32 hex>.tmp`, regular files only, never a link), and records each removal. A
    /// crash between linking a new file and removing its temporary name leaves two names on
    /// one file, so an edit to one would change both.
    fn sweep(&mut self, root: &Path, folders: &[String]) -> Result<(), Refused> {
        let Some(dir) = inside(root, folders) else {
            return Ok(());
        };
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_temp_name(&name) {
                continue;
            }
            let meta = std::fs::symlink_metadata(entry.path())?;
            if meta.is_file() && !linked(&meta) {
                std::fs::remove_file(entry.path())?;
                self.record_sweep(&joined(folders, &name))?;
            }
        }
        Ok(())
    }

    /// Records one stale temporary file removed: a [`PATH_WRITTEN_EVENT`] of kind
    /// `temp_removed`. It is not rolled back.
    fn record_sweep(&mut self, path: &str) -> Result<(), Refused> {
        #[cfg(test)]
        self.swept.push(path.to_owned());
        let Some((workflows, run, stage_id)) = self.sink else {
            return Ok(());
        };
        workflows.tx(|tx| {
            crate::engine::wf_event(
                tx,
                PATH_WRITTEN_EVENT,
                run,
                "running",
                json!({"stage_id": stage_id, "path": path, "kind": "temp_removed"}),
            )
        })?;
        Ok(())
    }

    /// Undoes one change, if it is still exactly what the step made: a folder is removed only
    /// when empty, a file only when its bytes still hash to what the step wrote (an edit saved
    /// before the rollback starts is kept), and a replaced file gets its old bytes back the
    /// same way. It never
    /// follows a link.
    fn undo(&mut self, root: &Path, change: &Wrote) -> bool {
        let rel = change.rel();
        let Some(dir) = inside(root, &rel.folders) else {
            return false;
        };
        let at = dir.join(&rel.name);
        let regular = || std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_file() && !linked(&m));
        let unchanged = |hash: &str| std::fs::read(&at).is_ok_and(|bytes| digest(&bytes) == hash);
        match change {
            Wrote::Folder(_) => {
                std::fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir() && !linked(&m))
                    && std::fs::remove_dir(&at).is_ok()
            }
            Wrote::File { hash, .. } => {
                regular() && unchanged(hash) && std::fs::remove_file(&at).is_ok()
            }
            Wrote::Replaced { hash, previous, .. } => {
                regular()
                    && unchanged(hash)
                    && self
                        .put_over(&dir, &rel.folders, &rel.name, previous, None)
                        .is_ok()
            }
        }
    }

    /// Undoes every recorded change, newest first ([`WriteLog::undo`]); what it cannot undo
    /// is kept and named. If anything was written it records one [`ROLLED_BACK_EVENT`] (every
    /// path written, the failure's code, what was undone and kept) and drops the recorded
    /// hashes of the files it undid, in one transaction. A step whose check refused wrote
    /// nothing and records nothing here; a file it could not remove (see
    /// [`WriteLog::stray`]) counts as written, even before anything was recorded.
    pub(crate) fn roll_back(&mut self, root: &Path, code: &str) -> RolledBack {
        let mut done = RolledBack::default();
        if self.wrote.is_empty() && self.stray.is_empty() {
            return done;
        }
        let written = self.paths();
        let mut undone_files = Vec::new();
        for change in std::mem::take(&mut self.wrote).into_iter().rev() {
            let path = change.path();
            if self.undo(root, &change) {
                if change.hash().is_some() {
                    undone_files.push(path.clone());
                }
                done.undone.push(path);
            } else {
                done.kept.push(path);
            }
        }
        // A temporary file that could not be removed is kept too, and named.
        done.kept.append(&mut self.stray);
        if let Some((workflows, run, stage_id)) = self.sink {
            // Best effort: the caller's error names what was kept (see `spec_docs`).
            let _ = workflows.tx(|tx| {
                set_hashes(tx, run, stage_id, |hashes| {
                    for path in &undone_files {
                        hashes.remove(path);
                    }
                })?;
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

/// Changes the step's recorded file hashes (`outputs.<stage>.hashes`) in the run's row.
fn set_hashes(
    tx: &rusqlite::Connection,
    run: &crate::engine::WorkflowRow,
    stage_id: &str,
    change: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> crate::error::Result<()> {
    let mut outputs = crate::engine::load_workflow(tx, &run.workflow_id)?.outputs;
    let stage = outputs
        .entry(stage_id.to_owned())
        .or_insert_with(|| json!({}));
    if !stage["hashes"].is_object() {
        stage["hashes"] = json!({});
    }
    if let Some(hashes) = stage["hashes"].as_object_mut() {
        change(hashes);
    }
    tx.execute(
        "UPDATE workflows SET outputs = ?2 WHERE workflow_id = ?1",
        rusqlite::params![run.workflow_id, serde_json::to_string(&outputs)?],
    )?;
    Ok(())
}

/// The folder `folders` name inside the canonical `root`, if none of them is a link.
fn inside(root: &Path, folders: &[String]) -> Option<PathBuf> {
    let mut at = root.canonicalize().ok()?;
    for folder in folders {
        at.push(folder);
        let meta = std::fs::symlink_metadata(&at).ok()?;
        if linked(&meta) || !meta.is_dir() {
            return None;
        }
    }
    Some(at)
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
                        .replace('\\', "/"),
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
            "docs/a\0.md",
        ] {
            assert!(!safe_relative(bad), "{bad}");
        }
        // At most 1024 bytes, whatever the names.
        let long = |n: usize| format!("{}a.md", "docs/".repeat(n));
        assert!(safe_relative(&long(204)) && long(204).len() == 1024);
        assert!(!safe_relative(&long(205)));
    }

    #[test]
    fn a_path_is_split_into_its_folders_and_its_name() {
        let rel = RelPath::parse("docs/epics/a.md/").unwrap();
        assert_eq!(
            (rel.folders.as_slice(), rel.name.as_str()),
            (&["docs".to_owned(), "epics".to_owned()][..], "a.md")
        );
        assert_eq!(rel.path(), "docs/epics/a.md");
        assert_eq!(rel.folder(1).path(), "docs/epics");
        assert_eq!(RelPath::parse("a.md").unwrap().path(), "a.md");
    }

    /// Runs `f` with the file system failing at `point`.
    fn failing<T>(point: Fault, f: impl FnOnce() -> T) -> T {
        failing_all(&[point], f)
    }

    /// Runs `f` with the file system failing at every one of `points`.
    fn failing_all<T>(points: &[Fault], f: impl FnOnce() -> T) -> T {
        FAULT.with(|c| c.set(points.iter().fold(0, |bits, p| bits | 1 << *p as u8)));
        let out = f();
        FAULT.with(|c| c.set(0));
        out
    }

    #[test]
    fn two_files_at_one_path_or_a_file_in_another_files_place_refuse_the_batch() {
        for batch in [
            &[("docs/a.md", "1"), ("docs/a.md", "2")][..],
            &[("docs/a.md", "1"), ("docs/A.md", "2")][..],
            &[("docs/x/a", "1"), ("docs/x/a/b", "2")][..],
            &[("docs/x/a/b", "1"), ("docs/x/a", "2")][..],
            &[("docs/x", "1"), ("docs/X/a/b.md", "2")][..],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut log = WriteLog::detached();
            assert_eq!(
                write_doc_files(dir.path(), &files(batch), never, &mut log),
                Err(Refused::Unsafe),
                "{batch:?}"
            );
            assert!(tree(dir.path()).is_empty(), "{batch:?}");
        }
        // A shared prefix that is not a folder is fine.
        let dir = tempfile::tempdir().unwrap();
        let batch = files(&[("docs/x/a", "1"), ("docs/x/ab", "2")]);
        write_doc_files(dir.path(), &batch, never, &mut WriteLog::detached()).unwrap();
    }

    #[test]
    fn a_failed_write_or_record_is_an_io_refusal_and_rolls_back() {
        // (fault, whether `docs` exists first, what was recorded before the failure)
        for (point, docs, recorded) in [
            (Fault::Write, false, &["docs"][..]),
            (Fault::Write, true, &[][..]),
            // A record fails after its change landed: the change is kept for the rollback.
            (Fault::Record, false, &["docs"][..]),
            (Fault::Record, true, &["docs/a.md"][..]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            if docs {
                std::fs::create_dir(root.join("docs")).unwrap();
            }
            let before = tree(root);
            let mut log = WriteLog::detached();
            let batch = files(&[("docs/a.md", "a")]);
            let result = failing(point, || write_doc_files(root, &batch, never, &mut log));
            assert_eq!(result, Err(Refused::Io), "{point:?} {docs}");
            // A file lands whole or not at all: never a partial file to keep.
            assert_eq!(log.paths(), recorded, "{point:?} {docs}");
            let done = log.roll_back(root, "TEST");
            assert!(done.kept.is_empty(), "{point:?} {docs}");
            assert_eq!(tree(root), before, "{point:?} {docs}");
        }
    }

    #[test]
    fn a_rollback_keeps_a_file_someone_edited_since() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/old.md"), "tamma's earlier file").unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/new.md", "new"), ("docs/old.md", "replaced")]);
        write_doc_files(root, &batch, |_, _| true, &mut log).unwrap();
        std::fs::write(root.join("docs/new.md"), "A PERSON'S EDIT").unwrap();
        std::fs::write(root.join("docs/old.md"), "ANOTHER EDIT").unwrap();
        let done = log.roll_back(root, "TEST");
        assert!(done.undone.is_empty());
        assert_eq!(done.kept, ["docs/old.md", "docs/new.md"]);
        assert_eq!(
            std::fs::read_to_string(root.join("docs/new.md")).unwrap(),
            "A PERSON'S EDIT"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("docs/old.md")).unwrap(),
            "ANOTHER EDIT"
        );
    }

    #[test]
    fn a_restore_that_fails_keeps_the_file_and_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/old.md"), "earlier").unwrap();
        let mut log = WriteLog::detached();
        write_doc_files(
            root,
            &files(&[("docs/old.md", "new")]),
            |_, _| true,
            &mut log,
        )
        .unwrap();
        let done = failing(Fault::Rename, || log.roll_back(root, "TEST"));
        assert_eq!(done.kept, ["docs/old.md"]);
        assert_eq!(
            std::fs::read_to_string(root.join("docs/old.md")).unwrap(),
            "new"
        );
        assert_eq!(tree(root), ["docs", "docs/old.md"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_cannot_be_read_is_an_io_refusal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("locked")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/a.md"), "a").unwrap();
        let mode = |p: &str, m: u32| {
            std::fs::set_permissions(root.join(p), std::fs::Permissions::from_mode(m)).unwrap()
        };
        mode("locked", 0o000);
        mode("docs/a.md", 0o000);
        let mut log = WriteLog::detached();
        // A folder that cannot be looked into, then a file that cannot be read, each after a
        // file that could be written: the check refuses before anything is.
        let looked = write_doc_files(
            root,
            &files(&[("first/a.md", "1"), ("locked/x/a.md", "x")]),
            never,
            &mut log,
        );
        let read = write_doc_files(
            root,
            &files(&[("first/a.md", "1"), ("docs/a.md", "x")]),
            |_, _| true,
            &mut log,
        );
        mode("locked", 0o755);
        mode("docs/a.md", 0o644);
        assert_eq!((looked, read), (Err(Refused::Io), Err(Refused::Io)));
        assert!(log.wrote().is_empty());
        assert!(!root.join("first").exists());
    }

    fn open_run() -> (
        tempfile::TempDir,
        crate::Workflows,
        crate::engine::WorkflowRow,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::WorkflowsConfig::new(
            dir.path().join("workflows"),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        );
        let wf = crate::Workflows::open(cfg, crate::events::null_sink()).unwrap();
        let row = wf
            .tx(|tx| {
                tx.execute(
                    "INSERT INTO workflows (workflow_id, definition_id, definition_version, issue_id,
                        project_id, correlation_id, status, stage_index, generation, dry_run, params,
                        graph, accepted, outputs, created_at, updated_at)
                     VALUES ('wf-1', 'adl.spec', 1, 'ISSUE-1', 'proj', 'corr', 'running', 0, 1, 0,
                        '{}', '[]', '{}', '{}', '2026-12-04T00:00:00.000Z', '2026-12-04T00:00:00.000Z')",
                    [],
                )?;
                crate::engine::load_workflow(tx, "wf-1")
            })
            .unwrap();
        (dir, wf, row)
    }

    fn count(wf: &crate::Workflows, ty: &str) -> i64 {
        wf.read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM outbox WHERE event_type = ?1",
                [ty],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    }

    fn hashes(wf: &crate::Workflows) -> Value {
        wf.read(|c| crate::engine::load_workflow(c, "wf-1"))
            .unwrap()
            .outputs["docs"]["hashes"]
            .clone()
    }

    #[test]
    fn a_rollback_drops_the_hashes_of_the_files_it_undid_and_keeps_the_rest() {
        let (dir, wf, row) = open_run();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        let mut log = WriteLog::new(&wf, &row, "docs");
        let batch = files(&[("docs/a.md", "a"), ("docs/b.md", "b")]);
        write_doc_files(&root, &batch, never, &mut log).unwrap();
        assert_eq!(
            hashes(&wf),
            json!({"docs/a.md": digest(b"a"), "docs/b.md": digest(b"b")})
        );
        std::fs::write(root.join("docs/b.md"), "EDITED").unwrap();
        let done = log.roll_back(&root, "TEST");
        assert_eq!(done.kept, ["docs/b.md", "docs"]);
        // A retry may replace only what is still Tamma's own.
        assert_eq!(hashes(&wf), json!({"docs/b.md": digest(b"b")}));
        assert_eq!(
            (
                count(&wf, PATH_WRITTEN_EVENT),
                count(&wf, ROLLED_BACK_EVENT)
            ),
            (3, 1)
        );
    }

    #[test]
    fn a_rollback_with_nothing_written_records_nothing() {
        let (dir, wf, row) = open_run();
        let mut log = WriteLog::new(&wf, &row, "docs");
        assert_eq!(log.roll_back(dir.path(), "TEST"), RolledBack::default());
        assert_eq!(count(&wf, ROLLED_BACK_EVENT), 0);
    }

    #[test]
    fn each_folder_and_file_is_recorded_as_it_lands() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/epics/a.md", "one"), ("docs/stories/b.md", "two")]);
        write_doc_files(root, &batch, never, &mut log).unwrap();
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
        write_doc_files(root, &files(&[("docs/a.md", "one")]), never, &mut log).unwrap();
        assert_eq!(
            write_doc_files(root, &files(&[("docs/a.md", "two")]), never, &mut log),
            Err(Refused::Exists)
        );
        assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"one");
        let mut log = WriteLog::detached();
        write_doc_files(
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
                rel: RelPath::parse("docs/a.md").unwrap(),
                hash: digest(b"two"),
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
        write_doc_files(root, &files(&[("docs/a.md", "one")]), never, &mut log).unwrap();
        for point in [Fault::Write, Fault::Rename] {
            let mut log = WriteLog::detached();
            let result = failing(point, || {
                write_doc_files(root, &files(&[("docs/a.md", "two")]), |_, _| true, &mut log)
            });
            assert_eq!(result, Err(Refused::Io), "{point:?}");
            // Never removed first: the old file is whole, and no temporary file is left.
            assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"one");
            assert_eq!(tree(root), ["docs", "docs/a.md"]);
            assert!(log.wrote().is_empty());
        }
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
            assert_eq!(
                write_doc_files(root, &files(batch), never, &mut log),
                Err(why)
            );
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
        write_doc_files(root, &files(&[("docs/s/b.md", "b")]), never, &mut log).unwrap();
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
        write_doc_files(root, &files(&[("docs/epics/a.md", "a")]), never, &mut log).unwrap();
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
            write_doc_files(root, &batch, never, &mut log),
            Err(Refused::Outside)
        );
        assert!(!root.join("a").exists());
        // A linked file where the file goes.
        std::fs::remove_file(root.join("docs")).unwrap();
        std::fs::create_dir_all(root.join("docs/epics")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("docs/epics/a.md")).unwrap();
        assert_eq!(
            write_doc_files(root, &batch, |_, _| true, &mut log),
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
        write_doc_files(root, &files(&[("docs/a.md", "a")]), never, &mut log).unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        std::fs::remove_file(root.join("docs/a.md")).unwrap();
        std::os::unix::fs::symlink(&victim, root.join("docs/a.md")).unwrap();
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.kept, ["docs/a.md", "docs"]);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
    }

    /// No temporary file anywhere under `root`.
    fn no_temp(root: &Path) {
        let left: Vec<String> = tree(root)
            .into_iter()
            .filter(|p| p.contains(".tamma-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn only_a_tamma_temp_name_is_a_temp_name() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(is_temp_name(&format!(".tamma-{id}.tmp")));
        assert!(is_temp_name(&temp_name()));
        for name in [
            format!(".tamma-{}.tmp", &id[1..]),
            format!(".tamma-{id}0.tmp"),
            format!(".tamma-{}.tmp", id.to_uppercase()),
            format!("x.tamma-{id}.tmp"),
            format!(".tamma-{id}.tmp.md"),
            format!(".tamma-{}g.tmp", &id[1..]),
        ] {
            assert!(!is_temp_name(&name), "{name}");
        }
    }

    #[test]
    fn a_file_that_appears_after_the_check_is_never_overwritten() {
        // Linked into place, and written in place on a disk without hard links.
        for faults in [&[][..], &[Fault::Link][..]] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir(root.join("docs")).unwrap();
            let planned = plan(root, &files(&[("docs/a.md", "tamma")]), never).unwrap();
            std::fs::write(root.join("docs/a.md"), "A PERSON'S FILE").unwrap();
            let mut log = WriteLog::detached();
            let result = failing_all(faults, || write_planned(root, &planned, &mut log));
            assert_eq!(result, Err(Refused::Exists), "{faults:?}");
            assert_eq!(
                std::fs::read_to_string(root.join("docs/a.md")).unwrap(),
                "A PERSON'S FILE",
                "{faults:?}"
            );
            assert!(log.wrote().is_empty(), "{faults:?}");
            // The link failed: its temporary file is gone too.
            no_temp(root);
        }
    }

    #[test]
    fn a_disk_without_hard_links_gets_new_files_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/a.md", "one"), ("docs/s/b.md", "two")]);
        failing(Fault::Link, || {
            write_doc_files(root, &batch, never, &mut log)
        })
        .unwrap();
        assert_eq!(std::fs::read(root.join("docs/a.md")).unwrap(), b"one");
        assert_eq!(std::fs::read(root.join("docs/s/b.md")).unwrap(), b"two");
        assert_eq!(log.paths(), ["docs", "docs/a.md", "docs/s", "docs/s/b.md"]);
        no_temp(root);
        // Recorded with the hash of what was written: a rollback removes them all.
        let done = log.roll_back(root, "TEST");
        assert!(done.kept.is_empty(), "{done:?}");
        assert!(tree(root).is_empty());
    }

    #[test]
    fn a_failed_write_in_place_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/a.md", "one")]);
        let result = failing_all(&[Fault::Link, Fault::DirectWrite], || {
            write_doc_files(root, &batch, never, &mut log)
        });
        assert_eq!(result, Err(Refused::Io));
        assert_eq!(tree(root), ["docs"]);
        assert!(log.wrote().is_empty());
    }

    #[test]
    fn a_partial_file_in_place_that_cannot_be_removed_is_named_as_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/a.md", "one")]);
        let result = failing_all(&[Fault::Link, Fault::DirectWrite, Fault::CleanUp], || {
            write_doc_files(root, &batch, never, &mut log)
        });
        assert_eq!(result, Err(Refused::Io));
        // Never recorded as written, but left on disk: the rollback names it.
        assert!(log.wrote().is_empty());
        assert!(root.join("docs/a.md").is_file());
        let done = log.roll_back(root, "TEST");
        assert!(done.undone.is_empty(), "{done:?}");
        assert_eq!(done.kept, ["docs/a.md"]);
        assert!(root.join("docs/a.md").is_file());
    }

    #[test]
    fn a_temporary_file_left_before_anything_was_recorded_is_still_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/a.md", "one")]);
        // The temporary file's write fails, and so does its removal.
        let result = failing_all(&[Fault::Write, Fault::Unlink], || {
            write_doc_files(root, &batch, never, &mut log)
        });
        assert_eq!(result, Err(Refused::Io));
        assert!(log.wrote().is_empty());
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.kept.len(), 1, "{done:?}");
        assert!(
            is_temp_name(done.kept[0].strip_prefix("docs/").unwrap()),
            "{done:?}"
        );
    }

    #[test]
    fn a_temporary_file_that_cannot_be_removed_fails_the_step_and_is_named_then_swept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let mut log = WriteLog::detached();
        let batch = files(&[("docs/a.md", "one")]);
        let result = failing(Fault::Unlink, || {
            write_doc_files(root, &batch, never, &mut log)
        });
        // Never committed with the step's files: the step fails and rolls back.
        assert_eq!(result, Err(Refused::Io));
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.undone, ["docs/a.md"]);
        assert_eq!(done.kept.len(), 1, "{done:?}");
        let stray = &done.kept[0];
        let name = stray.strip_prefix("docs/").unwrap();
        assert!(is_temp_name(name), "{stray}");
        assert!(root.join(stray).is_file());
        // The next docs write in that folder removes it first, and records it.
        let mut log = WriteLog::detached();
        write_doc_files(root, &files(&[("docs/b.md", "two")]), never, &mut log).unwrap();
        assert_eq!(log.swept, std::slice::from_ref(stray));
        assert_eq!(tree(root), ["docs", "docs/b.md"]);
    }

    #[test]
    fn the_sweep_removes_only_regular_temp_files_in_the_target_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let id = "0123456789abcdef0123456789abcdef";
        std::fs::create_dir_all(root.join("docs/other")).unwrap();
        let stale = format!("docs/.tamma-{id}.tmp");
        std::fs::write(root.join(&stale), "a crash's file").unwrap();
        // Not ours to remove: a near name, a folder with the name, and one in a folder the
        // step does not write into.
        let kept = [
            format!("docs/.tamma-{}.tmp", &id[1..]),
            format!("docs/other/.tamma-{id}.tmp"),
        ];
        for path in &kept {
            std::fs::write(root.join(path), "keep").unwrap();
        }
        let id2 = "fedcba9876543210fedcba9876543210";
        std::fs::create_dir(root.join(format!("docs/.tamma-{id2}.tmp"))).unwrap();
        let mut log = WriteLog::detached();
        write_doc_files(root, &files(&[("docs/a.md", "a")]), never, &mut log).unwrap();
        assert_eq!(log.swept, std::slice::from_ref(&stale));
        assert!(!root.join(&stale).exists());
        for path in &kept {
            assert!(root.join(path).is_file(), "{path}");
        }
        assert!(root.join(format!("docs/.tamma-{id2}.tmp")).is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn the_sweep_never_removes_a_link_with_a_temp_name() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        let victim = outside.path().join("victim.txt");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        let link = root.join("docs/.tamma-0123456789abcdef0123456789abcdef.tmp");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let mut log = WriteLog::detached();
        write_doc_files(root, &files(&[("docs/a.md", "a")]), never, &mut log).unwrap();
        assert!(log.swept.is_empty());
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
    }

    #[cfg(unix)]
    #[test]
    fn a_rollback_never_follows_a_link_put_in_place_of_a_written_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_doc_files(root, &files(&[("docs/s/a.md", "a")]), never, &mut log).unwrap();
        // The written folder is swapped for a link to a folder holding the same bytes.
        std::fs::write(outside.path().join("a.md"), "a").unwrap();
        std::fs::remove_file(root.join("docs/s/a.md")).unwrap();
        std::fs::remove_dir(root.join("docs/s")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("docs/s")).unwrap();
        let done = log.roll_back(root, "TEST");
        assert!(done.undone.is_empty(), "{done:?}");
        assert_eq!(done.kept, ["docs/s/a.md", "docs/s", "docs"]);
        assert_eq!(
            std::fs::read_to_string(outside.path().join("a.md")).unwrap(),
            "a"
        );
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    /// A junction (`mklink /J`), which needs no privilege. `cmd` reads `/` as a switch, so
    /// both paths use `\\` only.
    #[cfg(windows)]
    #[allow(clippy::disallowed_types)]
    fn junction(link: &Path, target: &Path) {
        let backslashed = |p: &Path| p.display().to_string().replace('/', "\\");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(backslashed(link))
            .arg(backslashed(target))
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink /J failed: {out:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_rollback_never_follows_a_junction_put_in_place_of_a_written_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut log = WriteLog::detached();
        write_doc_files(root, &files(&[("docs/s/a.md", "a")]), never, &mut log).unwrap();
        std::fs::write(outside.path().join("a.md"), "a").unwrap();
        std::fs::remove_file(root.join("docs/s/a.md")).unwrap();
        std::fs::remove_dir(root.join("docs/s")).unwrap();
        junction(&root.join("docs/s"), outside.path());
        let done = log.roll_back(root, "TEST");
        assert_eq!(done.kept, ["docs/s/a.md", "docs/s", "docs"]);
        assert_eq!(
            std::fs::read_to_string(outside.path().join("a.md")).unwrap(),
            "a"
        );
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
                write_doc_files(root, &batch, |_, _| true, &mut log),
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
                write_doc_files(root, &batch, |_, _| true, &mut log),
                Err(Refused::Outside)
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "ORIGINAL");
        }
    }
}
