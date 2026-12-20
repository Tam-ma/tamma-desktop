//! What `git ls-files` prints in a folder, read from the checkout's own index file, without
//! running git (a repository's config can make git run programs). The reader uses it to know
//! the names a `$(git ls-files | …)` substitution gives a command.
//!
//! The answer is only given when every name is certainly a regular file inside the folder,
//! spelled so that no program can read it as an option and the shell splits it into exactly
//! that word. Anything this module can't vouch for gives `None`, and the substitution stays a
//! value not known here.

use std::path::{Component, Path, PathBuf};

use super::InheritedEnv;

/// The largest index file read (a bigger one is not read at all).
const MAX_INDEX_BYTES: u64 = 32 << 20;
/// The largest config file read.
const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// The most names, and bytes of names, one listing gives: within what one decision reads of a
/// command (16 KiB of text, 2048 paths), so a longer listing is a value not known here (a
/// read not placed) rather than a command too big to read.
const MAX_NAMES: usize = 2048;
const MAX_LISTING_BYTES: usize = 16 * 1024;

/// The `GIT_…` environment variables that can't change which repository, index, work tree,
/// config or git programs a command uses, so none changes what `git ls-files` prints. Any
/// other one the agent's shell may inherit may name another repository, index, work tree,
/// config or set of git programs (`GIT_DIR`, `GIT_CONFIG_GLOBAL`, `GIT_CONFIG_KEY_0`,
/// `GIT_EXEC_PATH`, …), so the listing isn't known. The one list for both readers of it: the
/// tracked listing and the shell commit/push guard ([`git_env_set`]). The launcher sets
/// `GIT_PAGER` itself and passes no other `GIT_…` name through; a name here can come only from
/// tammad's own environment, such as a developer's terminal.
///
/// - Author and committer names and dates, `GIT_MERGE_AUTOEDIT`, `GIT_TERMINAL_PROMPT` and
///   `GIT_OPTIONAL_LOCKS` change what a commit says or whether git asks or locks, not where it
///   reads or writes.
/// - `GIT_PAGER`, `GIT_ASKPASS`, `GIT_SSH_COMMAND`, `GIT_SSH`, `GIT_EDITOR` and
///   `GIT_SEQUENCE_EDITOR` name programs git runs. They are here because the launcher never
///   passes one through from tammad's environment: it sets `GIT_PAGER` to `cat` itself, and
///   `GIT_ASKPASS` and `GIT_SSH_COMMAND` are names an account may not set either
///   (`launch_env::FORBIDDEN_EXACT`). `GIT_SSH`, `GIT_EDITOR` and `GIT_SEQUENCE_EDITOR` are not
///   forbidden: a person may set them on an account, and then the agent runs that program.
///   None of them chooses the repository, index, work tree or config a command reads.
///
/// Added by shepherd ruling, so a terminal with tracing or a company CA can still commit:
/// - `GIT_CURL_VERBOSE` only prints the HTTP exchange.
/// - `GIT_SSL_CAINFO` and `GIT_SSL_CAPATH` add certificates to trust when talking to the
///   remote a command already names; they choose no repository, index, config or program.
///   `GIT_SSL_NO_VERIFY` (turns the check off) and `GIT_SSL_CERT`/`GIT_SSL_KEY` (client
///   identity) are not here: they stay fail-closed.
/// - `GIT_LFS_SKIP_SMUDGE`, `GIT_LFS_SKIP_PUSH`, `GIT_LFS_PROGRESS` and `GIT_LFS_FORCE_PROGRESS`
///   are read by git-lfs, not git: they skip fetching or uploading large file content, or show
///   progress. git-lfs runs as a filter program, so any other `GIT_LFS_…` stays fail-closed.
/// - The trace families ([`GIT_ENV_HARMLESS_PREFIXES`]).
const GIT_ENV_HARMLESS: &[&str] = &[
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_PAGER",
    "GIT_TERMINAL_PROMPT",
    "GIT_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
    "GIT_MERGE_AUTOEDIT",
    "GIT_OPTIONAL_LOCKS",
    "GIT_TRACE",
    "GIT_TRACE2",
    "GIT_CURL_VERBOSE",
    "GIT_SSL_CAINFO",
    "GIT_SSL_CAPATH",
    "GIT_LFS_SKIP_SMUDGE",
    "GIT_LFS_SKIP_PUSH",
    "GIT_LFS_PROGRESS",
    "GIT_LFS_FORCE_PROGRESS",
];

/// Families of harmless names, matched by prefix (each ends in `_`, so `GIT_TRACEX_DIR` is not
/// one of them):
/// - `GIT_TRACE_…` and `GIT_TRACE2_…` say where git writes diagnostics and what goes into them.
///   They change no repository, index, work tree, config or program git uses.
const GIT_ENV_HARMLESS_PREFIXES: &[&str] = &["GIT_TRACE_", "GIT_TRACE2_"];

/// Whether a `GIT_…` variable not in [`GIT_ENV_HARMLESS`] is set in `env`, the environment the
/// agent's shell inherits.
pub(crate) fn git_env_set(env: &InheritedEnv) -> bool {
    // Names come upper-cased on Windows, where `git_dir` is `GIT_DIR`.
    env.any_name(|k| {
        let k = k.to_string_lossy();
        k.starts_with("GIT_")
            && !GIT_ENV_HARMLESS.contains(&k.as_ref())
            && !GIT_ENV_HARMLESS_PREFIXES
                .iter()
                .any(|p| k.len() > p.len() && k.starts_with(p))
    })
}

/// A regular file's mode in the index (git records only these two).
const MODE_FILE: u32 = 0o100_644;
const MODE_EXEC: u32 = 0o100_755;

/// The names `git ls-files` prints when run in `cwd`, in its order, when each is a plain,
/// tracked regular file under `cwd` that exists as one now. `env` is the environment the
/// agent's shell inherits: a `GIT_…` variable in it may change what git lists.
pub(crate) fn tracked_files(cwd: &Path, env: &InheritedEnv) -> Option<Vec<String>> {
    if git_env_set(env) {
        return None;
    }
    // A folder spelled with `.` or `..` (`cd lnk/..`) is where the shell is, which a link on
    // the way makes another folder than the spelling names.
    if !cwd.is_absolute()
        || cwd
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    let (root, gitdir) = discover(cwd)?;
    // A `commondir` there that can't be read as one (a link, too long) is not passed over.
    let commondir = gitdir.join("commondir");
    let common = match super::host_disk::symlink_metadata(&commondir)
        .ok()
        .map(|_| read_small(&commondir, 4096))
    {
        Some(None) => return None,
        Some(Some(c)) => {
            let c = Path::new(c.trim_end_matches(['\n', '\r']));
            if c.is_absolute() {
                c.to_path_buf()
            } else {
                gitdir.join(c)
            }
        }
        None => gitdir.clone(),
    };
    // The repository's config must be readable and set nothing that moves the work tree.
    config_ok(&read_small(&common.join("config"), MAX_CONFIG_BYTES)?).then_some(())?;
    let worktree_config = gitdir.join("config.worktree");
    if super::host_disk::symlink_metadata(&worktree_config).is_ok() {
        config_ok(&read_small(&worktree_config, MAX_CONFIG_BYTES)?).then_some(())?;
    }
    let index_path = gitdir.join("index");
    let meta = super::host_disk::symlink_metadata(&index_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_INDEX_BYTES {
        return None;
    }
    let index = super::host_disk::read(&index_path).ok()?;
    let entries = parse_index(&index)?;
    let prefix = relative_prefix(cwd, &root)?;
    let mut names: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for (path, mode) in entries {
        let Some(rel) = path.strip_prefix(prefix.as_str()) else {
            continue;
        };
        if !matches!(mode, MODE_FILE | MODE_EXEC) || !plain_name(rel) {
            return None;
        }
        // An unmerged path is listed once per stage: one name is enough to judge.
        if names.last().is_some_and(|n| n == rel) {
            continue;
        }
        if !regular_file_under(cwd, rel) {
            return None;
        }
        bytes += rel.len() + 1;
        if names.len() == MAX_NAMES || bytes > MAX_LISTING_BYTES {
            return None;
        }
        names.push(rel.to_owned());
    }
    (!names.is_empty()).then_some(names)
}

/// The work tree's top folder and its git folder, found as git finds them: the nearest folder
/// at or above `cwd` holding `.git`, a folder, or a file `gitdir: PATH` (a linked worktree).
fn discover(cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    for dir in cwd.ancestors() {
        let dot = dir.join(".git");
        let Ok(meta) = super::host_disk::symlink_metadata(&dot) else {
            continue;
        };
        if meta.is_dir() {
            return Some((dir.to_path_buf(), dot));
        }
        if !meta.is_file() {
            return None;
        }
        let text = read_small(&dot, 4096)?;
        let target = text
            .strip_prefix("gitdir: ")?
            .trim_end_matches(['\n', '\r']);
        let target = Path::new(target);
        let gitdir = if target.is_absolute() {
            target.to_path_buf()
        } else {
            dir.join(target)
        };
        return Some((dir.to_path_buf(), gitdir));
    }
    None
}

/// A whole file of at most `limit` bytes, as text.
fn read_small(path: &Path, limit: u64) -> Option<String> {
    let meta = super::host_disk::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    super::host_disk::read_to_string(path).ok()
}

/// Whether a git config file leaves the work tree where the `.git` entry is: no
/// `core.worktree`, not bare, no included file (which may set either), the usual object
/// format, and no line continued onto the next (which this reading doesn't follow).
fn config_ok(text: &str) -> bool {
    let mut section = String::new();
    // Git skips a byte order mark before the first line.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return false;
        }
        if let Some(rest) = line.strip_prefix('[') {
            section = rest
                .split(|c: char| c == ']' || c == '"' || c.is_whitespace())
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if section.starts_with("include") {
                return false;
            }
            // Git reads a key on the header's own line (`[core] worktree = /`): any text after
            // the header but a comment is not read here.
            let after = rest.split_once(']').map_or("", |(_, a)| a).trim();
            if !(after.is_empty() || after.starts_with(['#', ';'])) {
                return false;
            }
            continue;
        }
        let (key, value) = line.split_once('=').unwrap_or((line, "true"));
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"').to_ascii_lowercase();
        match (section.as_str(), key.as_str()) {
            ("core", "worktree") => return false,
            ("core", "bare") if !matches!(value.as_str(), "false" | "no" | "off" | "0") => {
                return false;
            }
            ("extensions", "objectformat") if value != "sha1" => return false,
            _ => {}
        }
    }
    true
}

/// The paths and modes of an index file, version 2 or 3, with no extension git requires to
/// read the entries (a split or sparse index): its entries are not all here.
fn parse_index(data: &[u8]) -> Option<Vec<(String, u32)>> {
    const HASH: usize = 20;
    let u32_at = |at: usize| -> Option<u32> {
        let b = data.get(at..at + 4)?;
        Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    if data.len() < 12 + HASH || data.get(..4)? != b"DIRC" {
        return None;
    }
    let version = u32_at(4)?;
    if !matches!(version, 2 | 3) {
        return None;
    }
    let count = usize::try_from(u32_at(8)?).ok()?;
    let end = data.len() - HASH;
    let mut entries = Vec::with_capacity(count.min(end / 62));
    let mut at = 12;
    for _ in 0..count {
        let mode = u32_at(at + 24)?;
        let flags = data.get(at + 60..at + 62)?;
        let flags = u16::from_be_bytes([flags[0], flags[1]]);
        let extended = flags & 0x4000 != 0;
        if extended && version < 3 {
            return None;
        }
        let head = if extended { 64 } else { 62 };
        let start = at + head;
        let len = usize::from(flags & 0x0fff);
        let name_end = start + data.get(start..end)?.iter().position(|&b| b == 0)?;
        if len < 0x0fff && name_end - start != len {
            return None;
        }
        let name = std::str::from_utf8(&data[start..name_end]).ok()?;
        entries.push((name.to_owned(), mode));
        // Each entry is padded with 1 to 8 NULs to a multiple of 8 bytes.
        at += (head + (name_end - start) + 8) & !7;
        if at > end {
            return None;
        }
    }
    // Extensions: an optional one starts with a capital letter; any other is required to read
    // the index (a split index's `link`, a sparse index's `sdir`) and is not read here.
    while at < end {
        let sig = data.get(at..at + 4)?;
        if !sig[0].is_ascii_uppercase() {
            return None;
        }
        let size = usize::try_from(u32_at(at + 4)?).ok()?;
        at = at.checked_add(8)?.checked_add(size)?;
    }
    (at == end).then_some(entries)
}

/// `cwd` below `root`, as the path prefix the index's names under it start with (`""` at the
/// top, else `a/b/`), when the top and every folder from it down to `cwd` is a real folder,
/// no link: `cd LINK` names a folder lexically that git reads where the link leads.
fn relative_prefix(cwd: &Path, root: &Path) -> Option<String> {
    let rel = cwd.strip_prefix(root).ok()?;
    let real_dir = |p: &Path| super::host_disk::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !real_dir(root) {
        return None;
    }
    let mut at = root.to_path_buf();
    let mut prefix = String::new();
    for c in rel.components() {
        let Component::Normal(part) = c else {
            return None;
        };
        at.push(part);
        if !real_dir(&at) {
            return None;
        }
        prefix.push_str(part.to_str()?);
        prefix.push('/');
    }
    Some(prefix)
}

/// A name the shell gives a program as exactly that word, which no program reads as an
/// option and which names a file below the folder: ASCII letters, digits and `._/+@,%:=-`
/// (no space, quote, glob, `$`, `\` or control character), not starting with `-` or `~`, and
/// every part a plain name (no `.`, `..` or empty part).
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '~'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/+@,%:=-".contains(&b))
        && name.split('/').all(|p| !matches!(p, "" | "." | ".."))
}

/// Whether `rel` below `dir` is a regular file now, reached through real folders only (no
/// link anywhere on the way).
fn regular_file_under(dir: &Path, rel: &str) -> bool {
    let mut at = dir.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let Ok(meta) = super::host_disk::symlink_metadata(&at) else {
            return false;
        };
        let ok = if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if !ok {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    /// Names added to the harmless list by shepherd ruling: each family by a few members.
    const HARMLESS_ADDED: &[&str] = &[
        "GIT_TRACE",
        "GIT_TRACE_PACKET",
        "GIT_TRACE_SETUP",
        "GIT_TRACE_PERFORMANCE",
        "GIT_TRACE_CURL",
        "GIT_TRACE_REDACT",
        "GIT_TRACE2",
        "GIT_TRACE2_EVENT",
        "GIT_TRACE2_PERF",
        "GIT_TRACE2_CONFIG_PARAMS",
        "GIT_CURL_VERBOSE",
        "GIT_SSL_CAINFO",
        "GIT_SSL_CAPATH",
        "GIT_LFS_SKIP_SMUDGE",
        "GIT_LFS_SKIP_PUSH",
        "GIT_LFS_PROGRESS",
        "GIT_LFS_FORCE_PROGRESS",
    ];

    /// Names that stay fail-closed: transport security and client identity, and near misses of
    /// the names and families above.
    const STILL_BLOCKS: &[&str] = &[
        "GIT_SSL_NO_VERIFY",
        "GIT_SSL_CERT",
        "GIT_SSL_KEY",
        "GIT_TRACEX_DIR",
        "GIT_TRACE2X",
        "GIT_TRACES",
        "GIT_CURL_VERBOSE_DIR",
        "GIT_SSL_CAINFO_DIR",
        "GIT_LFS",
        "GIT_LFSX_DIR",
        "GIT_LFS_X",
        "GIT_LFS_URL",
        "GIT_DIR",
    ];

    /// The guard and the listing read one list: each added name is harmless to it, each near
    /// miss is not.
    #[test]
    fn the_shared_list_takes_output_and_transport_names_only() {
        for name in HARMLESS_ADDED {
            assert!(
                !git_env_set(&InheritedEnv::from_vars([(*name, "1")])),
                "{name}"
            );
        }
        for name in STILL_BLOCKS {
            assert!(
                git_env_set(&InheritedEnv::from_vars([(*name, "1")])),
                "{name}"
            );
        }
    }

    use super::*;

    /// An index file of `entries` (name, mode, extended flag), version `version`, with the
    /// extensions given, and a zero checksum (not checked here).
    fn index(version: u32, entries: &[(&str, u32, bool)], extensions: &[&[u8]]) -> Vec<u8> {
        let mut d = b"DIRC".to_vec();
        d.extend(version.to_be_bytes());
        d.extend(u32::try_from(entries.len()).unwrap().to_be_bytes());
        for (name, mode, extended) in entries {
            let start = d.len();
            d.extend([0u8; 24]);
            d.extend(mode.to_be_bytes());
            d.extend([0u8; 12 + 20]);
            let len = u16::try_from(name.len().min(0xfff)).unwrap();
            let flags = len | if *extended { 0x4000 } else { 0 };
            d.extend(flags.to_be_bytes());
            if *extended {
                d.extend([0u8; 2]);
            }
            d.extend(name.as_bytes());
            let used = d.len() - start;
            d.extend(vec![0u8; (used + 8) / 8 * 8 - used]);
        }
        for e in extensions {
            d.extend(*e);
        }
        d.extend([0u8; 20]);
        d
    }

    fn ext(sig: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut e = sig.to_vec();
        e.extend(u32::try_from(body.len()).unwrap().to_be_bytes());
        e.extend(body);
        e
    }

    #[test]
    fn an_index_gives_its_names_and_modes() {
        let long = "d/".repeat(3000) + "x";
        let d = index(
            2,
            &[
                ("a.js", MODE_FILE, false),
                ("b/c.sh", MODE_EXEC, false),
                (&long, MODE_FILE, false),
            ],
            &[&ext(b"TREE", b"xyz")],
        );
        let got = parse_index(&d).unwrap();
        assert_eq!(
            got,
            vec![
                ("a.js".to_owned(), MODE_FILE),
                ("b/c.sh".to_owned(), MODE_EXEC),
                (long, MODE_FILE)
            ]
        );
        let d = index(3, &[("a.js", MODE_FILE, true)], &[]);
        assert_eq!(
            parse_index(&d).unwrap(),
            vec![("a.js".to_owned(), MODE_FILE)]
        );
    }

    /// What isn't certainly the whole list is not read.
    #[test]
    fn an_index_this_reading_cannot_vouch_for_is_none() {
        let one = [("a.js", MODE_FILE, false)];
        // Version 4 compresses names; an extended entry needs version 3.
        assert!(parse_index(&index(4, &one, &[])).is_none());
        assert!(parse_index(&index(2, &[("a.js", MODE_FILE, true)], &[])).is_none());
        // A split index's entries are in another file; a sparse index's folders are entries.
        assert!(parse_index(&index(2, &one, &[&ext(b"link", b"")])).is_none());
        assert!(parse_index(&index(2, &one, &[&ext(b"sdir", b"")])).is_none());
        // Truncated, a wrong length, a wrong signature, or an extension past the end.
        let d = index(2, &one, &[]);
        assert!(parse_index(&d[..d.len() - 25]).is_none());
        let mut bad = d.clone();
        // The first entry's name length (its flags' low byte, at 12 + 61).
        bad[73] = 9;
        assert!(parse_index(&bad).is_none());
        let mut bad = d.clone();
        bad[0] = b'X';
        assert!(parse_index(&bad).is_none());
        let mut long_ext = ext(b"TREE", b"");
        long_ext[7] = 200;
        assert!(parse_index(&index(2, &one, &[&long_ext])).is_none());
        // More entries counted than there are.
        let mut bad = d;
        bad[11] = 2;
        assert!(parse_index(&bad).is_none());
    }

    /// Each check on its own: the index must call every name a regular file, the work tree
    /// must hold one there now through real folders only, and a worktree config may not move
    /// the work tree either. Each case fails only the check it names.
    #[cfg(unix)]
    #[test]
    fn the_index_the_work_tree_and_the_worktree_config_each_must_agree() {
        let tmp = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(tmp.path()).unwrap();
        let outside = top.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("b.js"), "secret\n").unwrap();
        let repo = top.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
        std::fs::write(repo.join("a.js"), "a\n").unwrap();
        std::fs::write(repo.join("src/b.js"), "b\n").unwrap();
        let write_index = |a_mode: u32| {
            let entries = [("a.js", a_mode, false), ("src/b.js", MODE_FILE, false)];
            std::fs::write(repo.join(".git/index"), index(2, &entries, &[])).unwrap();
        };
        write_index(MODE_FILE);
        assert_eq!(
            tracked_files(&repo, &InheritedEnv::empty_known()),
            Some(vec!["a.js".to_owned(), "src/b.js".to_owned()])
        );
        // A `GIT_…` variable the agent's shell inherits may change what git lists; one of the
        // harmless ones does not.
        let inherited = |name: &str| InheritedEnv::from_vars([(name, "0")]);
        assert_eq!(tracked_files(&repo, &inherited("GIT_DIR")), None);
        assert!(tracked_files(&repo, &inherited("GIT_OPTIONAL_LOCKS")).is_some());
        // Output-only or transport-only names (a shepherd ruling) don't change the listing.
        for name in HARMLESS_ADDED {
            assert!(tracked_files(&repo, &inherited(name)).is_some(), "{name}");
        }
        // Their near misses, and the transport names left out, still do.
        for name in STILL_BLOCKS {
            assert_eq!(tracked_files(&repo, &inherited(name)), None, "{name}");
        }
        // Windows reads a name in any case: `git_dir` is `GIT_DIR` there.
        assert_eq!(
            tracked_files(&repo, &inherited("git_dir")).is_none(),
            cfg!(windows)
        );
        // Nothing known of the shell's environment: any `GIT_…` may be set.
        assert_eq!(tracked_files(&repo, &InheritedEnv::unknown()), None);
        // The index says link or submodule though the work tree holds a regular file.
        for mode in [0o120_000, 0o160_000] {
            write_index(mode);
            assert_eq!(
                tracked_files(&repo, &InheritedEnv::empty_known()),
                None,
                "{mode:o}"
            );
        }
        write_index(MODE_FILE);
        // A worktree config that moves the work tree.
        let wt_config = repo.join(".git/config.worktree");
        std::fs::write(&wt_config, "[core]\n\tworktree = /\n").unwrap();
        assert_eq!(tracked_files(&repo, &InheritedEnv::empty_known()), None);
        std::fs::write(&wt_config, "[core]\n\tsparseCheckout = false\n").unwrap();
        assert!(tracked_files(&repo, &InheritedEnv::empty_known()).is_some());
        std::fs::remove_file(&wt_config).unwrap();
        // The index says regular file, the work tree now holds a link to a file outside.
        std::fs::remove_file(repo.join("a.js")).unwrap();
        std::os::unix::fs::symlink(outside.join("b.js"), repo.join("a.js")).unwrap();
        assert_eq!(tracked_files(&repo, &InheritedEnv::empty_known()), None);
        std::fs::remove_file(repo.join("a.js")).unwrap();
        std::fs::write(repo.join("a.js"), "a\n").unwrap();
        assert!(tracked_files(&repo, &InheritedEnv::empty_known()).is_some());
        // A `commondir` this reading can't follow (a link, or too long) is not passed over.
        let commondir = repo.join(".git/commondir");
        std::os::unix::fs::symlink(outside.join("b.js"), &commondir).unwrap();
        assert_eq!(tracked_files(&repo, &InheritedEnv::empty_known()), None);
        std::fs::remove_file(&commondir).unwrap();
        std::fs::write(&commondir, ".".repeat(5000)).unwrap();
        assert_eq!(tracked_files(&repo, &InheritedEnv::empty_known()), None);
        std::fs::remove_file(&commondir).unwrap();
        assert!(tracked_files(&repo, &InheritedEnv::empty_known()).is_some());
        // A folder on the way to the command's folder, below the top, is a link.
        std::os::unix::fs::symlink(repo.join("src"), repo.join("src-link")).unwrap();
        assert_eq!(
            tracked_files(&repo.join("src-link"), &InheritedEnv::empty_known()),
            None
        );
        // A folder spelled with `..` (`cd lnk/..`): the shell's folder is where the link's
        // parent is, not where the spelling points.
        assert_eq!(
            tracked_files(&repo.join("src").join(".."), &InheritedEnv::empty_known()),
            None
        );
        assert_eq!(
            tracked_files(&repo.join("src/../src"), &InheritedEnv::empty_known()),
            None
        );
        // The top itself reached through a link.
        std::os::unix::fs::symlink(&repo, top.join("repo-link")).unwrap();
        assert_eq!(
            tracked_files(&top.join("repo-link"), &InheritedEnv::empty_known()),
            None
        );
        assert!(tracked_files(&repo.join("src"), &InheritedEnv::empty_known()).is_some());
        // A folder on the way is now a link to a folder outside.
        std::fs::remove_dir_all(repo.join("src")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("src")).unwrap();
        assert_eq!(tracked_files(&repo, &InheritedEnv::empty_known()), None);
        // The command's own folder is that link (`cd src`): git lists `b.js` there, which the
        // link leads outside to.
        assert_eq!(
            tracked_files(&repo.join("src"), &InheritedEnv::empty_known()),
            None
        );
    }

    #[test]
    fn a_config_that_moves_the_work_tree_is_refused() {
        assert!(config_ok(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tignorecase = true\n[remote \"origin\"]\n\turl = x\n"
        ));
        assert!(config_ok(
            "[extensions]\n\tworktreeConfig = true\n\tobjectformat = sha1\n"
        ));
        for c in [
            "[core]\n\tworktree = /\n",
            "[CORE]\n\tWorkTree=/x\n",
            "[core]\n\tbare\n",
            "[core]\n\tbare = true\n",
            "[include]\n\tpath = x\n",
            "[includeIf \"gitdir:/\"]\n\tpath = x\n",
            "[extensions]\n\tobjectformat = sha256\n",
            "[core]\n\tx = a \\\n",
            // A key on the header's own line, as git reads it.
            "[core] worktree = /etc\n",
            "[core]worktree=/etc\n",
            "[core] bare = true\n",
            "[extensions] objectFormat = sha256\n",
            "[include] path = x\n",
            // A byte order mark git skips before the first section.
            "\u{feff}[core]\n\tworktree = /etc\n",
            "\u{feff}[include]\n\tpath = x\n",
        ] {
            assert!(!config_ok(c), "{c:?}");
        }
    }

    #[test]
    fn a_plain_name_is_one_word_no_option_and_below_the_folder() {
        for n in ["a.js", "src/a-b.js", "a+b@c,d%e:f=g", "x/.env"] {
            assert!(plain_name(n), "{n}");
        }
        for n in [
            "",
            "-f",
            "--files0-from=x",
            "~x",
            "a b",
            "a*",
            "a?",
            "[a]",
            "{a,b}",
            "$x",
            "a\\b",
            "a'b",
            "a\"b",
            "a\tb",
            "a\nb",
            "é",
            "../a",
            "a/../b",
            "./a",
            "a//b",
            "a/",
            "a/.",
        ] {
            assert!(!plain_name(n), "{n:?}");
        }
    }

    /// The index is read in one pass: a 1 MiB index of names reads well inside the deadline.
    #[test]
    fn an_index_reads_in_linear_time() {
        let names: Vec<String> = (0..40_000).map(|i| format!("src/f{i}.js")).collect();
        let entries: Vec<(&str, u32, bool)> = names
            .iter()
            .map(|n| (n.as_str(), MODE_FILE, false))
            .collect();
        let d = index(2, &entries, &[]);
        assert!(d.len() >= 1 << 20, "{} bytes", d.len());
        let deadline = std::time::Duration::from_secs(5);
        let t0 = std::time::Instant::now();
        let got = parse_index(&d).unwrap();
        assert!(t0.elapsed() < deadline, "{:?}", t0.elapsed());
        assert_eq!(got.len(), 40_000);
    }
}
