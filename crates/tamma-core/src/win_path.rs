//! Windows path spellings, read as text without touching the disk.
//!
//! Tamma uses these rules only on Windows, but they are pure functions, so their tests run
//! on every OS. A spelling is either placed exactly ([`Resolved`]) or not at all (`None`).
//! A caller treats `None` as a place outside the run folder.
//!
//! Placed:
//! - `C:\a\b`, `C:/a/b` and mixed separators;
//! - UNC `\\host\share\a`;
//! - `\\?\C:\a` and `\\?\UNC\host\share\a`, only when every part is a plain name;
//! - relative paths, joined to a folder that is itself placed.
//!
//! `.` and `..` are resolved; `..` stops at the drive or share. The trailing dots and spaces
//! Windows drops from the last part are dropped. `file:stream` (an alternate data stream)
//! resolves to `file`, with [`Resolved::stream`] set. A part that looks like an 8.3 short
//! name (`RUNNER~1`) sets [`Resolved::short_name`]: it may be another spelling of a longer
//! name, so the caller must resolve it on disk or treat the path as outside.
//!
//! Not placed (`None`):
//! - drive-relative `C:x` (it depends on that drive's working folder);
//! - rooted `\x` with no drive (Git Bash and Windows put it in different places);
//! - device paths `\\.\…`, `//?/…`, `\??\…`, and device names (`NUL`, `COM1.txt`);
//! - `\\?\` paths with `.`, `..`, `/` or empty parts, and other `\\?\` forms;
//! - names made only of dots and spaces, a part other than the last one ending in a dot or
//!   a space, a stream on a part other than the last one;
//! - the characters `<`, `>`, `"`, `|` and control characters.
//!
//! [`WinPath::starts_with`] compares roots and parts ignoring ASCII case only. Other
//! letters must match exactly: Windows folds case with its own table, so a folded match
//! outside ASCII is not certain, and an uncertain path is outside.

use std::fmt;

/// A full Windows path in one spelling: a root (`C:` or `\\host\share`) and its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinPath {
    root: String,
    parts: Vec<String>,
}

/// A raw spelling, placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The file or folder. For `file:stream`, the file that holds the stream.
    pub path: WinPath,
    /// The last part named an alternate data stream (`file.txt:stream`).
    pub stream: bool,
    /// A part looks like an 8.3 short name (`RUNNER~1`).
    pub short_name: bool,
}

impl WinPath {
    /// A full path (`C:\…`, `\\host\share\…`, `\\?\C:\…`) with no stream. `None` for any
    /// other spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        let r = resolve(raw, None)?;
        (!r.stream).then_some(r.path)
    }

    /// `C:` or `\\host\share`.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The parts after the root.
    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    /// The root and the first `n` parts.
    pub fn prefix(&self, n: usize) -> WinPath {
        WinPath {
            root: self.root.clone(),
            parts: self.parts[..n.min(self.parts.len())].to_vec(),
        }
    }

    /// The last part, if any.
    pub fn file_name(&self) -> Option<&str> {
        self.parts.last().map(String::as_str)
    }

    /// True when `self` is `base` or inside it. Roots and parts are compared ignoring ASCII
    /// case only.
    pub fn starts_with(&self, base: &WinPath) -> bool {
        same(&self.root, &base.root)
            && self.parts.len() >= base.parts.len()
            && self.parts.iter().zip(&base.parts).all(|(a, b)| same(a, b))
    }

    /// The same path, ASCII case ignored.
    pub fn same_as(&self, other: &WinPath) -> bool {
        self.parts.len() == other.parts.len() && self.starts_with(other)
    }

    /// `self` with `parts` added (each must be a plain name; `None` otherwise).
    pub fn join(&self, parts: &[&str]) -> Option<WinPath> {
        let mut out = self.clone();
        for p in parts {
            let p = plain_part(p, true)?;
            out.parts.push(p);
        }
        Some(out)
    }
}

impl fmt::Display for WinPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.root)?;
        if self.parts.is_empty() {
            return f.write_str("\\");
        }
        for p in &self.parts {
            write!(f, "\\{p}")?;
        }
        Ok(())
    }
}

/// Places `raw`, joining a relative spelling to `base`. `None` when it can't be placed
/// with certainty (see the module notes).
pub fn resolve(raw: &str, base: Option<&WinPath>) -> Option<Resolved> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|'))
    {
        return None;
    }
    let mut flags = Flags::default();
    let b = raw.as_bytes();
    let sep = |i: usize| matches!(b.get(i), Some(b'\\' | b'/'));
    let (root, rest, verbatim, relative) = if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let (root, rest) = verbatim_root(rest)?;
        (Some(root), rest, true, false)
    } else if sep(0) && sep(1) {
        // `\\.\`, `//?/` and the like are device paths.
        if matches!(b.get(2), Some(b'.' | b'?')) && (sep(3) || b.len() == 3) {
            return None;
        }
        let (root, rest) = unc_root(&raw[2..], false)?;
        (Some(root), rest, false, false)
    } else if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if !sep(2) {
            // `C:x` reads from that drive's own working folder.
            return None;
        }
        (
            Some(format!("{}:", (b[0] as char).to_ascii_uppercase())),
            &raw[3..],
            false,
            false,
        )
    } else if sep(0) {
        // `\x`: the current drive's root under Windows, Git's own folder under Git Bash.
        return None;
    } else {
        (None, raw, false, true)
    };

    let pieces: Vec<&str> = if verbatim {
        if rest.is_empty() {
            Vec::new()
        } else {
            rest.split('\\').collect()
        }
    } else {
        rest.split(['\\', '/']).collect()
    };
    let mut ups = 0usize;
    let mut parts: Vec<String> = Vec::new();
    let last = pieces.len().saturating_sub(1);
    for (n, piece) in pieces.iter().enumerate() {
        let is_last = n == last;
        if verbatim {
            // Nothing is normalized after `\\?\`: only plain names are placed.
            if piece.is_empty() {
                if is_last && n > 0 {
                    continue;
                }
                return None;
            }
            if matches!(*piece, "." | "..") || piece.contains('/') {
                return None;
            }
        } else if piece.is_empty() || *piece == "." {
            continue;
        } else if *piece == ".." {
            if parts.pop().is_none() && relative {
                ups += 1;
            }
            continue;
        }
        // A last part of three or more dots (Go's `./...`) loses its dots: it names the
        // folder itself or a name in it, inside that folder either way, and taking the
        // folder is the stricter reading.
        if !verbatim && is_last && dots_only(piece) {
            continue;
        }
        let (name, stream) = match piece.split_once(':') {
            Some((name, _)) if is_last => (name, true),
            Some(_) => return None,
            None => (*piece, false),
        };
        let name = if verbatim || !is_last || stream {
            // A dot or space at the end of a folder or stream's file name may or may not be
            // dropped.
            if name.ends_with(['.', ' ']) {
                return None;
            }
            name
        } else {
            name.trim_end_matches(['.', ' '])
        };
        let name = plain_part(name, false)?;
        flags.stream |= stream;
        flags.short_name |= looks_short(&name);
        parts.push(name);
    }

    let path = match root {
        Some(root) => WinPath { root, parts },
        None => {
            let base = base?;
            let mut joined = base.clone();
            for _ in 0..ups {
                joined.parts.pop();
            }
            flags.short_name |= base.parts.iter().any(|p| looks_short(p));
            joined.parts.extend(parts);
            joined
        }
    };
    flags.short_name |= path.parts.iter().any(|p| looks_short(p));
    Some(Resolved {
        path,
        stream: flags.stream,
        short_name: flags.short_name,
    })
}

#[derive(Default)]
struct Flags {
    stream: bool,
    short_name: bool,
}

/// Three or more dots, then perhaps spaces.
fn dots_only(piece: &str) -> bool {
    let dots = piece.trim_end_matches(' ');
    dots.len() >= 3 && dots.bytes().all(|b| b == b'.')
}

/// `C:\rest` or `UNC\host\share\rest` after `\\?\`.
fn verbatim_root(rest: &str) -> Option<(String, &str)> {
    let b = rest.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return match b.get(2) {
            None => Some((format!("{}:", (b[0] as char).to_ascii_uppercase()), "")),
            Some(b'\\') => Some((
                format!("{}:", (b[0] as char).to_ascii_uppercase()),
                &rest[3..],
            )),
            Some(_) => None,
        };
    }
    let unc = rest.get(..4)?;
    if unc.eq_ignore_ascii_case(r"UNC\") {
        return unc_root(&rest[4..], true);
    }
    None
}

/// `host\share\rest`: the root `\\host\share` and the rest.
fn unc_root(rest: &str, verbatim: bool) -> Option<(String, &str)> {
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

/// A name that can be one part of a path: not empty, not only dots and spaces, no `:`, not
/// a device name.
fn plain_part(name: &str, check_seps: bool) -> Option<String> {
    if name.is_empty()
        || name.chars().all(|c| matches!(c, '.' | ' '))
        || name.contains(':')
        || (check_seps && name.contains(['\\', '/']))
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|'))
        || is_device(name)
    {
        return None;
    }
    Some(name.to_owned())
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9` (and the superscript-digit
/// forms), with or without an extension: Windows opens a device, not a file.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = upper.chars();
    let head: String = chars.by_ref().take(3).collect();
    let tail: String = chars.collect();
    matches!(head.as_str(), "COM" | "LPT")
        && matches!(
            tail.as_str(),
            "0" | "1"
                | "2"
                | "3"
                | "4"
                | "5"
                | "6"
                | "7"
                | "8"
                | "9"
                | "\u{b9}"
                | "\u{b2}"
                | "\u{b3}"
        )
}

/// A `~` followed by a digit: an 8.3 short name such as `RUNNER~1` or `SSH~1`.
pub fn looks_short(name: &str) -> bool {
    name.as_bytes()
        .windows(2)
        .any(|w| w[0] == b'~' && w[1].is_ascii_digit())
}

/// Equal ignoring ASCII case. Other letters must match exactly.
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The command as Windows programs (cmd, PowerShell, a native program's own argument
/// parser) read its backslashes: every unquoted `\` that a POSIX shell such as Git Bash
/// would drop is kept. `None` when there is no such backslash, so both readings agree.
///
/// Unquoted backslashes before filename characters are kept. Escaped whitespace, quotes,
/// shell operators and line breaks keep their shell meaning. In double quotes, backslash
/// pairs are kept for Windows path prefixes and other literal separators.
pub fn literal_backslash_reading(command: &str) -> Option<String> {
    let b = command.as_bytes();
    let mut out = String::with_capacity(command.len() + 8);
    let (mut single, mut double, mut changed) = (false, false, false);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if single {
            single = c != b'\'';
        } else if c == b'\\' {
            let next = command[i + 1..].chars().next();
            if next == Some('\\') {
                // Keep both backslashes through POSIX quote removal.
                out.push_str(r"\\\\");
                changed = true;
                i += 2;
                continue;
            }
            let path_char = !double
                && next.is_some_and(|n| {
                    !n.is_whitespace()
                        && !matches!(
                            n,
                            '\'' | '"' | '`' | '<' | '>' | '|' | '&' | ';' | '(' | ')'
                        )
                });
            out.push('\\');
            i += 1;
            if path_char {
                out.push('\\');
                changed = true;
            } else if let Some(ch) = next {
                // Keep an escape and its character together so it cannot change our quotes.
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        } else if c == b'"' {
            double = !double;
        } else if c == b'\'' && !double {
            single = true;
        }
        let ch = command[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(raw: &str) -> WinPath {
        WinPath::parse(raw).unwrap_or_else(|| panic!("{raw} is placed"))
    }

    fn shown(raw: &str) -> Option<String> {
        resolve(raw, None).map(|r| r.path.to_string())
    }

    #[test]
    fn drive_paths_in_every_separator_spelling_are_one_path() {
        for raw in [
            r"C:\run\src\main.rs",
            "C:/run/src/main.rs",
            r"C:\run/src\main.rs",
            r"c:\run\\src\.\main.rs",
            r"C:\run\src\x\..\main.rs",
        ] {
            assert_eq!(shown(raw).as_deref(), Some(r"C:\run\src\main.rs"), "{raw}");
        }
        assert_eq!(shown(r"C:\").as_deref(), Some(r"C:\"));
        assert_eq!(shown("C:/").as_deref(), Some(r"C:\"));
    }

    #[test]
    fn dot_dot_leaves_the_run_folder_and_stops_at_the_drive() {
        let run = full(r"C:\run");
        let ssh = full(r"C:\run\..\Users\x\.ssh");
        assert_eq!(ssh.to_string(), r"C:\Users\x\.ssh");
        assert!(!ssh.starts_with(&run));
        assert_eq!(full(r"C:\..\..\Windows").to_string(), r"C:\Windows");
        assert!(!full(r"C:\run\..\runner").starts_with(&run));
    }

    #[test]
    fn case_is_ignored_for_ascii_only() {
        let run = full(r"C:\run");
        assert!(full(r"c:\RUN").starts_with(&run));
        assert!(full(r"c:\RUN\Src").starts_with(&run));
        assert!(full(r"C:\run").same_as(&full(r"c:\Run")));
        assert!(!full(r"C:\runner").starts_with(&run));
        assert!(!full(r"D:\run").starts_with(&run));
        // Windows folds other letters with its own table: no match is assumed.
        let accented = full("C:\\\u{c9}t\u{e9}");
        assert!(!full("C:\\\u{e9}t\u{e9}").starts_with(&accented));
        // Kelvin sign: Unicode folds it to `k`, Tamma does not.
        assert!(!full("C:\\\u{212a}ey").starts_with(&full(r"C:\key")));
    }

    #[test]
    fn drive_relative_and_rooted_spellings_are_not_placed() {
        let base = full(r"C:\run");
        for raw in [
            "C:foo",
            r"C:..\Users",
            "C:",
            r"\Users\x",
            "/etc/passwd",
            "/c/run/x",
            r"\??\C:\run",
        ] {
            assert_eq!(resolve(raw, Some(&base)), None, "{raw}");
        }
    }

    #[test]
    fn unc_paths_are_placed_on_their_share() {
        let p = full(r"\\host\share\dir\f.txt");
        assert_eq!(p.root(), r"\\host\share");
        assert_eq!(p.to_string(), r"\\host\share\dir\f.txt");
        assert_eq!(full("//host/share/dir/f.txt"), p);
        assert!(full(r"\\HOST\Share\dir").starts_with(&full(r"\\host\share")));
        // `..` stops at the share.
        assert_eq!(
            full(r"\\host\share\..\..\other").to_string(),
            r"\\host\share\other"
        );
        // Another spelling of a local drive is not the drive.
        assert!(!full(r"\\localhost\C$\run").starts_with(&full(r"C:\run")));
        for raw in [r"\\host", r"\\host\", r"\\\share\x", r"\\..\share\x"] {
            assert_eq!(resolve(raw, None), None, "{raw}");
        }
    }

    #[test]
    fn verbatim_paths_are_placed_only_with_plain_names() {
        assert_eq!(
            shown(r"\\?\C:\run\evidence\checks.txt").as_deref(),
            Some(r"C:\run\evidence\checks.txt")
        );
        assert!(full(r"\\?\c:\RUN\x").starts_with(&full(r"C:\run")));
        assert_eq!(
            shown(r"\\?\UNC\host\share\x").as_deref(),
            Some(r"\\host\share\x")
        );
        // Bare verbatim drive and UNC share roots parse with empty parts.
        assert_eq!(
            shown(r"\\?\UNC\host\share").as_deref(),
            Some(r"\\host\share\")
        );
        assert_eq!(
            shown(r"\\?\UNC\host\share\").as_deref(),
            Some(r"\\host\share\")
        );
        assert!(full(r"\\?\UNC\HOST\Share\sub\f.txt").starts_with(&full(r"\\?\UNC\host\share")));
        assert!(full(r"\\?\UNC\host\share").same_as(&full(r"\\host\share")));
        assert_eq!(shown(r"\\?\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(shown(r"\\?\C:").as_deref(), Some(r"C:\"));
        for raw in [
            r"\\?\UNC\host\share\\x",
            r"\\?\UNC\host\share\\",
            r"\\?\C:\\x",
            r"\\?\C:\\",
            r"\\?\C:\run\..\Users\x\.ssh",
            r"\\?\C:\run\.\x",
            r"\\?\C:\run/x",
            r"\\?\C:\run\\x",
            r"\\?\C:\run\x.",
            r"\\?\C:\run\x ",
            r"\\?\C:run",
            r"\\?\Volume{0b1c}\x",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\x",
            r"\\.\C:\run\x",
            r"\\.\PhysicalDrive0",
            "//?/C:/run/x",
            "//./C:/run/x",
            r"\/?\C:\run",
        ] {
            assert_eq!(resolve(raw, None), None, "{raw}");
        }
    }

    #[test]
    fn trailing_dots_and_spaces_of_the_last_part_are_dropped() {
        assert_eq!(shown(r"C:\run\.env.").as_deref(), Some(r"C:\run\.env"));
        assert_eq!(shown(r"C:\run\.env . .").as_deref(), Some(r"C:\run\.env"));
        assert_eq!(shown(r"C:\run\a.txt  ").as_deref(), Some(r"C:\run\a.txt"));
        // On a folder name, or a name of only dots and spaces, it is not certain.
        for raw in [
            r"C:\run\.ssh.\id",
            r"C:\run\dir \x",
            r"C:\run\...\x",
            r"C:\run\ \x",
            r"C:\run\.. ",
            r"C:\run\ ",
        ] {
            assert_eq!(resolve(raw, None), None, "{raw}");
        }
        // Go's `./...`: the folder itself.
        assert_eq!(shown(r"C:\run\...").as_deref(), Some(r"C:\run"));
        assert_eq!(shown("C:/run/.... ").as_deref(), Some(r"C:\run"));
        assert_eq!(shown(r"\\?\C:\run\..."), None);
    }

    #[test]
    fn a_stream_resolves_to_its_file_and_is_flagged() {
        let r = resolve(r"C:\run\.env:secret", None).unwrap();
        assert!(r.stream);
        assert_eq!(r.path.to_string(), r"C:\run\.env");
        let r = resolve(r"C:\run\.env::$DATA", None).unwrap();
        assert!(r.stream);
        assert_eq!(r.path.file_name(), Some(".env"));
        let r = resolve(".env:x", Some(&full(r"C:\run"))).unwrap();
        assert!(r.stream);
        assert_eq!(r.path.to_string(), r"C:\run\.env");
        assert_eq!(WinPath::parse(r"C:\run\a.txt:s"), None);
        for raw in [r"C:\run\dir:s\x", r"C:\run\:s", r"C:\run\.env.:s"] {
            assert_eq!(resolve(raw, None), None, "{raw}");
        }
    }

    #[test]
    fn short_names_are_flagged_wherever_they_appear() {
        assert!(resolve(r"C:\Users\RUNNER~1\x", None).unwrap().short_name);
        assert!(resolve(r"C:\run\GIT~1\hooks", None).unwrap().short_name);
        let base = full(r"C:\PROGRA~1\run");
        assert!(resolve("src", Some(&base)).unwrap().short_name);
        assert!(!resolve(r"C:\run\a~b", None).unwrap().short_name);
        assert!(!resolve(r"C:\run\x", None).unwrap().short_name);
    }

    #[test]
    fn device_names_and_bad_characters_are_not_placed() {
        for raw in [
            r"C:\run\NUL",
            r"C:\run\nul.txt",
            r"C:\run\com1",
            r"C:\run\Lpt9.log",
            "C:\\run\\COM\u{b9}",
            r"C:\run\CON",
            r"C:\run\a|b",
            r"C:\run\a<b",
            "C:\\run\\a\u{1}b",
            "",
        ] {
            assert_eq!(resolve(raw, None), None, "{raw:?}");
        }
        assert!(resolve(r"C:\run\console.txt", None).is_some());
        assert!(resolve(r"C:\run\com10", None).is_some());
    }

    #[test]
    fn relative_spellings_join_their_folder() {
        let base = full(r"C:\run\src");
        let r = |raw: &str| resolve(raw, Some(&base)).map(|r| r.path.to_string());
        assert_eq!(r(r"lib\a.rs").as_deref(), Some(r"C:\run\src\lib\a.rs"));
        assert_eq!(r("../a.rs").as_deref(), Some(r"C:\run\a.rs"));
        assert_eq!(r(r"..\..\..\..\x").as_deref(), Some(r"C:\x"));
        assert_eq!(r(".").as_deref(), Some(r"C:\run\src"));
        assert_eq!(resolve("a.rs", None), None);
    }

    #[test]
    fn join_takes_plain_names_only() {
        let base = full(r"C:\run");
        assert_eq!(base.join(&["a", "b"]).unwrap().to_string(), r"C:\run\a\b");
        assert_eq!(base.join(&[".."]), None);
        assert_eq!(base.join(&[r"a\b"]), None);
        assert_eq!(base.join(&["a:s"]), None);
    }

    #[test]
    fn the_literal_reading_keeps_backslashes_a_posix_shell_drops() {
        let r = literal_backslash_reading;
        assert_eq!(
            r(r"echo x > C:\run\a.txt").as_deref(),
            Some(r"echo x > C:\\run\\a.txt")
        );
        assert_eq!(
            r(r"cat \\host\share\x").as_deref(),
            Some(r"cat \\\\host\\share\\x")
        );
        assert_eq!(r(r"cat src\.env").as_deref(), Some(r"cat src\\.env"));
        for name in [
            "@outside", "+name", "%name", ",name", "=name", "^name", "#name", "[name]",
        ] {
            assert_eq!(r(&format!(r"..\{name}")), Some(format!(r"..\\{name}")));
        }
        for path in [
            r"\\?\C:\run\file",
            r"\\.\pipe\example",
            r"\\localhost\share\file",
        ] {
            let word = format!("\"{path}\"");
            let literal = format!(r#""\\\\{}""#, &path[2..]);
            assert_eq!(r(&word), Some(literal));
        }
        // Quoted text, escaped blanks and operators, and line continuations are unchanged.
        assert_eq!(r(r"cat 'C:\run\a' && echo done"), None);
        assert_eq!(r(r#"cat "C:\run\a""#), None);
        assert_eq!(r("find . -exec rm {} \\;"), None);
        assert_eq!(r("cat my\\ file"), None);
        assert_eq!(r("ls \\\n -la"), None);
        assert_eq!(r("ls"), None);
        // `\\` before a blank is one word in both readings.
        assert_eq!(r(r"echo a\\ b").as_deref(), Some(r"echo a\\\\ b"));
        // Mixed: only the bare one changes.
        assert_eq!(
            r(r"cp 'C:\a' C:\b\c").as_deref(),
            Some(r"cp 'C:\a' C:\\b\\c")
        );
    }
}
