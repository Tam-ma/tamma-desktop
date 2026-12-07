//! How the matcher places and compares paths on each OS.
//!
//! Unix keeps `Path`'s own rules, unchanged. Windows uses [`tamma_core::win_path`]: one
//! spelling for `C:\`, `C:/`, `\\?\C:\` and mixed separators, `..` resolved, the trailing dots
//! and spaces Windows drops removed, ASCII case ignored, an alternate data stream read as its
//! file, and 8.3 short names resolved on disk. What can't be placed with certainty is
//! outside.
//!
//! The Windows rules are string functions (`win_*`), so their tests run on every OS. Only
//! the dispatchers below pick them, and only on Windows.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use tamma_core::win_path::{self, WinPath};

/// Unconditionally strips a Windows verbatim prefix (`\\?\UNC\...` -> `\\...`,
/// `\\?\<drive>:\...` -> `<drive>:\...`) for path comparison only, regardless of path length
/// (>260 chars included), while preserving all `..` and `.` components untouched.
///
/// Never strip `\\?\` before filesystem I/O (long paths on Windows still need `\\?\`), and never
/// strip device/volume prefixes such as `\\?\Volume{...}` or `\\?\GLOBALROOT\...`.
pub(super) fn strip_verbatim_prefix_str(raw: &str) -> Cow<'_, str> {
    let Some(rest) = raw.strip_prefix(r"\\?\") else {
        return Cow::Borrowed(raw);
    };
    if let Some(head) = rest.get(..4) {
        if head.eq_ignore_ascii_case(r"UNC\") {
            return Cow::Owned(format!(r"\\{}", &rest[4..]));
        }
    }
    let b = rest.as_bytes();
    if b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b.get(2), None | Some(b'\\'))
    {
        return Cow::Borrowed(rest);
    }
    Cow::Borrowed(raw)
}

/// Pure string helper for [`strip_raw_prefix`] on Windows paths: strips `root` from an
/// unnormalized `path` without collapsing any trailing `..` components, matching mixed
/// verbatim (`\\?\C:\...`, `\\?\UNC\...`) vs ordinary spellings regardless of path length
/// (>260 chars included) and ignoring ASCII case.
///
/// Works on every OS so its unit tests run everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_strip_raw_prefix<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let root_wp = WinPath::parse(root)?;
    let (path_root, mut rest, verbatim) = split_raw_win_root(path)?;
    if !path_root.eq_ignore_ascii_case(root_wp.root()) {
        return None;
    }
    for expected in root_wp.parts() {
        if !verbatim {
            loop {
                rest = rest.trim_start_matches(['\\', '/']);
                if rest == "." {
                    rest = "";
                    break;
                }
                if let Some(after) = rest.strip_prefix(r".\").or_else(|| rest.strip_prefix("./")) {
                    rest = after;
                } else {
                    break;
                }
            }
        }
        if rest.is_empty() {
            return None;
        }
        let split_at = if verbatim {
            rest.find('\\')
        } else {
            rest.find(['\\', '/'])
        };
        let (seg, tail) = match split_at {
            Some(idx) => (&rest[..idx], &rest[idx + 1..]),
            None => (rest, ""),
        };
        if seg.is_empty() || !seg.eq_ignore_ascii_case(expected) {
            return None;
        }
        rest = tail;
    }
    if verbatim {
        if rest.starts_with('\\') {
            return None;
        }
        Some(rest)
    } else {
        Some(rest.trim_start_matches(['\\', '/']))
    }
}

/// Splits a raw Windows path into `(normalized_root, remainder_after_root_sep, is_verbatim)`
/// without collapsing any `.` or `..` components in the remainder.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_raw_win_root(raw: &str) -> Option<(String, &str, bool)> {
    let b = raw.as_bytes();
    let sep = |i: usize| matches!(b.get(i), Some(b'\\' | b'/'));
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        // Verbatim paths on Windows do not treat `/` as a path separator.
        if rest.contains('/') {
            return None;
        }
        let rb = rest.as_bytes();
        if rb.len() >= 2 && rb[0].is_ascii_alphabetic() && rb[1] == b':' {
            let root = format!("{}:", (rb[0] as char).to_ascii_uppercase());
            return match rb.get(2) {
                None => Some((root, "", true)),
                Some(b'\\') => Some((root, &rest[3..], true)),
                Some(_) => None,
            };
        }
        if rest
            .get(..4)
            .is_some_and(|h| h.eq_ignore_ascii_case(r"UNC\"))
        {
            let (root, tail) = split_raw_unc_root(&rest[4..], true)?;
            return Some((root, tail, true));
        }
        return None;
    }
    if sep(0) && sep(1) {
        if matches!(b.get(2), Some(b'.' | b'?')) && (sep(3) || b.len() == 3) {
            return None;
        }
        let (root, tail) = split_raw_unc_root(&raw[2..], false)?;
        return Some((root, tail, false));
    }
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(2) {
        let root = format!("{}:", (b[0] as char).to_ascii_uppercase());
        return Some((root, &raw[3..], false));
    }
    None
}

#[cfg_attr(not(windows), allow(dead_code))]
fn split_raw_unc_root(rest: &str, verbatim: bool) -> Option<(String, &str)> {
    let is_sep = |c: char| c == '\\' || (!verbatim && c == '/');
    let mut it = rest.splitn(3, is_sep);
    let host = it.next()?;
    let share = it.next()?;
    let tail = it.next().unwrap_or("");
    for name in [host, share] {
        if name.is_empty()
            || matches!(name, "." | ".." | "?")
            || name.contains([':', '*', '?'])
            || name.ends_with(['.', ' '])
        {
            return None;
        }
    }
    Some((format!(r"\\{host}\{share}"), tail))
}

/// Pure string helper for `path_climbs_above_root` on Windows paths:
/// - `Some(false)`: `raw_operand` matched `repo_root` and stayed inside it at every lexical step.
/// - `Some(true)`: `raw_operand` matched `repo_root` and climbed above it (or is a malformed /
///   drive-relative / rooted spelling that cannot be placed under any root). Callers MUST NOT
///   clear `Some(true)` by retrying with a deeper canonical `cwd` or `root`.
/// - `None`: `repo_root` is not a Windows path, or the prefix of `raw_operand` / `eff_cwd` did
///   not match `repo_root` (so the caller may try `canon_root` / `canon_cwd` before failing
///   closed to `true`).
///
/// Handles mixed verbatim (`\\?\C:\...`, `\\?\UNC\...`) vs ordinary spellings regardless of
/// path length (>260 chars included). Works on every OS so its unit tests run everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_operand_climbs_above_root(
    eff_cwd: &str,
    raw_operand: &str,
    repo_root: &str,
) -> Option<bool> {
    let root_wp = WinPath::parse(repo_root)?;
    let rel_climbs = |rel: &str, start_depth: usize, verbatim: bool| -> bool {
        if verbatim && rel.contains('/') {
            return true;
        }
        let mut depth = start_depth;
        let parts: Vec<&str> = if verbatim {
            rel.split('\\').collect()
        } else {
            rel.split(['\\', '/']).collect()
        };
        let last = parts.len().saturating_sub(1);
        for (idx, seg) in parts.into_iter().enumerate() {
            if seg.is_empty() {
                if verbatim && !(idx == last && idx > 0) && !rel.is_empty() {
                    return true;
                }
                continue;
            }
            if seg == "." {
                if verbatim {
                    return true;
                }
                continue;
            }
            if seg == ".." {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
                continue;
            }
            depth += 1;
        }
        false
    };

    let b = raw_operand.as_bytes();
    let sep = |i: usize| matches!(b.get(i), Some(b'\\' | b'/'));
    if raw_operand.starts_with(r"\\?\") {
        // Malformed verbatim spelling (e.g. contains `/` or unknown device prefix) fails closed.
        if split_raw_win_root(raw_operand).is_none() {
            return Some(true);
        }
        let rel = win_strip_raw_prefix(raw_operand, repo_root)?;
        return Some(rel_climbs(rel, 0, true));
    }
    if sep(0) && sep(1) {
        if split_raw_win_root(raw_operand).is_none() {
            return Some(true);
        }
        let rel = win_strip_raw_prefix(raw_operand, repo_root)?;
        return Some(rel_climbs(rel, 0, false));
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if !sep(2) {
            return Some(true);
        }
        let rel = win_strip_raw_prefix(raw_operand, repo_root)?;
        return Some(rel_climbs(rel, 0, false));
    }
    if sep(0) {
        return Some(true);
    }

    let cwd_wp = WinPath::parse(eff_cwd)?;
    if !cwd_wp.starts_with(&root_wp) {
        return None;
    }
    let start_depth = cwd_wp.parts().len() - root_wp.parts().len();
    Some(rel_climbs(raw_operand, start_depth, false))
}

/// Evaluates `path_climbs_above_root` for Windows paths across lexical and canonical roots/cwds
/// without ever letting a deeper canonical `cwd` clear a lexical climb detected from `eff_cwd`.
/// Pure string function so its unit tests run on every OS.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_path_climbs_above_root(
    eff_cwd: &str,
    canon_cwd: impl FnOnce() -> Option<String>,
    raw_operand: &str,
    norm_root: &str,
    canon_root: Option<&str>,
) -> bool {
    if let Some(climbs) = win_operand_climbs_above_root(eff_cwd, raw_operand, norm_root) {
        return climbs;
    }
    if let Some(cr) = canon_root {
        if let Some(climbs) = win_operand_climbs_above_root(eff_cwd, raw_operand, cr) {
            return climbs;
        }
        if let Some(cc) = canon_cwd() {
            if let Some(climbs) = win_operand_climbs_above_root(&cc, raw_operand, cr) {
                return climbs;
            }
        }
    }
    true
}

/// True when `path` is `root` or inside it.
pub(super) fn within(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    if let Some(inside) = win_within(path.to_str(), root.to_str()) {
        return inside;
    }
    #[cfg(windows)]
    if root.is_absolute() {
        return false;
    }
    path.starts_with(root)
}

/// True when `a` and `b` name the same path.
pub(super) fn same(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    if let (Some(x), Some(y)) = (a.to_str(), b.to_str()) {
        if let (Some(x), Some(y)) = (WinPath::parse(x), WinPath::parse(y)) {
            return x.same_as(&y);
        }
    }
    a == b
}

/// `path` below `root`, with `/` between parts; `None` when it is not inside.
pub(super) fn below(path: &Path, root: &Path) -> Option<String> {
    #[cfg(windows)]
    if let Some(root) = root.to_str().and_then(WinPath::parse) {
        return win_below(&WinPath::parse(path.to_str()?)?, &root);
    }
    #[cfg(windows)]
    if root.is_absolute() {
        return None;
    }
    path.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
}

/// Strip a root from an unnormalized path without consuming any trailing parent components.
pub(super) fn strip_raw_prefix<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    #[cfg(windows)]
    if let (Some(p), Some(r)) = (path.to_str(), root.to_str()) {
        if is_windows_path(root) {
            return win_strip_raw_prefix(p, r).map(Path::new);
        }
    }
    #[cfg(windows)]
    if is_windows_path(root) {
        use std::path::{Component, Prefix};

        let mut remaining = path.components();
        for expected in root.components() {
            let actual = remaining.next()?;
            let matches = match (actual, expected) {
                (Component::Prefix(a), Component::Prefix(b)) => match (a.kind(), b.kind()) {
                    (
                        Prefix::Disk(x) | Prefix::VerbatimDisk(x),
                        Prefix::Disk(y) | Prefix::VerbatimDisk(y),
                    ) => x.eq_ignore_ascii_case(&y),
                    (
                        Prefix::UNC(a, b) | Prefix::VerbatimUNC(a, b),
                        Prefix::UNC(c, d) | Prefix::VerbatimUNC(c, d),
                    ) => {
                        matches!((a.to_str(), b.to_str(), c.to_str(), d.to_str()), (Some(a), Some(b), Some(c), Some(d)) if a.eq_ignore_ascii_case(c) && b.eq_ignore_ascii_case(d))
                    }
                    _ => false,
                },
                (Component::Normal(a), Component::Normal(b)) => {
                    b.to_str().is_some_and(|b| part_is(a, b))
                }
                _ => actual == expected,
            };
            if !matches {
                return None;
            }
        }
        return Some(remaining.as_path());
    }
    path.strip_prefix(root).ok()
}

/// Text for a path rule to match: ASCII case folded on Windows, unchanged elsewhere.
pub(super) fn fold(text: &str) -> String {
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text.to_owned()
    }
}

/// True when a path part is `name` (ASCII case ignored on Windows).
pub(super) fn part_is(part: &std::ffi::OsStr, name: &str) -> bool {
    if cfg!(windows) {
        part.to_str().is_some_and(|p| p.eq_ignore_ascii_case(name))
    } else {
        part == name
    }
}

/// True for a verbatim path (`\\?\…`), which Windows reads exactly as written: nothing in it
/// may be re-spelled. One that [`normalized`] can't parse (a `/` or `..` after the prefix) is
/// kept as typed, so it is inside no folder. Rebuilding it part by part with `PathBuf::push`
/// would not keep it: on Windows `push` onto a verbatim path splits what it adds at `/`.
pub(super) fn is_verbatim(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.starts_with(r"\\?\"))
}

/// The one spelling of a full Windows path (`None` on other OSes or for any other
/// spelling).
pub(super) fn normalized(path: &Path) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let w = WinPath::parse(path.to_str()?)?;
    Some(PathBuf::from(w.to_string()))
}

/// Where a typed path lands on Windows, joined to `cwd`: `Some((path, stream))` when placed
/// (`stream`: it named an alternate data stream of `path`), `None` when it can't be placed.
/// Not used on other OSes.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn place(raw: &str, cwd: Option<&Path>) -> Option<(PathBuf, bool)> {
    let (p, stream) = win_place(raw, cwd.and_then(Path::to_str), &disk_canon)?;
    Some((PathBuf::from(p), stream))
}

/// True when `p` is a full Windows path (`C:\…`, `\\host\share\…`, `\\?\C:\…`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn is_windows_path(p: &Path) -> bool {
    p.to_str().and_then(WinPath::parse).is_some()
}

/// The result of resolving a path on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Canon {
    /// Its full long spelling.
    Found(String),
    /// Nothing is there (so a short-looking name in it is a plain new name).
    Missing,
    /// It could not be read.
    Failed,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn disk_canon(p: &WinPath) -> Canon {
    match tamma_core::paths::canonicalize(PathBuf::from(p.to_string())) {
        Ok(c) => c
            .to_str()
            .map_or(Canon::Failed, |s| Canon::Found(s.to_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Canon::Missing,
        Err(_) => Canon::Failed,
    }
}

/// `path` inside `root` (ASCII case ignored). Only a non-Windows root permits the native fallback.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_within(path: Option<&str>, root: Option<&str>) -> Option<bool> {
    let root = WinPath::parse(root?)?;
    Some(
        path.and_then(WinPath::parse)
            .is_some_and(|p| p.starts_with(&root)),
    )
}

/// The parts of `path` below `root`, joined by `/`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_below(path: &WinPath, root: &WinPath) -> Option<String> {
    path.starts_with(root)
        .then(|| path.parts()[root.parts().len()..].join("/"))
}

/// Places `raw` (joined to `cwd`), resolving short names with `canon`.
pub(super) fn win_place(
    raw: &str,
    cwd: Option<&str>,
    canon: &dyn Fn(&WinPath) -> Canon,
) -> Option<(String, bool)> {
    // A relative path needs a working folder that is a full Windows path; a full path does
    // not.
    let base = cwd.and_then(WinPath::parse);
    // An empty word (`cd ''`) stays in the working folder, as `Path::join` has it.
    let raw = if raw.is_empty() { "." } else { raw };
    let r = win_path::resolve(raw, base.as_ref())?;
    let path = if r.short_name {
        expand_short_names(r.path, canon)?
    } else {
        r.path
    };
    Some((path.to_string(), r.stream))
}

/// Replaces 8.3 short names with the long names they stand for. From the last short-looking
/// part back: if the folder up to it exists, its long spelling replaces that prefix; if it
/// doesn't exist, that part is a plain new name. `None` when the disk can't tell.
pub(super) fn expand_short_names(
    path: WinPath,
    canon: &dyn Fn(&WinPath) -> Canon,
) -> Option<WinPath> {
    let parts = path.parts().to_vec();
    for i in (0..parts.len()).rev() {
        if !win_path::looks_short(&parts[i]) {
            continue;
        }
        let prefix = path.prefix(i + 1);
        match canon(&prefix) {
            Canon::Found(long) => {
                let long = WinPath::parse(&long)?;
                if long.parts().iter().any(|p| win_path::looks_short(p)) {
                    return None;
                }
                let rest: Vec<&str> = parts[i + 1..].iter().map(String::as_str).collect();
                return long.join(&rest);
            }
            Canon::Missing => continue,
            Canon::Failed => return None,
        }
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> WinPath {
        WinPath::parse(s).unwrap()
    }

    #[test]
    fn containment_ignores_case_and_separator_spelling() {
        let within = |path, root| win_within(Some(path), Some(root));
        assert_eq!(within(r"c:\RUN\src", r"C:\run"), Some(true));
        assert_eq!(within(r"\\?\C:\run\src", r"C:\run"), Some(true));
        assert_eq!(within("C:/run/src", r"\\?\c:\Run"), Some(true));
        assert_eq!(within(r"C:\runner", r"C:\run"), Some(false));
        assert_eq!(within(r"C:\run\..\Users\x\.ssh", r"C:\run"), Some(false));
        assert_eq!(within(r"\\?\C:\run\..\x", r"C:\run"), Some(false));
        assert_eq!(within(r"C:\run\file:stream", r"C:\run"), Some(false));
        assert_eq!(win_within(None, Some(r"C:\run")), Some(false));
        assert_eq!(within(r"\\host\share\run", r"C:\run"), Some(false));
        assert_eq!(within("/home/dev/run", "/home/dev"), None);
        assert_eq!(
            win_below(&w(r"C:\RUN\Src\a.rs"), &w(r"c:\run")).as_deref(),
            Some("Src/a.rs")
        );
        assert_eq!(win_below(&w(r"C:\run"), &w(r"C:\run")).as_deref(), Some(""));
        assert_eq!(win_below(&w(r"D:\run\a"), &w(r"C:\run")), None);
    }

    #[cfg(windows)]
    #[test]
    fn raw_prefix_comparison_keeps_parent_components() {
        assert_eq!(
            strip_raw_prefix(Path::new(r"\\?\C:\RUN\Link"), Path::new(r"c:\run")),
            Some(Path::new("Link"))
        );
        assert_eq!(
            strip_raw_prefix(Path::new(r"C:\RUN\Link\..\file"), Path::new(r"c:\run")),
            Some(Path::new(r"Link\..\file"))
        );
        assert_eq!(
            strip_raw_prefix(Path::new(r"C:\Runner\file"), Path::new(r"c:\run")),
            None
        );
    }

    #[test]
    fn typed_paths_are_placed_from_the_working_folder() {
        let none = |_: &WinPath| Canon::Failed;
        let cwd = Some(r"C:\run");
        assert_eq!(
            win_place(r"src\.\a.rs", cwd, &none),
            Some((r"C:\run\src\a.rs".into(), false))
        );
        assert_eq!(
            win_place(r"..\Users\x\.ssh\id", cwd, &none),
            Some((r"C:\Users\x\.ssh\id".into(), false))
        );
        assert_eq!(
            win_place(".env:hidden", cwd, &none),
            Some((r"C:\run\.env".into(), true))
        );
        assert_eq!(win_place("C:foo", cwd, &none), None);
        assert_eq!(win_place(r"\\?\C:\run\..\x", cwd, &none), None);
        assert_eq!(win_place("/etc/passwd", cwd, &none), None);
        assert_eq!(win_place("a.rs", None, &none), None);
        assert_eq!(win_place("a.rs", Some("/repo"), &none), None);
        assert_eq!(win_place("", cwd, &none), Some((r"C:\run".into(), false)));
        assert_eq!(
            win_place("./...", cwd, &none),
            Some((r"C:\run".into(), false))
        );
        assert_eq!(
            win_place(r"D:\x", Some("/repo"), &none),
            Some((r"D:\x".into(), false))
        );
    }

    #[test]
    fn short_names_resolve_on_disk_or_fail_closed() {
        let disk = |p: &WinPath| match p.to_string().to_ascii_lowercase().as_str() {
            r"c:\users\runner~1" => Canon::Found(r"C:\Users\runneradmin".into()),
            r"c:\run\git~1" => Canon::Found(r"\\?\C:\run\.git".into()),
            r"c:\run\locked~1" => Canon::Failed,
            _ => Canon::Missing,
        };
        let cwd = Some(r"C:\run");
        assert_eq!(
            win_place(r"C:\Users\RUNNER~1\AppData\x", cwd, &disk),
            Some((r"C:\Users\runneradmin\AppData\x".into(), false))
        );
        // `.git` hides behind its short name.
        assert_eq!(
            win_place(r"GIT~1\hooks\pre-commit", cwd, &disk),
            Some((r"C:\run\.git\hooks\pre-commit".into(), false))
        );
        // A short-looking name that doesn't exist is a plain new name; one before it is
        // still resolved.
        assert_eq!(
            win_place(r"C:\Users\RUNNER~1\NEW~1", cwd, &disk),
            Some((r"C:\Users\runneradmin\NEW~1".into(), false))
        );
        assert_eq!(win_place(r"LOCKED~1\x", cwd, &disk), None);
        let still_short = |_: &WinPath| Canon::Found(r"C:\PROGRA~1".into());
        assert_eq!(win_place(r"C:\PROGRA~1\x", None, &still_short), None);
        assert_eq!(
            expand_short_names(w(r"C:\run\x"), &|_| Canon::Failed),
            Some(w(r"C:\run\x"))
        );
    }

    /// Recorded on Windows CI for PR #579: a test joined the run's verbatim scratch path with
    /// `/`. After `\\?\` a `/` is not a separator, so the typed path can't be placed: it is
    /// inside no folder, not the run's scratch and not Tamma's state. Joined with `\`, it is in
    /// the scratch folder.
    #[test]
    fn a_slash_after_a_verbatim_prefix_is_part_of_the_name() {
        let scratch =
            r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpITZ3cL\state\worktrees\scratch\wt-1";
        let state = r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpITZ3cL\state";
        let slash = format!("{scratch}/test.log");
        assert_eq!(win_within(Some(&slash), Some(scratch)), Some(false));
        assert_eq!(win_within(Some(&slash), Some(state)), Some(false));
        assert_eq!(split_raw_win_root(&slash), None);
        let backslash = format!(r"{scratch}\test.log");
        assert_eq!(win_within(Some(&backslash), Some(scratch)), Some(true));
    }

    /// The same recorded path is verbatim, so it is kept as typed (see `normalize_path`).
    #[test]
    fn a_verbatim_path_is_recognised_on_every_os() {
        let typed = r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpd45OF3\state\worktrees\scratch\wt-1/test.log";
        assert!(is_verbatim(Path::new(typed)));
        for other in [
            r"C:\Users\x/test.log",
            r"\\host\share\x",
            "/tmp/x",
            r"\\.\C:\x",
        ] {
            assert!(!is_verbatim(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn long_verbatim_and_unc_descendants_compare_under_short_root() {
        let long_seg = "a".repeat(270);
        let short_root = r"C:\run";
        let long_verbatim = format!(r"\\?\C:\run\{long_seg}\evidence\checks.txt");
        assert!(long_verbatim.len() > 260);
        assert_eq!(
            win_within(Some(&long_verbatim), Some(short_root)),
            Some(true)
        );
        assert_eq!(
            win_strip_raw_prefix(&long_verbatim, short_root),
            Some(format!(r"{long_seg}\evidence\checks.txt").as_str())
        );
        assert_eq!(
            strip_verbatim_prefix_str(&long_verbatim).as_ref(),
            format!(r"C:\run\{long_seg}\evidence\checks.txt")
        );

        let unc_root = r"\\server\share\run";
        let long_unc_verbatim = format!(r"\\?\UNC\SERVER\Share\run\{long_seg}\checks.txt");
        assert_eq!(
            win_within(Some(&long_unc_verbatim), Some(unc_root)),
            Some(true)
        );
        assert_eq!(
            win_strip_raw_prefix(&long_unc_verbatim, unc_root),
            Some(format!(r"{long_seg}\checks.txt").as_str())
        );
        assert_eq!(
            strip_verbatim_prefix_str(&long_unc_verbatim).as_ref(),
            format!(r"\\SERVER\Share\run\{long_seg}\checks.txt")
        );
        // Bare verbatim UNC share root containment and prefix stripping.
        assert_eq!(
            win_within(
                Some(r"\\?\UNC\SERVER\Share\sub\file.txt"),
                Some(r"\\?\UNC\server\share")
            ),
            Some(true)
        );
        assert_eq!(
            win_within(Some(r"\\?\UNC\server\share"), Some(r"\\server\share")),
            Some(true)
        );
        assert_eq!(
            win_strip_raw_prefix(
                r"\\?\UNC\SERVER\Share\sub\..\file.txt",
                r"\\?\UNC\server\share"
            ),
            Some(r"sub\..\file.txt")
        );
        assert_eq!(
            win_strip_raw_prefix(r"\\?\UNC\server\share", r"\\server\share"),
            Some("")
        );
        assert_eq!(
            win_strip_raw_prefix(r"\\?\UNC\server\share\\sub", r"\\?\UNC\server\share"),
            None
        );

        // Preserves `..` components without collapsing and leaves device prefixes untouched.
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\C:\run\a\..\b").as_ref(),
            r"C:\run\a\..\b"
        );
        assert_eq!(
            strip_verbatim_prefix_str(r"\\?\Volume{0b1c}\run").as_ref(),
            r"\\?\Volume{0b1c}\run"
        );
    }

    #[test]
    fn win_operand_climbs_above_root_handles_verbatim_and_long_paths() {
        let root = r"C:\repo";
        let long_seg = "d".repeat(270);
        let long_verbatim_op = format!(r"\\?\C:\repo\{long_seg}\file.rs");
        assert!(long_verbatim_op.len() > 260);

        // Verbatim in-tree operands (short and >260 chars) stay inside root.
        assert_eq!(
            win_operand_climbs_above_root(root, r"\\?\C:\repo\src\a.rs", root),
            Some(false)
        );
        assert_eq!(
            win_operand_climbs_above_root(root, &long_verbatim_op, root),
            Some(false)
        );
        // Verbatim UNC in-tree operand stays inside UNC root.
        let unc_root = r"\\server\share\repo";
        let unc_op = format!(r"\\?\UNC\SERVER\Share\repo\{long_seg}\file.rs");
        assert_eq!(
            win_operand_climbs_above_root(unc_root, &unc_op, unc_root),
            Some(false)
        );
        // Long verbatim cwd under short root allows relative traversal that stays inside.
        let long_cwd = format!(r"\\?\C:\repo\{long_seg}\sub");
        assert_eq!(
            win_operand_climbs_above_root(&long_cwd, r"..\sibling\a.rs", root),
            Some(false)
        );
        // Verbatim climbing / outside / malformed operands fail closed.
        assert_eq!(
            win_operand_climbs_above_root(root, r"\\?\C:\repo\..\repo\src\a.rs", root),
            Some(true)
        );
        assert_eq!(
            win_operand_climbs_above_root(root, r"\\?\C:\repo\src\..\..\repo\a.rs", root),
            Some(true)
        );
        // Prefix mismatch outside root returns `None` from `win_operand_climbs_above_root`, and
        // `win_path_climbs_above_root` fails closed to `true`.
        assert_eq!(
            win_operand_climbs_above_root(root, r"\\?\C:\other\a.rs", root),
            None
        );
        assert!(win_path_climbs_above_root(
            root,
            || None,
            r"\\?\C:\other\a.rs",
            root,
            Some(root)
        ));
        assert_eq!(
            win_operand_climbs_above_root(root, r"\\?\C:\repo/src/a.rs", root),
            Some(true)
        );
        assert_eq!(
            win_operand_climbs_above_root(&long_cwd, r"..\..\..\repo\a.rs", root),
            Some(true)
        );
        // A lexical climb detected from a shallower symlinked `eff_cwd` (`C:\repo\link`, depth 1)
        // MUST NOT be cleared by retrying with a deeper `canon_cwd` (`C:\repo\a\b\c`, depth 3).
        assert_eq!(
            win_operand_climbs_above_root(r"C:\repo\link", r"..\..\repo\file.rs", root),
            Some(true)
        );
        assert!(
            win_path_climbs_above_root(
                r"C:\repo\link",
                || Some(r"C:\repo\a\b\c".to_owned()),
                r"..\..\repo\file.rs",
                root,
                Some(root),
            ),
            "deeper canonical cwd must never clear a lexical climb detected from eff_cwd"
        );
        // Conversely, when `eff_cwd` is a symlinked alias outside `norm_root` (prefix mismatch ->
        // `None`), fallback to `(canon_cwd, canon_root)` still resolves an in-tree operand.
        assert!(
            !win_path_climbs_above_root(
                r"C:\alias_repo\sub",
                || Some(r"C:\repo\sub".to_owned()),
                r"..\file.rs",
                root,
                Some(root),
            ),
            "alias cwd outside norm_root should still allow canonical in-tree operand"
        );
    }
}
