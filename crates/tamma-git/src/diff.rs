//! Turn-scoped, bounded, paged diffs.
//!
//! The diff of a turn is the concatenation of its authored segments (see
//! [`crate::attribution`]); incoming transitions are never included. Each file is described by
//! normalized hunk rows carrying both old and new line coordinates, so unified and split
//! renderers page the *same* data. Large files and binaries get bounded summaries; a page is
//! limited by row count and by an approximate byte budget so it always fits one IPC frame.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::attribution::{segments, Attribution, Segment};
use crate::error::Result;
use crate::Workspace;

const DEFAULT_PAGE_ROWS: usize = 1_000;
const MAX_PAGE_ROWS: usize = 10_000;
const MAX_PAGE_FILES: usize = 200;
/// Approximate serialized byte budget per page (well under the 1 MiB frame ceiling).
const PAGE_BYTE_BUDGET: usize = 512 * 1024;
/// Longest line text returned; longer lines are cut and flagged.
const MAX_ROW_TEXT: usize = 2_048;
const SUBMODULE_MODE: &str = "160000";

/// Requested rendering; both receive identical rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layout {
    #[default]
    Unified,
    Split,
}

/// Position of the next page: file index (across segments), hunk index, row index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiffCursor {
    pub file: usize,
    pub hunk: usize,
    pub row: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiffRequest {
    #[serde(default)]
    pub cursor: Option<DiffCursor>,
    #[serde(default)]
    pub max_rows: Option<usize>,
    #[serde(default)]
    pub layout: Layout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    Context,
    Add,
    Delete,
    /// `\ No newline at end of file` for the preceding row.
    NoNewline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRow {
    pub kind: RowKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub index: usize,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub section: String,
    /// Index of the first row in `rows` within the full hunk.
    pub row_offset: usize,
    /// `false` when the hunk continues on the next page.
    pub complete: bool,
    pub rows: Vec<DiffRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub segment: usize,
    pub path: String,
    pub old_path: Option<String>,
    pub status: FileStatus,
    pub old_mode: String,
    pub new_mode: String,
    pub old_oid: String,
    pub new_oid: String,
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
    pub binary: bool,
    /// Above the text size bound: summary only.
    pub too_large: bool,
    /// Row bound per file reached; remaining hunks are omitted.
    pub truncated: bool,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffPage {
    pub checkpoint_id: String,
    pub layout: Layout,
    pub attribution: Attribution,
    pub segments: Vec<Segment>,
    pub total_files: usize,
    pub files: Vec<FileDiff>,
    pub next_cursor: Option<DiffCursor>,
}

/// One entry of `diff-tree --raw -z`.
#[derive(Debug, Clone)]
struct RawEntry {
    segment: usize,
    from: String,
    to: String,
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    status: FileStatus,
    old_path: Option<String>,
    path: String,
}

impl Workspace {
    /// One page of a checkpoint's turn diff.
    pub fn turn_diff(&self, checkpoint_id: &str, req: &DiffRequest) -> Result<DiffPage> {
        let mut cp = self.checkpoint(checkpoint_id)?;
        let source = if cp.state == crate::checkpoint::CheckpointState::Open {
            let wt = self.get(&cp.worktree_id)?.worktree_path;
            cp.after = Some(self.snapshot(&wt)?);
            wt
        } else {
            if let (Some(after), Some(reviewed)) = (&mut cp.after, &cp.reviewed_commit) {
                after.commit.clone_from(reviewed);
            }
            self.read(|m| {
                m.worktree(&cp.worktree_id)
                    .map(|rec| &rec.repo_common_dir)
                    .or_else(|| m.archived_repos.get(&cp.worktree_id))
                    .cloned()
            })
            .ok_or_else(|| crate::GitError::NotFound(cp.worktree_id.clone()))?
        };
        let wt = source.as_path();
        let segs = segments(&cp);
        let mut entries = Vec::new();
        for seg in &segs {
            entries.extend(self.raw_entries(wt, seg)?);
        }
        let sizes = self.blob_sizes(wt, &entries)?;
        let max_rows = req
            .max_rows
            .unwrap_or(DEFAULT_PAGE_ROWS)
            .clamp(1, MAX_PAGE_ROWS);
        let cursor = req.cursor.unwrap_or_default();

        let mut files = Vec::new();
        let mut rows_left = max_rows;
        let mut bytes_left = PAGE_BYTE_BUDGET;
        let mut next_cursor = None;
        let mut i = cursor.file;
        'files: while i < entries.len() {
            if files.len() >= MAX_PAGE_FILES || rows_left == 0 || bytes_left == 0 {
                next_cursor = Some(DiffCursor {
                    file: i,
                    hunk: 0,
                    row: 0,
                });
                break;
            }
            let e = &entries[i];
            let mut fd = FileDiff {
                segment: e.segment,
                path: e.path.clone(),
                old_path: e.old_path.clone(),
                status: e.status,
                old_mode: e.old_mode.clone(),
                new_mode: e.new_mode.clone(),
                old_oid: e.old_oid.clone(),
                new_oid: e.new_oid.clone(),
                old_size: sizes.get(&e.old_oid).copied(),
                new_size: sizes.get(&e.new_oid).copied(),
                binary: false,
                too_large: false,
                truncated: false,
                hunks: Vec::new(),
            };
            let limit = self.config.max_diff_file_bytes;
            if fd.old_size.unwrap_or(0) > limit || fd.new_size.unwrap_or(0) > limit {
                fd.too_large = true;
            }
            if e.old_mode == SUBMODULE_MODE || e.new_mode == SUBMODULE_MODE {
                fd.binary = true;
            }
            if fd.too_large || fd.binary {
                rows_left = rows_left.saturating_sub(1);
                bytes_left = bytes_left.saturating_sub(256);
                files.push(fd);
                i += 1;
                continue;
            }
            let (hunks, binary, truncated) = self.file_hunks(wt, e)?;
            fd.binary = binary;
            fd.truncated = truncated;
            let (start_h, start_r) = if i == cursor.file {
                (cursor.hunk, cursor.row)
            } else {
                (0, 0)
            };
            rows_left = rows_left.saturating_sub(1);
            bytes_left = bytes_left.saturating_sub(256);
            for (h_idx, hunk) in hunks.into_iter().enumerate().skip(start_h) {
                let first = if h_idx == start_h { start_r } else { 0 };
                let total = hunk.rows.len();
                let mut taken = Vec::new();
                let mut r = first;
                while r < total && rows_left > 0 && bytes_left > 0 {
                    let row = &hunk.rows[r];
                    bytes_left = bytes_left.saturating_sub(row.text.len() + 48);
                    rows_left -= 1;
                    taken.push(row.clone());
                    r += 1;
                }
                let complete = r >= total;
                fd.hunks.push(Hunk {
                    rows: taken,
                    row_offset: first,
                    complete,
                    ..hunk
                });
                if !complete {
                    next_cursor = Some(DiffCursor {
                        file: i,
                        hunk: h_idx,
                        row: r,
                    });
                    files.push(fd);
                    break 'files;
                }
                if rows_left == 0 || bytes_left == 0 {
                    files.push(fd);
                    next_cursor = Some(DiffCursor {
                        file: i,
                        hunk: h_idx + 1,
                        row: 0,
                    });
                    break 'files;
                }
            }
            files.push(fd);
            i += 1;
        }
        // A cursor pointing past the last hunk of the last file is not a real next page.
        if let Some(c) = next_cursor {
            if c.file >= entries.len() {
                next_cursor = None;
            }
        }
        Ok(DiffPage {
            checkpoint_id: checkpoint_id.to_owned(),
            layout: req.layout,
            attribution: cp.attribution.clone(),
            segments: segs,
            total_files: entries.len(),
            files,
            next_cursor,
        })
    }

    fn raw_entries(&self, wt: &Path, seg: &Segment) -> Result<Vec<RawEntry>> {
        let out = self
            .git
            .cmd(wt)
            .args([
                "diff-tree",
                "-r",
                "-z",
                "-M",
                "--raw",
                "--no-commit-id",
                "--abbrev=64",
            ])
            .arg("--end-of-options")
            .args([seg.from_commit.as_str(), seg.to_commit.as_str()])
            .run()?;
        let mut fields = out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty());
        let mut entries = Vec::new();
        while let Some(meta) = fields.next() {
            let meta = String::from_utf8_lossy(meta);
            let meta = meta.trim_start_matches(':');
            let parts: Vec<&str> = meta.split(' ').collect();
            if parts.len() < 5 {
                break;
            }
            let code = parts[4];
            let status = match code.chars().next() {
                Some('A') => FileStatus::Added,
                Some('M') => FileStatus::Modified,
                Some('D') => FileStatus::Deleted,
                Some('R') => FileStatus::Renamed,
                Some('C') => FileStatus::Copied,
                Some('T') => FileStatus::TypeChanged,
                _ => FileStatus::Unknown,
            };
            let first = fields
                .next()
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .unwrap_or_default();
            let (old_path, path) = if matches!(status, FileStatus::Renamed | FileStatus::Copied) {
                let second = fields
                    .next()
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .unwrap_or_default();
                (Some(first), second)
            } else {
                (None, first)
            };
            entries.push(RawEntry {
                segment: seg.index,
                from: seg.from_commit.clone(),
                to: seg.to_commit.clone(),
                old_mode: parts[0].to_owned(),
                new_mode: parts[1].to_owned(),
                old_oid: parts[2].to_owned(),
                new_oid: parts[3].to_owned(),
                status,
                old_path,
                path,
            });
        }
        Ok(entries)
    }

    fn blob_sizes(&self, wt: &Path, entries: &[RawEntry]) -> Result<HashMap<String, u64>> {
        let mut oids: Vec<&str> = entries
            .iter()
            .flat_map(|e| [e.old_oid.as_str(), e.new_oid.as_str()])
            .filter(|o| o.bytes().any(|b| b != b'0'))
            .collect();
        oids.sort_unstable();
        oids.dedup();
        let mut sizes = HashMap::new();
        if oids.is_empty() {
            return Ok(sizes);
        }
        let mut input = String::new();
        for o in &oids {
            input.push_str(o);
            input.push('\n');
        }
        let out = self
            .git
            .cmd(wt)
            .args(["cat-file", "--batch-check=%(objectname) %(objectsize)"])
            .stdin(input.into_bytes())
            .run()?;
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((oid, size)) = line.split_once(' ') {
                if let Ok(size) = size.parse() {
                    sizes.insert(oid.to_owned(), size);
                }
            }
        }
        Ok(sizes)
    }

    /// Full normalized hunks of one file (bounded by `max_diff_rows_per_file`).
    fn file_hunks(&self, wt: &Path, e: &RawEntry) -> Result<(Vec<Hunk>, bool, bool)> {
        let mut cmd = self
            .git
            .cmd(wt)
            .args([
                "diff-tree",
                "-p",
                "-M",
                "-U3",
                "--no-commit-id",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
            ])
            .arg("--end-of-options")
            .args([e.from.as_str(), e.to.as_str()])
            .arg("--");
        if let Some(old) = &e.old_path {
            cmd = cmd.arg(old);
        }
        let out = cmd.arg(&e.path).run()?;
        Ok(parse_patch(&out.stdout, self.config.max_diff_rows_per_file))
    }
}

/// Parses a unified patch into hunks. Returns `(hunks, binary, truncated)`.
pub fn parse_patch(patch: &[u8], max_rows: usize) -> (Vec<Hunk>, bool, bool) {
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut binary = false;
    let mut truncated = false;
    let mut rows = 0usize;
    let (mut old_no, mut new_no) = (0u32, 0u32);
    let mut in_hunk = false;
    for raw in patch.split(|b| *b == b'\n') {
        if raw.starts_with(b"diff --git ") {
            in_hunk = false;
            continue;
        }
        if !in_hunk && raw.starts_with(b"Binary files ") {
            binary = true;
            continue;
        }
        if raw.starts_with(b"@@ ") {
            if rows >= max_rows {
                truncated = true;
                break;
            }
            if let Some(h) = parse_hunk_header(raw, hunks.len()) {
                old_no = h.old_start;
                new_no = h.new_start;
                hunks.push(h);
                in_hunk = true;
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            continue;
        };
        let (kind, body) = match raw.first() {
            Some(b' ') => (RowKind::Context, &raw[1..]),
            Some(b'+') => (RowKind::Add, &raw[1..]),
            Some(b'-') => (RowKind::Delete, &raw[1..]),
            Some(b'\\') => (RowKind::NoNewline, raw),
            None => continue,
            _ => {
                in_hunk = false;
                continue;
            }
        };
        if rows >= max_rows {
            truncated = true;
            break;
        }
        let (old_line, new_line) = match kind {
            RowKind::Context => {
                old_no += 1;
                new_no += 1;
                (Some(old_no - 1), Some(new_no - 1))
            }
            RowKind::Add => {
                new_no += 1;
                (None, Some(new_no - 1))
            }
            RowKind::Delete => {
                old_no += 1;
                (Some(old_no - 1), None)
            }
            RowKind::NoNewline => (None, None),
        };
        let mut text = String::from_utf8_lossy(body).into_owned();
        let cut = text.len() > MAX_ROW_TEXT;
        if cut {
            let mut at = MAX_ROW_TEXT;
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            text.truncate(at);
        }
        hunk.rows.push(DiffRow {
            kind,
            old_line,
            new_line,
            text,
            cut,
        });
        rows += 1;
    }
    (hunks, binary, truncated)
}

fn parse_hunk_header(line: &[u8], index: usize) -> Option<Hunk> {
    let text = String::from_utf8_lossy(line);
    let rest = text.strip_prefix("@@ ")?;
    let (ranges, section) = rest.split_once(" @@")?;
    let mut parts = ranges.split(' ');
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let range = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old)?;
    let (new_start, new_lines) = range(new)?;
    Some(Hunk {
        index,
        old_start,
        old_lines,
        new_start,
        new_lines,
        section: section.trim().to_owned(),
        row_offset: 0,
        complete: true,
        rows: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hunks_with_coordinates() {
        let patch = b"diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@ fn main\n a\n-b\n+B\n c\n@@ -10 +10,2 @@\n-x\n+y\n+z\n\\ No newline at end of file\n";
        let (hunks, binary, truncated) = parse_patch(patch, 100);
        assert!(!binary && !truncated);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].section, "fn main");
        let r = &hunks[0].rows;
        assert_eq!((r[0].old_line, r[0].new_line), (Some(1), Some(1)));
        assert_eq!((r[1].kind, r[1].old_line), (RowKind::Delete, Some(2)));
        assert_eq!((r[2].kind, r[2].new_line), (RowKind::Add, Some(2)));
        assert_eq!((r[3].old_line, r[3].new_line), (Some(3), Some(3)));
        assert_eq!((hunks[1].old_start, hunks[1].old_lines), (10, 1));
        assert_eq!(hunks[1].rows.last().unwrap().kind, RowKind::NoNewline);
    }

    #[test]
    fn detects_binary_and_truncates() {
        let (_, binary, _) =
            parse_patch(b"diff --git a/x b/x\nBinary files a/x and b/x differ\n", 10);
        assert!(binary);
        let mut patch = b"@@ -0,0 +1,50 @@\n".to_vec();
        for i in 0..50 {
            patch.extend_from_slice(format!("+{i}\n").as_bytes());
        }
        let (hunks, _, truncated) = parse_patch(&patch, 10);
        assert!(truncated);
        assert_eq!(hunks[0].rows.len(), 10);
    }
}
