//! Pure planning for the Windows backend: names, command lines, environment blocks and the
//! guard on which folders may ever receive a grant. No FFI, so it builds (and its unit tests
//! run) on every platform; the Win32 side is in [`crate::windows`].

#![cfg_attr(not(windows), allow(dead_code))]

/// The AppContainer name of a run: `Tamma.Run.<volume serial>-<file index>` of the run folder.
/// The file id names the folder itself (not one of its spellings), stays the same for the run's
/// whole life and needs no hashing; a recreated folder gets a new id and a new container.
pub fn container_name(volume_serial: u32, file_index: u64) -> String {
    format!("Tamma.Run.{volume_serial:08x}-{file_index:016x}")
}

/// Appends one argument quoted the way `CommandLineToArgvW` and the MSVC runtime read it back.
fn push_quoted(out: &mut Vec<u16>, arg: &[u16]) {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let needs_quotes = arg.is_empty()
        || arg
            .iter()
            .any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == QUOTE);
    if !needs_quotes {
        out.extend_from_slice(arg);
        return;
    }
    out.push(QUOTE);
    let mut backslashes = 0usize;
    for &c in arg {
        if c == BACKSLASH {
            backslashes += 1;
            continue;
        }
        if c == QUOTE {
            // Backslashes before a quote are doubled, and the quote is escaped.
            out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        }
        backslashes = 0;
        out.push(c);
    }
    // Backslashes before the closing quote are doubled.
    out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    out.push(QUOTE);
}

/// The NUL-terminated command line for `CreateProcessW`. The program is always quoted.
/// Refuses NULs, a program with a quote, and batch files (`cmd.exe` would parse the line again
/// with its own rules: callers run `cmd.exe` explicitly instead).
pub fn command_line(program: &[u16], args: &[Vec<u16>]) -> Result<Vec<u16>, &'static str> {
    if program.contains(&0) || args.iter().any(|a| a.contains(&0)) {
        return Err("command_nul");
    }
    if program.contains(&(b'"' as u16)) {
        return Err("program_quote");
    }
    let lower: String = String::from_utf16_lossy(program).to_ascii_lowercase();
    if lower.ends_with(".bat") || lower.ends_with(".cmd") {
        return Err("program_batch");
    }
    let mut out = Vec::new();
    out.push(b'"' as u16);
    out.extend_from_slice(program);
    out.push(b'"' as u16);
    for arg in args {
        out.push(b' ' as u16);
        push_quoted(&mut out, arg);
    }
    if out.len() >= 32_767 {
        return Err("command_long");
    }
    out.push(0);
    Ok(out)
}

/// A Windows path folded for comparison: `\\?\` dropped, `/` as `\`, lower case, no trailing
/// separator. `None` for anything that is not a plain absolute drive path (UNC shares, device
/// paths, relative paths, `.`/`..` components).
pub fn fold_path(path: &str) -> Option<String> {
    let p = path.replace('/', "\\");
    let p = p.strip_prefix(r"\\?\").unwrap_or(&p);
    if p.starts_with(r"\\") || p.starts_with(r"UNC\") {
        return None;
    }
    let bytes = p.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    let folded = p.to_lowercase();
    let trimmed = folded.trim_end_matches('\\');
    let rest = trimmed.get(3..).unwrap_or("");
    if rest
        .split('\\')
        .any(|c| c == "." || c == ".." || (c.is_empty() && !rest.is_empty()))
    {
        return None;
    }
    if rest.is_empty() {
        // A drive root: keep its separator.
        return Some(format!("{}\\", &trimmed[..2]));
    }
    Some(trimmed.to_string())
}

/// `true` when `inner` is `outer` or inside it. Both are already [`fold_path`]ed.
pub fn is_within(inner: &str, outer: &str) -> bool {
    if inner == outer {
        return true;
    }
    let outer = outer.trim_end_matches('\\');
    inner.len() > outer.len()
        && inner.starts_with(outer)
        && inner.as_bytes().get(outer.len()) == Some(&b'\\')
}

/// Which folders a grant may land on.
///
/// A target must be strictly inside one of `allowed_roots` (Tamma's state root, which holds the
/// run worktrees and their scratch folders), and must never be a protected folder or an ancestor
/// of one: the person's profile, `%APPDATA%`, `%LOCALAPPDATA%`, Program Files, Windows, and
/// Tamma's sandbox canary. Being *inside* a protected folder is fine (the state root lives in
/// the profile); covering one is not.
#[derive(Debug, Clone, Default)]
pub struct GrantGuard {
    allowed_roots: Vec<String>,
    protected: Vec<String>,
}

impl GrantGuard {
    /// Folds every root; unusable roots are dropped (so a bad root can only refuse more).
    pub fn new<'a>(
        allowed_roots: impl IntoIterator<Item = &'a str>,
        protected: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let allowed_roots = allowed_roots.into_iter().filter_map(fold_path).collect();
        let protected = protected.into_iter().filter_map(fold_path).collect();
        GrantGuard {
            allowed_roots,
            protected,
        }
    }

    /// `Ok(folded target)` or a closed refusal code.
    pub fn check(&self, target: &str) -> Result<String, &'static str> {
        let folded = fold_path(target).ok_or("grant_path_shape")?;
        // Drive root, or a first-level folder (`C:\Users`).
        if folded.len() <= 3 || !folded[3..].contains('\\') {
            return Err("grant_path_shallow");
        }
        let allowed = self
            .allowed_roots
            .iter()
            .any(|root| folded != *root && is_within(&folded, root));
        if !allowed {
            return Err("grant_outside_allowed_root");
        }
        for p in &self.protected {
            if is_within(p, &folded) {
                return Err("grant_covers_protected");
            }
        }
        if folded.split('\\').any(|c| c == ".ssh" || c == ".gnupg") {
            return Err("grant_secret_folder");
        }
        Ok(folded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn line(program: &str, args: &[&str]) -> String {
        let args: Vec<Vec<u16>> = args.iter().map(|a| w(a)).collect();
        let mut out = command_line(&w(program), &args).expect("line");
        assert_eq!(out.pop(), Some(0));
        String::from_utf16(&out).expect("utf16")
    }

    #[test]
    fn container_names_fit_the_appcontainer_limits() {
        let name = container_name(0x1234_abcd, 0x0001_0000_0000_002a);
        assert_eq!(name, "Tamma.Run.1234abcd-000100000000002a");
        assert!(name.len() <= 64);
        assert!(name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'));
        assert_eq!(container_name(u32::MAX, u64::MAX).len(), 35);
    }

    #[test]
    fn command_lines_round_trip_msvc_rules() {
        assert_eq!(
            line(r"C:\Program Files\nodejs\node.exe", &["--version"]),
            r#""C:\Program Files\nodejs\node.exe" --version"#
        );
        assert_eq!(line(r"C:\x.exe", &["a b", ""]), r#""C:\x.exe" "a b" """#);
        assert_eq!(
            line(r"C:\x.exe", &[r#"say "hi""#]),
            r#""C:\x.exe" "say \"hi\"""#
        );
        assert_eq!(line(r"C:\x.exe", &[r"dir\ x\"]), r#""C:\x.exe" "dir\ x\\""#);
        assert_eq!(
            line(r"C:\x.exe", &[r#"a\"b c"#]),
            r#""C:\x.exe" "a\\\"b c""#
        );
        assert_eq!(
            line(r"C:\x.exe", &[r"plain\path"]),
            r#""C:\x.exe" plain\path"#
        );
    }

    #[test]
    fn command_lines_refuse_batch_files_quotes_and_nul() {
        assert_eq!(command_line(&w(r"C:\t\run.CMD"), &[]), Err("program_batch"));
        assert_eq!(command_line(&w(r"C:\t\run.bat"), &[]), Err("program_batch"));
        assert_eq!(
            command_line(&w("C:\\t\\a\"b.exe"), &[]),
            Err("program_quote")
        );
        assert_eq!(
            command_line(&w(r"C:\x.exe"), &[vec![b'a' as u16, 0]]),
            Err("command_nul")
        );
    }

    #[test]
    fn fold_path_accepts_only_plain_drive_paths() {
        assert_eq!(fold_path(r"D:\Dev\Run\").as_deref(), Some(r"d:\dev\run"));
        assert_eq!(fold_path(r"\\?\D:\Dev\Run").as_deref(), Some(r"d:\dev\run"));
        assert_eq!(fold_path("D:/Dev/Run").as_deref(), Some(r"d:\dev\run"));
        assert_eq!(fold_path(r"D:\").as_deref(), Some(r"d:\"));
        assert_eq!(fold_path(r"\\server\share\x"), None);
        assert_eq!(fold_path(r"\\?\UNC\server\share"), None);
        assert_eq!(fold_path(r"D:\a\..\b"), None);
        assert_eq!(fold_path(r"D:\a\\b"), None);
        assert_eq!(fold_path("relative"), None);
    }

    fn guard() -> GrantGuard {
        GrantGuard::new(
            [r"D:\Profiles\dev\.tamma\worktrees"],
            [
                r"D:\Profiles\dev",
                r"D:\Profiles\dev\AppData\Roaming",
                r"D:\Profiles\dev\AppData\Local",
                r"C:\Program Files",
                r"C:\Windows",
                r"D:\Profiles\dev\.tamma",
            ],
        )
    }

    #[test]
    fn grants_land_only_inside_the_worktrees_root() {
        let g = guard();
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma\worktrees\run-1")
                .as_deref(),
            Ok(r"d:\profiles\dev\.tamma\worktrees\run-1")
        );
        assert!(g
            .check(r"D:\Profiles\dev\.tamma\worktrees\scratch\run-1")
            .is_ok());
        // The root itself, its parents, siblings and the profile are refused.
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma\worktrees"),
            Err("grant_outside_allowed_root")
        );
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma"),
            Err("grant_outside_allowed_root")
        );
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma\worktreesX\a"),
            Err("grant_outside_allowed_root")
        );
        assert_eq!(
            g.check(r"D:\Profiles\dev\Documents"),
            Err("grant_outside_allowed_root")
        );
        assert_eq!(g.check(r"D:\"), Err("grant_path_shallow"));
        assert_eq!(g.check(r"D:\Profiles"), Err("grant_path_shallow"));
        assert_eq!(g.check(r"\\host\share\x\y"), Err("grant_path_shape"));
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma\worktrees\run-1\..\..\x"),
            Err("grant_path_shape")
        );
        assert_eq!(
            g.check(r"D:\Profiles\dev\.tamma\worktrees\run-1\.ssh"),
            Err("grant_secret_folder")
        );
    }

    #[test]
    fn a_root_that_covers_a_protected_folder_grants_nothing_there() {
        let g = GrantGuard::new([r"D:\Profiles"], [r"D:\Profiles\dev"]);
        assert_eq!(g.check(r"D:\Profiles\dev"), Err("grant_covers_protected"));
        assert!(g.check(r"D:\Profiles\other").is_ok());
        // An unusable allowed root refuses everything.
        let none = GrantGuard::new([r"relative\root"], []);
        assert_eq!(none.check(r"D:\a\b"), Err("grant_outside_allowed_root"));
    }
}
