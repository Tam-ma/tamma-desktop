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

use std::path::{Path, PathBuf};

use tamma_core::win_path::{self, WinPath};

/// True when `path` is `root` or inside it.
pub(super) fn within(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    if let (Some(p), Some(r)) = (path.to_str(), root.to_str()) {
        if let Some(inside) = win_within(p, r) {
            return inside;
        }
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
    if let (Some(p), Some(r)) = (path.to_str(), root.to_str()) {
        if let (Some(_), Some(_)) = (WinPath::parse(p), WinPath::parse(r)) {
            return win_below(p, r);
        }
    }
    path.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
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

/// `path` inside `root` (ASCII case ignored). `None` when either is not a full Windows path.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_within(path: &str, root: &str) -> Option<bool> {
    Some(WinPath::parse(path)?.starts_with(&WinPath::parse(root)?))
}

/// The parts of `path` below `root`, joined by `/`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn win_below(path: &str, root: &str) -> Option<String> {
    let (p, r) = (WinPath::parse(path)?, WinPath::parse(root)?);
    p.starts_with(&r)
        .then(|| p.parts()[r.parts().len()..].join("/"))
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
        assert_eq!(win_within(r"c:\RUN\src", r"C:\run"), Some(true));
        assert_eq!(win_within(r"\\?\C:\run\src", r"C:\run"), Some(true));
        assert_eq!(win_within("C:/run/src", r"\\?\c:\Run"), Some(true));
        assert_eq!(win_within(r"C:\runner", r"C:\run"), Some(false));
        assert_eq!(
            win_within(r"C:\run\..\Users\x\.ssh", r"C:\run"),
            Some(false)
        );
        assert_eq!(win_within(r"\\?\C:\run\..\x", r"C:\run"), None);
        assert_eq!(win_within(r"\\host\share\run", r"C:\run"), Some(false));
        assert_eq!(win_within("/home/dev/run", "/home/dev"), None);
        assert_eq!(
            win_below(r"C:\RUN\Src\a.rs", r"c:\run").as_deref(),
            Some("Src/a.rs")
        );
        assert_eq!(win_below(r"C:\run", r"C:\run").as_deref(), Some(""));
        assert_eq!(win_below(r"D:\run\a", r"C:\run"), None);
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
}
