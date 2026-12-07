//! A project's Tamma changes only its own project.
//!
//! Its own project is every repository the project tracks, and every worktree of those
//! repositories. A write aimed anywhere else (a file edit, a shell write, a git command run
//! against another folder, or an issue or pull request change in another GitHub repository)
//! is refused at every dial: the work goes to the other project's own thread instead. Copying
//! another repository in (`git clone`, or a fetch from a URL or folder) is refused too.
//! Reads stay open, like reading any website: a command that names a place outside the
//! project runs only when it is a known read.
//!
//! The refusal carries only the action key and [`ReasonCode::OutsideProject`], never a path.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tamma_decide::decision::{ActionEntry, DecisionReason, ReasonCode};

use crate::driver::ApprovalRequest;
use crate::env_access::{command_of, home, landing, paths_of, place_paths, READ_TOOLS};

/// A file write or delete outside the project.
pub const FS_WRITE: &str = "fs.write.outside";
/// A git command that changes a repository outside the project.
pub const GIT_WRITE: &str = "git.write.outside";
/// `git clone`: another repository copied in.
pub const GIT_CLONE: &str = "git.clone";
/// A fetch or pull from a URL or folder, or a new remote: another repository pulled in.
pub const GIT_FOREIGN: &str = "git.fetch.foreign";
/// An issue or pull request change in a GitHub repository the project does not track.
pub const TRACKER_WRITE: &str = "tracker.write.outside";

/// The repositories a project's Tamma may change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnScope {
    /// Every repository folder the project tracks.
    pub repos: Vec<PathBuf>,
}

/// Where `p` really lands: symlinks resolved part by part, as far as the path exists.
pub fn resolved(p: &Path) -> PathBuf {
    landing(p)
}

/// The refused decision entry for `action_key`.
pub fn refusal(action_key: &str) -> ActionEntry {
    ActionEntry::always_human(action_key, "Change another project")
        .with_refused(true, Some(DecisionReason::new(ReasonCode::OutsideProject)))
}

/// Git subcommands that only read.
const READ_GIT: &[&str] = &[
    "status",
    "log",
    "show",
    "diff",
    "blame",
    "annotate",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "cat-file",
    "describe",
    "shortlog",
    "show-ref",
    "for-each-ref",
    "merge-base",
    "name-rev",
    "whatchanged",
    "version",
    "help",
    "check-ignore",
    "check-attr",
    "count-objects",
    "var",
];

/// `owner/name` from a github.com remote URL (the first one when git lists several):
/// `https://[user@]github.com/o/r`, `[user@]github.com:o/r` (scp form) and
/// `ssh://[user@]github.com[:port]/o/r`, with the host in any case.
pub fn github_slug(origin: &str) -> Option<String> {
    let origin = origin.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (authority, path) = if let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("ssh://"))
        .or_else(|| origin.strip_prefix("git+ssh://"))
    {
        rest.split_once('/')?
    } else if !origin.contains("://") {
        // scp form: `[user@]host:owner/name`.
        origin.split_once(':')?
    } else {
        return None;
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let slug = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = slug.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty() => Some(slug.to_owned()),
        _ => None,
    }
}

/// The git common directory of a working tree (`<repo>/.git`, or the main repository's
/// `.git` for a linked worktree).
fn common_dir(repo: &Path) -> Option<PathBuf> {
    let dot = repo.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let gitdir = landing(&repo.join(text.trim().strip_prefix("gitdir:")?.trim()));
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(common) => Some(landing(&gitdir.join(common.trim()))),
        Err(_) => Some(gitdir),
    }
}

/// The `origin` URL in a git config file.
fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line.replace(' ', "") == "[remote\"origin\"]";
        } else if in_origin {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "url" {
                    return Some(value.trim().to_owned());
                }
            }
        }
    }
    None
}

impl OwnScope {
    /// The project's repository folders plus every worktree of them (canonical).
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for repo in &self.repos {
            let Ok(repo) = tamma_core::paths::canonicalize(repo) else {
                continue;
            };
            if let Some(common) = common_dir(&repo) {
                if common.file_name().is_some_and(|n| n == ".git") {
                    if let Some(main) = common.parent() {
                        out.push(main.to_path_buf());
                    }
                }
                for entry in std::fs::read_dir(common.join("worktrees"))
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if let Ok(gitdir) = std::fs::read_to_string(entry.path().join("gitdir")) {
                        if let Some(worktree) = Path::new(gitdir.trim()).parent() {
                            out.push(landing(worktree));
                        }
                    }
                }
            }
            out.push(repo);
        }
        out.sort();
        out.dedup();
        out
    }

    /// The GitHub `owner/name` of each tracked repository's `origin`.
    pub fn github_slugs(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .repos
            .iter()
            .filter_map(|repo| common_dir(&landing(repo)))
            .filter_map(|common| std::fs::read_to_string(common.join("config")).ok())
            .filter_map(|config| origin_url(&config))
            .filter_map(|url| github_slug(&url))
            .map(|s| s.to_ascii_lowercase())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The action key when this request writes outside the project (`None` = not refused).
    ///
    /// Fail-closed: a shell command is split into its simple commands, and each one's every
    /// location (its folder, every path, repository address or `owner/name` it names, and the
    /// git and `gh` settings that pick a repository) is placed. A command that names anything
    /// outside the project runs only when it is a known read. A request that cannot be placed
    /// (no folder, a variable for a path) counts as outside.
    pub fn outside_write(
        &self,
        root: Option<&Path>,
        req: &ApprovalRequest,
    ) -> Option<&'static str> {
        let (project, cwd) = place_paths(root, req);
        let base = cwd.or(project);
        let folders = self.folders();
        let slugs = self.github_slugs();
        let check = Check {
            folders: &folders,
            slugs: &slugs,
        };
        if let Some(command) = command_of(req) {
            // Windows: Git Bash drops an unquoted `\` that cmd, PowerShell and native
            // programs keep. Each reading is checked; a refusal in either stands.
            let literal = cfg!(windows)
                .then(|| tamma_core::win_path::literal_backslash_reading(&command))
                .flatten();
            for text in std::iter::once(command.as_str()).chain(literal.as_deref()) {
                // Two coarse layers first, then the per-command parser.
                if let Some(key) = indirect(text, 0) {
                    return Some(key);
                }
                if let Some(key) = check.raw_outside(base.as_deref(), text) {
                    return Some(key);
                }
                let mut sh = Shell {
                    dir: base.clone(),
                    ..Shell::default()
                };
                if let Some(key) = check.script(&mut sh, text, 0) {
                    return Some(key);
                }
            }
            return None;
        }
        if is_read_tool(&req.tool_name) {
            return None;
        }
        paths_of(req)
            .iter()
            .any(|raw| check.outside(&Loc::Path(place(base.as_deref(), raw))))
            .then_some(FS_WRITE)
    }
}

/// Programs that only run what follows them.
const PLAIN_WRAPPERS: &[&str] = &[
    "command",
    "nohup",
    "time",
    "nice",
    "timeout",
    "stdbuf",
    "ionice",
    "caffeinate",
    "builtin",
    "sudo",
    "doas",
];

/// Shell words that come before a command (`{ source a.sh; }`, `if true; then sh x; fi`).
const SHELL_KEYWORDS: &[&str] = &[
    "{", "!", "if", "then", "else", "elif", "do", "while", "until",
];

/// Layer 1: indirection the project's Tamma never needs, refused wherever it points, since
/// what it runs cannot be read from the command: `source` and `.`, `eval`, `exec`, `env`
/// with options, `xargs`, a shell reading stdin or a file, `git -c`/`--config-env`/
/// `--exec-path`, `printf -v`, `CDPATH`, and interpreter one-liners. A shell's `-c` script
/// is looked into instead.
fn indirect(text: &str, depth: usize) -> Option<&'static str> {
    if depth > MAX_DEPTH || text.contains("CDPATH") {
        return Some(FS_WRITE);
    }
    for inner in substitutions(text) {
        if let Some(key) = indirect(&inner, depth + 1) {
            return Some(key);
        }
    }
    for segment in segments(text) {
        let words = shlex::split(&segment)
            .unwrap_or_else(|| segment.split_whitespace().map(str::to_owned).collect());
        let mut i = 0;
        let program = loop {
            while words
                .get(i)
                .is_some_and(|w| assignment(w).is_some() || SHELL_KEYWORDS.contains(&w.as_str()))
            {
                i += 1;
            }
            let Some(first) = words.get(i) else {
                break None;
            };
            let name = Path::new(first)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(first);
            let wrapper = name == "env" || PLAIN_WRAPPERS.contains(&name);
            if !wrapper {
                break Some(name.to_owned());
            }
            i += 1;
            while let Some(w) = words.get(i) {
                if name == "env" && w.starts_with('-') {
                    return Some(FS_WRITE);
                }
                if w.starts_with('-') || w.parse::<f64>().is_ok() {
                    i += 1;
                } else {
                    break;
                }
            }
        };
        let Some(program) = program else {
            continue;
        };
        let rest = &words[i + 1..];
        match program.as_str() {
            "source" | "." | "eval" | "exec" | "xargs" => return Some(FS_WRITE),
            "printf" if rest.iter().any(|w| w.starts_with("-v")) => return Some(FS_WRITE),
            "git" => {
                let before = git_sub_at(rest).unwrap_or(rest.len());
                if rest[..before].iter().any(|a| {
                    a == "-c" || a.starts_with("--config-env") || a.starts_with("--exec-path")
                }) {
                    return Some(GIT_WRITE);
                }
            }
            p if SHELLS.contains(&p) => {
                let flags = || {
                    rest.iter()
                        .filter(|w| w.starts_with('-') && !w.starts_with("--"))
                };
                let script = rest
                    .iter()
                    .position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
                    .and_then(|n| rest.get(n + 1));
                match script {
                    Some(script) if !flags().any(|w| w.contains('s')) => {
                        if let Some(key) = indirect(script, depth + 1) {
                            return Some(key);
                        }
                    }
                    // Stdin, a here-string or a script file: what runs is not on the line.
                    _ => return Some(FS_WRITE),
                }
            }
            p if is_interpreter(p) && inline_code(p, rest) => return Some(FS_WRITE),
            _ => {}
        }
    }
    None
}

fn is_interpreter(program: &str) -> bool {
    program.starts_with("python") || ["node", "nodejs", "ruby", "perl", "deno"].contains(&program)
}

/// `-c`, `-e`, `--eval` and the like: code given on the command line.
fn inline_code(program: &str, rest: &[String]) -> bool {
    (program == "deno" && rest.first().is_some_and(|w| w == "eval"))
        || rest.iter().any(|w| {
            matches!(w.as_str(), "--eval" | "--print" | "--command")
                || (w.starts_with('-')
                    && !w.starts_with("--")
                    && w[1..].chars().any(|c| {
                        matches!(c, 'c' | 'e' | 'E') || (c == 'p' && program.starts_with("node"))
                    }))
        })
}

/// Pieces of the raw text that may name a place: cut at blanks, quotes, `=`, redirections,
/// parentheses, separators and backticks, then at `:` unless the piece is an address.
fn fragments(text: &str) -> Vec<&str> {
    text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\'' | '"' | '`' | '=' | '<' | '>' | '(' | ')' | ';' | '|' | '&'
            )
    })
    .flat_map(|piece| {
        if piece.contains("://") || piece.starts_with("git@") {
            vec![piece]
        } else {
            // Windows: the colon of a drive (`C:\x`, `C:/x`, `C:x`) does not split a path, and a
            // drive path inside a word (`url.C:/a/.insteadOf`) is a piece of its own too.
            if cfg!(windows) {
                let mut out = split_colons_keeping_drives(piece);
                out.extend(drive_paths(piece));
                out
            } else {
                piece.split(':').collect()
            }
        }
    })
    .filter(|f| !f.is_empty())
    .collect()
}

/// Split at colons while preserving drive paths. A leading drive-relative path stays whole
/// because another colon may belong to its stream name.
fn split_colons_keeping_drives(piece: &str) -> Vec<&str> {
    if is_drive_path(piece) && !matches!(piece.as_bytes()[2], b'\\' | b'/') {
        return vec![piece];
    }
    let b = piece.as_bytes();
    let drive_colon = |p: usize| {
        p >= 1
            && b[p - 1].is_ascii_alphabetic()
            && (p == 1 || !b[p - 2].is_ascii_alphanumeric())
            && matches!(b.get(p + 1), Some(b'\\' | b'/'))
    };
    let mut out = Vec::new();
    let mut start = 0;
    for (p, _) in piece.match_indices(':') {
        if !drive_colon(p) {
            out.push(&piece[start..p]);
            start = p + 1;
        }
    }
    out.push(&piece[start..]);
    out
}

/// Every `X:\…` or `X:/…` inside `piece` (a drive letter, a colon and a separator), up to
/// the next colon that starts another one.
fn drive_paths(piece: &str) -> Vec<&str> {
    let b = piece.as_bytes();
    let starts: Vec<usize> = (0..b.len().saturating_sub(2))
        .filter(|&i| {
            b[i].is_ascii_alphabetic()
                && b[i + 1] == b':'
                && matches!(b[i + 2], b'\\' | b'/')
                && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
        })
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(n, &at)| {
            let end = starts
                .get(n + 1)
                .map_or(b.len(), |&next| next.saturating_sub(1).max(at));
            &piece[at..end]
        })
        .collect()
}

/// A word that spells a Windows path: a backslash or a drive prefix. Only on Windows.
fn windows_path_word(w: &str) -> bool {
    cfg!(windows) && (w.contains('\\') || is_drive_path(w))
}

fn is_drive_path(w: &str) -> bool {
    let b = w.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn slug_like(f: &str) -> bool {
    let mut parts = f.split('/');
    let ok = |p: Option<&str>| {
        p.is_some_and(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    };
    ok(parts.next()) && ok(parts.next()) && parts.next().is_none()
}

impl Check<'_> {
    /// Layer 2: a scan of the raw text. When any piece names a place outside the project
    /// (an absolute, home or `..` path, a repository address, or a `gh` repository), the
    /// whole command must be a strict read.
    fn raw_outside(&self, base: Option<&Path>, text: &str) -> Option<&'static str> {
        let gh = text.contains("GH_REPO")
            || segments(text).iter().any(|s| {
                s.split_whitespace()
                    .find(|w| assignment(w).is_none())
                    .is_some_and(|w| w == "gh")
            });
        let frags = fragments(text);
        let touches = frags.iter().any(|f| self.fragment_outside(base, f))
            || (gh
                && (0..frags.len()).any(|n| {
                    gh_repo_at(&frags, n).is_some_and(|r| self.outside(&Loc::Repo(Some(r))))
                }))
            || redirect_targets(text).into_iter().any(|t| {
                // A variable or a relative path through a symlink can land anywhere.
                t.contains('$') || t.contains('`') || self.outside(&Loc::Path(place(base, t)))
            });
        if touches {
            strict_read(text)
        } else {
            None
        }
    }

    fn fragment_outside(&self, base: Option<&Path>, f: &str) -> bool {
        if f.contains("://") || f.starts_with("git@") {
            return self.outside(&Loc::Repo(url_repo(f)));
        }
        let home_rest = f
            .strip_prefix("$HOME")
            .or_else(|| f.strip_prefix("${HOME}"));
        if let Some(rest) = home_rest {
            let Some(home) = home() else {
                return true;
            };
            let p = format!("{}{rest}", home.display());
            return self.outside(&Loc::Path(place(None, &p)));
        }
        let dotted = f.contains('/') && f.split('/').any(|s| s == "..");
        if f.starts_with(['/', '~']) || f.starts_with("..") || dotted {
            return self.outside(&Loc::Path(place(base, f)));
        }
        // Windows: `C:\x`, `\\host\share`, `\x`, and `..` between backslashes.
        if windows_path_word(f)
            && (f.starts_with('\\') || is_drive_path(f) || f.split(['\\', '/']).any(|s| s == ".."))
        {
            return self.outside(&Loc::Path(place(base, f)));
        }
        false
    }
}

/// The repository fragment `n` names for `gh`: the value of `-R`/`--repo`/`GH_REPO`, the
/// target of `gh repo <verb>`, or a `repos/<owner>/<name>` endpoint. Other `owner/name`
/// shapes (`--head t3/my-branch`) are not repositories.
fn gh_repo_at(frags: &[&str], n: usize) -> Option<String> {
    let f = frags[n];
    let back = |k: usize| n.checked_sub(k).map(|i| frags[i]);
    if let Some(r) = f.strip_prefix("-R").filter(|r| slug_like(r)) {
        return Some(r.to_ascii_lowercase());
    }
    let valued = matches!(back(1), Some("-R" | "--repo" | "GH_REPO"));
    let repo_verb = back(2) == Some("repo") && back(1).is_some_and(|v| !v.starts_with('-'));
    if (valued || repo_verb) && slug_like(f) {
        return Some(f.to_ascii_lowercase());
    }
    api_repo(f)
}

/// The words right after each `>` in the raw text (`>&2` and the like skipped).
fn redirect_targets(text: &str) -> Vec<&str> {
    text.match_indices('>')
        .filter_map(|(i, _)| {
            let rest = text[i + 1..].trim_start_matches(['>', '|']);
            if rest.starts_with('&') {
                return None;
            }
            let rest = rest.trim_start();
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | ')'))
                .unwrap_or(rest.len());
            let t = rest[..end].trim_matches(['"', '\'']);
            (!t.is_empty()).then_some(t)
        })
        .collect()
}

/// `None` when every simple command only reads: a read program named bare or from a system
/// folder, no redirection into anything, no command substitution and no `--output`.
/// Otherwise the key to refuse with.
fn strict_read(text: &str) -> Option<&'static str> {
    for inner in substitutions(text) {
        if let Some(key) = strict_read(&inner) {
            return Some(key);
        }
    }
    let mut key = None;
    let mut failed = text.contains('>')
        || text.contains("$(")
        || text.contains('`')
        || text.contains("--output");
    for segment in segments(text) {
        let words = shlex::split(&segment)
            .unwrap_or_else(|| segment.split_whitespace().map(str::to_owned).collect());
        let mut i = 0;
        let first = loop {
            while let Some((k, _)) = words.get(i).and_then(|w| assignment(w)) {
                if !GIT_PATH_ENV.contains(&k.as_str()) && !PLAIN_ENV.contains(&k.as_str()) {
                    failed = true;
                }
                i += 1;
            }
            let Some(first) = words.get(i) else {
                break None;
            };
            let name = Path::new(first).file_name().and_then(|n| n.to_str());
            if !name.is_some_and(|n| n == "env" || PLAIN_WRAPPERS.contains(&n)) {
                break Some(first);
            }
            i += 1;
            while words
                .get(i)
                .is_some_and(|w| w.starts_with('-') || w.parse::<f64>().is_ok())
            {
                i += 1;
            }
        };
        let Some(first) = first else {
            continue;
        };
        let name = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first);
        let rest = &words[i + 1..];
        // Moving around and setting variables read nothing and change nothing by themselves.
        if matches!(name, "cd" | "pushd") {
            continue;
        }
        if matches!(
            name,
            "export" | "declare" | "typeset" | "readonly" | "local" | "unset"
        ) {
            failed |= rest.iter().any(|w| {
                assignment(w).is_some_and(|(k, _)| {
                    !GIT_PATH_ENV.contains(&k.as_str()) && !PLAIN_ENV.contains(&k.as_str())
                })
            });
            continue;
        }
        if SHELLS.contains(&name) {
            // Layer 1 let only a `-c` script through: it must be a strict read itself.
            let script = rest
                .iter()
                .position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
                .and_then(|n| rest.get(n + 1));
            match script.map(|s| strict_read(s)) {
                Some(None) => continue,
                Some(Some(k)) => return Some(k),
                None => return Some(FS_WRITE),
            }
        }
        let this = action_key(name, rest);
        key.get_or_insert(this);
        let bare = !first.contains('/') || SYSTEM_PROGRAMS.iter().any(|s| first.starts_with(s));
        if !bare || !reads(name, rest) {
            return Some(this);
        }
    }
    failed.then(|| key.unwrap_or(FS_WRITE))
}

/// Deepest nesting of `sh -c`, `eval` and `$(…)` looked into; deeper is refused.
const MAX_DEPTH: usize = 8;

/// Programs that only read. `find` and `rg` have exceptions in [`reads`].
const READ_PROGRAMS: &[&str] = &[
    "cat", "ls", "head", "tail", "rg", "grep", "egrep", "fgrep", "find", "wc", "stat", "file",
    "tree", "pwd", "echo", "printf", "true", "test", "[", "basename", "dirname", "realpath",
    "readlink",
];

/// `find` options that change files or run commands.
const FIND_ACTIONS: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// Programs that run the rest of their words as a command.
const WRAPPERS: &[&str] = &[
    "env",
    "command",
    "exec",
    "nohup",
    "time",
    "sudo",
    "doas",
    "nice",
    "timeout",
    "stdbuf",
    "ionice",
    "caffeinate",
    "builtin",
];

/// Shells whose `-c` script is checked like the command itself.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// Variables that name a git repository or index.
const GIT_PATH_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// Variables that cannot make a read run something else.
const PLAIN_ENV: &[&str] = &[
    "GH_REPO", "LANG", "LC_ALL", "TZ", "NO_COLOR", "TERM", "COLUMNS", "CI",
];

/// Options whose next word is a folder or repository.
const PATH_FLAGS: &[&str] = &["-C", "--git-dir", "--work-tree"];

/// Options whose next word is a file the command writes.
const OUTPUT_FLAGS: &[&str] = &["--output", "--output-file"];

/// Redirections whose next word is a file the command writes.
const REDIRECTS: &[&str] = &[">", ">>", ">|", "&>", "&>>", "1>", "2>", "1>>", "2>>"];

/// `gh` options that take a value.
const GH_VALUE_FLAGS: &[&str] = &[
    "-R",
    "--repo",
    "-X",
    "--method",
    "-f",
    "-F",
    "--field",
    "--raw-field",
    "-H",
    "--header",
    "--input",
    "--jq",
    "-q",
    "--template",
    "-t",
    "--title",
    "-b",
    "--body",
    "--body-file",
    "--hostname",
    "--cache",
    "-l",
    "--label",
    "-a",
    "--assignee",
    "-B",
    "--base",
    "--head",
    "-m",
    "--milestone",
    "-p",
    "--project",
    "-r",
    "--reviewer",
    "--json",
    "-L",
    "--limit",
    "-s",
    "--state",
    "-S",
    "--search",
    "-A",
    "--author",
];

/// Program folders that are never another project.
const SYSTEM_PROGRAMS: &[&str] = &[
    "/usr/",
    "/bin/",
    "/sbin/",
    "/opt/homebrew/",
    "/opt/local/",
    "/nix/",
    "/System/",
    "/Library/",
];

/// One place a command names.
#[derive(Debug)]
enum Loc {
    /// A file or folder (`None`: it cannot be placed).
    Path(Option<PathBuf>),
    /// A repository (`None`: not a GitHub `owner/name`).
    Repo(Option<String>),
}

#[derive(Debug, Default)]
struct Locs {
    /// Every place the command names.
    all: Vec<Loc>,
    /// Places it writes whatever the command is (redirections, `--output`).
    writes: Vec<Loc>,
}

/// What one command carries to the next.
#[derive(Debug, Clone, Default)]
struct Shell {
    /// The working folder (`None`: it cannot be placed).
    dir: Option<PathBuf>,
    /// Variables set or exported earlier.
    env: Vec<(String, String)>,
    /// A variable was set that can make a read run something else (a pager, an editor).
    tainted: bool,
}

impl Shell {
    fn set(&mut self, vars: impl IntoIterator<Item = (String, String)>) {
        for (k, v) in vars {
            if !GIT_PATH_ENV.contains(&k.as_str()) && !PLAIN_ENV.contains(&k.as_str()) {
                self.tainted = true;
            }
            self.env.retain(|(name, _)| *name != k);
            self.env.push((k, v));
        }
    }
}

struct Check<'a> {
    folders: &'a [PathBuf],
    slugs: &'a [String],
}

impl Check<'_> {
    fn outside(&self, loc: &Loc) -> bool {
        match loc {
            Loc::Path(Some(p)) => !owns(self.folders, p) && !is_sink(p),
            Loc::Path(None) | Loc::Repo(None) => true,
            Loc::Repo(Some(slug)) => !self.slugs.contains(slug),
        }
    }

    /// A whole script: every command substitution, then every simple command in order.
    fn script(&self, sh: &mut Shell, text: &str, depth: usize) -> Option<&'static str> {
        if depth > MAX_DEPTH {
            return Some(FS_WRITE);
        }
        for inner in substitutions(text) {
            let mut nested = sh.clone();
            if let Some(key) = self.script(&mut nested, &inner, depth + 1) {
                return Some(key);
            }
        }
        for segment in segments(text) {
            let words = shlex::split(&segment)
                .unwrap_or_else(|| segment.split_whitespace().map(str::to_owned).collect());
            if let Some(key) = self.command(sh, &words, depth) {
                return Some(key);
            }
        }
        None
    }

    /// One simple command. `cd` and variables carry forward to the commands after it.
    fn command(&self, sh: &mut Shell, words: &[String], depth: usize) -> Option<&'static str> {
        if depth > MAX_DEPTH {
            return Some(FS_WRITE);
        }
        let mut local = Vec::new();
        let mut i = 0;
        while let Some(pair) = words.get(i).and_then(|w| assignment(w)) {
            local.push(pair);
            i += 1;
        }
        let Some(first) = words.get(i) else {
            // Bare assignments: treated as exported for what follows.
            sh.set(local);
            return None;
        };
        let program = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(first)
            .to_owned();
        let rest = &words[i + 1..];
        match program.as_str() {
            "export" | "declare" | "typeset" | "readonly" | "local" => {
                sh.set(
                    local
                        .into_iter()
                        .chain(rest.iter().filter_map(|w| assignment(w))),
                );
                return None;
            }
            "unset" => return None,
            "cd" | "pushd" => {
                let target = rest.iter().find(|a| !a.starts_with('-') || *a == "-");
                sh.dir = match target.map(String::as_str) {
                    None => home().map(|h| landing(&h)),
                    Some("-") => None,
                    Some(to) => place(sh.dir.as_deref(), to),
                };
                return None;
            }
            "popd" => {
                sh.dir = None;
                return None;
            }
            "eval" => {
                let mut nested = sh.clone();
                nested.set(local);
                return self.script(&mut nested, &rest.join(" "), depth + 1);
            }
            _ => {}
        }
        if WRAPPERS.contains(&program.as_str()) {
            let skip = rest
                .iter()
                .take_while(|w| w.starts_with('-') || w.parse::<f64>().is_ok())
                .count();
            let inner: Vec<String> = words[..i].iter().chain(&rest[skip..]).cloned().collect();
            return self.command(sh, &inner, depth + 1);
        }
        if SHELLS.contains(&program.as_str()) {
            let flag = rest
                .iter()
                .position(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'));
            if let Some(script) = flag.and_then(|n| rest.get(n + 1)) {
                let mut nested = sh.clone();
                nested.set(local);
                return self.script(&mut nested, script, depth + 1);
            }
        }
        let mut env = sh.env.clone();
        env.retain(|(k, _)| !local.iter().any(|(l, _)| l == k));
        let tainted = sh.tainted
            || local.iter().any(|(k, _)| {
                !GIT_PATH_ENV.contains(&k.as_str()) && !PLAIN_ENV.contains(&k.as_str())
            });
        env.extend(local);
        let argv = &words[i..];
        let locs = locations(sh.dir.as_deref(), &env, &program, argv);
        let key = action_key(&program, rest);
        if key == GIT_CLONE {
            return Some(GIT_CLONE);
        }
        if locs.writes.iter().any(|l| self.outside(l)) {
            return Some(key);
        }
        let read = !tainted && reads(&program, rest);
        (!read && locs.all.iter().any(|l| self.outside(l))).then_some(key)
    }
}

/// `NAME=value`.
fn assignment(word: &str) -> Option<(String, String)> {
    let (k, v) = word.split_once('=')?;
    is_env_name(k).then(|| (k.to_owned(), v.to_owned()))
}

/// The scripts inside `$(…)` and backticks (quoted or not).
fn substitutions(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
            let start = i + 2;
            let mut depth = 1;
            let mut j = start;
            while j < chars.len() && depth > 0 {
                match chars[j] {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                j += 1;
            }
            let end = if depth == 0 { j - 1 } else { j };
            out.push(chars[start..end].iter().collect());
            i = start;
        } else if chars[i] == '`' {
            let start = i + 1;
            let end = chars[start..]
                .iter()
                .position(|c| *c == '`')
                .map_or(chars.len(), |n| start + n);
            out.push(chars[start..end].iter().collect());
            i = end + 1;
        } else {
            i += 1;
        }
    }
    out
}

/// Simple commands: split at unquoted `;`, `&`, `|`, newlines and parentheses (so `&&`,
/// `||`, subshells and `$(` all split). `>&` and `&>` stay redirections.
fn segments(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut single, mut double, mut escaped) = (false, false, false);
    for (i, &c) in chars.iter().enumerate() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        let quoted = single || double;
        let split = match c {
            '\\' if !single => {
                escaped = true;
                false
            }
            '\'' if !double => {
                single = !single;
                false
            }
            '"' if !single => {
                double = !double;
                false
            }
            ';' | '|' | '\n' | '(' | ')' => !quoted,
            '&' => {
                let prev = i.checked_sub(1).map(|j| chars[j]);
                let next = chars.get(i + 1).copied();
                !quoted && !matches!(prev, Some('>' | '<')) && next != Some('>')
            }
            _ => false,
        };
        if split {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out.retain(|s| !s.trim().is_empty());
    out
}

/// Every place one command names.
fn locations(dir: Option<&Path>, env: &[(String, String)], program: &str, argv: &[String]) -> Locs {
    let mut l = Locs::default();
    l.all.push(Loc::Path(dir.map(Path::to_path_buf)));
    for (k, v) in env {
        if GIT_PATH_ENV.contains(&k.as_str()) {
            l.all.push(Loc::Path(place(dir, v)));
        } else if k == "GH_REPO" {
            l.all.push(Loc::Repo(repo_of(v)));
        }
    }
    if matches!(program, "xargs" | "parallel") {
        // Its paths come from its input.
        l.all.push(Loc::Path(None));
    }
    let gitish = matches!(program, "git" | "gh");
    let mut prev: Option<&str> = None;
    for (n, w) in argv.iter().enumerate() {
        if n == 0 {
            if (w.contains('/') || windows_path_word(w))
                && !SYSTEM_PROGRAMS.iter().any(|s| w.starts_with(s))
            {
                l.all.push(Loc::Path(place(dir, w)));
            }
            prev = Some(w);
            continue;
        }
        match prev {
            Some(p) if PATH_FLAGS.contains(&p) => l.all.push(Loc::Path(place(dir, w))),
            Some(p) if REDIRECTS.contains(&p) || OUTPUT_FLAGS.contains(&p) => {
                l.writes.push(Loc::Path(place(dir, w)));
            }
            Some("<") => l.all.push(Loc::Path(place(dir, w))),
            Some("-R" | "--repo") if program == "gh" => l.all.push(Loc::Repo(repo_of(w))),
            _ => {}
        }
        prev = Some(w);
        if let Some(target) = attached_redirect(w) {
            l.writes.push(Loc::Path(place(dir, target)));
            continue;
        }
        if let Some(v) = w.strip_prefix("--output=") {
            l.writes.push(Loc::Path(place(dir, v)));
        }
        if program == "gh" {
            let attached = w
                .strip_prefix("--repo=")
                .or_else(|| w.strip_prefix("-R").filter(|r| !r.is_empty()));
            if let Some(r) = attached {
                l.all.push(Loc::Repo(repo_of(r)));
            }
        }
        word(dir, w, gitish, &mut l.all);
        if let Some((_, v)) = w.split_once('=') {
            word(dir, v, gitish, &mut l.all);
        }
    }
    if program == "gh" {
        let words = gh_words(&argv[1..]);
        match words.as_slice() {
            ["api", endpoint, ..] => l.all.push(Loc::Repo(api_repo(endpoint))),
            ["repo", _, target, ..] => l.all.push(Loc::Repo(repo_of(target))),
            _ => {}
        }
    }
    l
}

/// The place one word names, if any.
fn word(dir: Option<&Path>, w: &str, gitish: bool, out: &mut Vec<Loc>) {
    if w.starts_with('-') {
        // A flag; its `=value` is looked at on its own.
        return;
    }
    if let Some(loc) = address(w, gitish) {
        out.push(loc);
    } else if w.contains('$') || w.contains('`') {
        out.push(Loc::Path(None));
    } else if w.contains('/') || w.starts_with('~') || w == ".." || windows_path_word(w) {
        out.push(Loc::Path(place(dir, w)));
    }
}

/// A repository or file address: any URL or `user@host:path` for git and `gh`, and GitHub
/// URLs for every program.
fn address(w: &str, gitish: bool) -> Option<Loc> {
    if w.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = w.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("file://") {
        return Some(Loc::Path(place(None, &w[w.len() - rest.len()..])));
    }
    let scp = w.split_once(':').is_some_and(|(h, p)| {
        h.contains('@') && !h.contains('/') && !p.is_empty() && !p.starts_with("//")
    });
    if !(lower.contains("://") || (gitish && scp)) {
        return None;
    }
    let slug = url_repo(w);
    (slug.is_some() || gitish).then_some(Loc::Repo(slug))
}

/// The GitHub `owner/name` a URL points into (any page of it, or its API).
fn url_repo(url: &str) -> Option<String> {
    let (authority, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/').unwrap_or((rest, "")),
        None => url.split_once(':')?,
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host
        .split_once(':')
        .map_or(host, |(h, _)| h)
        .to_ascii_lowercase();
    let mut parts = path.split(['/', '?', '#']).filter(|s| !s.is_empty());
    let (owner, name) = match host.as_str() {
        "github.com" | "www.github.com" => (parts.next()?, parts.next()?),
        "api.github.com" => {
            if parts.next()? != "repos" {
                return None;
            }
            (parts.next()?, parts.next()?)
        }
        _ => return None,
    };
    let name = name.strip_suffix(".git").unwrap_or(name);
    Some(format!("{owner}/{name}").to_ascii_lowercase())
}

/// A `gh` repository: `[HOST/]OWNER/REPO` or a URL.
fn repo_of(value: &str) -> Option<String> {
    if value.contains("://") || value.contains('@') {
        return url_repo(value);
    }
    let parts: Vec<&str> = value.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        [owner, name] => Some(format!("{owner}/{name}").to_ascii_lowercase()),
        [host, owner, name] if host.eq_ignore_ascii_case("github.com") => {
            Some(format!("{owner}/{name}").to_ascii_lowercase())
        }
        _ => None,
    }
}

/// The repository a `gh api` endpoint is about (`None`: not one repository).
fn api_repo(endpoint: &str) -> Option<String> {
    if endpoint.contains("://") {
        return url_repo(endpoint);
    }
    let mut parts = endpoint
        .trim_start_matches('/')
        .split(['/', '?', '#'])
        .filter(|s| !s.is_empty());
    if parts.next()? != "repos" {
        return None;
    }
    let (owner, name) = (parts.next()?, parts.next()?);
    Some(format!("{owner}/{name}").to_ascii_lowercase())
}

/// `>file`, `2>>file`, `&>file` written as one word (not `>&2`).
fn attached_redirect(w: &str) -> Option<&str> {
    let rest = w.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
    let rest = rest.strip_prefix(">>").or_else(|| rest.strip_prefix('>'))?;
    let rest = rest.strip_prefix('|').unwrap_or(rest);
    (!rest.is_empty() && !rest.starts_with('&')).then_some(rest)
}

/// `gh`'s positional words (option values skipped).
fn gh_words(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if GH_VALUE_FLAGS.contains(&a.as_str()) {
            i += 1;
        } else if !a.starts_with('-') {
            out.push(a.as_str());
        }
        i += 1;
    }
    out
}

/// Where git's subcommand is (global options and their values skipped).
fn git_sub_at(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        match a.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => i += 1,
            _ if a.starts_with('-') => {}
            _ => return Some(i),
        }
        i += 1;
    }
    None
}

/// git's subcommand.
fn git_sub(args: &[String]) -> Option<&str> {
    git_sub_at(args).map(|i| args[i].as_str())
}

/// The key a refusal of this command carries.
fn action_key(program: &str, rest: &[String]) -> &'static str {
    match program {
        "git" => match git_sub(rest) {
            Some("clone") => GIT_CLONE,
            Some("fetch" | "pull" | "remote" | "submodule" | "subtree" | "config") => GIT_FOREIGN,
            _ => GIT_WRITE,
        },
        "gh" => match gh_words(rest).as_slice() {
            ["repo", "clone", ..] => GIT_CLONE,
            _ => TRACKER_WRITE,
        },
        _ => FS_WRITE,
    }
}

/// True when the command only reads.
fn reads(program: &str, rest: &[String]) -> bool {
    match program {
        "git" => {
            let Some(at) = git_sub_at(rest) else {
                return false;
            };
            // Settings on the command line can run programs (`-c core.pager=…`).
            let configured = rest[..at].iter().any(|a| {
                a == "-c" || a.starts_with("--config-env") || a.starts_with("--exec-path")
            });
            !configured && READ_GIT.contains(&rest[at].as_str())
        }
        "gh" => match gh_words(rest).as_slice() {
            ["issue" | "pr", "view" | "list" | "diff" | "checks" | "status", ..] => true,
            ["repo" | "release" | "run" | "workflow" | "label", "view" | "list", ..] => true,
            ["search", ..] | ["status", ..] => true,
            ["api", ..] => api_reads(rest),
            _ => false,
        },
        "find" => !rest.iter().any(|w| FIND_ACTIONS.contains(&w.as_str())),
        "rg" => !rest.iter().any(|w| w.starts_with("--pre")),
        _ => READ_PROGRAMS.contains(&program),
    }
}

/// `gh api` with GET: no method, or `GET`, and no fields (fields make it a POST).
fn api_reads(rest: &[String]) -> bool {
    let mut method = None;
    let mut fields = false;
    for (i, a) in rest.iter().enumerate() {
        match a.as_str() {
            "--method" => method = rest.get(i + 1).cloned(),
            "--field" | "--raw-field" | "--input" => fields = true,
            _ if a.starts_with("--method=") => {
                method = a.split_once('=').map(|(_, m)| m.to_owned())
            }
            _ if ["--field=", "--raw-field=", "--input="]
                .iter()
                .any(|p| a.starts_with(p)) =>
            {
                fields = true;
            }
            // Short flags, alone or bundled (`-iX POST`, `-XPOST`, `-if a=b`).
            _ if a.starts_with('-') && !a.starts_with("--") => {
                let cluster = &a[1..];
                let x = cluster.find('X');
                fields |= cluster[..x.unwrap_or(cluster.len())].contains(['f', 'F']);
                if let Some(x) = x {
                    let tail = &cluster[x + 1..];
                    method = if tail.is_empty() {
                        rest.get(i + 1).cloned()
                    } else {
                        Some(tail.to_owned())
                    };
                }
            }
            _ => {}
        }
    }
    match method {
        Some(m) => m.eq_ignore_ascii_case("GET"),
        None => !fields,
    }
}

fn is_env_name(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

/// Read tools across harnesses, and MCP tools whose name says they read.
fn is_read_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let last = name.rsplit("__").next().unwrap_or(&name);
    READ_TOOLS.contains(&name.as_str())
        || [
            "read", "get", "list", "search", "view", "find", "glob", "grep",
        ]
        .iter()
        .any(|p| last.starts_with(p))
}

/// Where `raw` lands from `dir` (symlinks followed as far as the path exists). `None` when
/// it cannot be placed: a variable, `~user`, or a relative path with no folder.
fn place(dir: Option<&Path>, raw: &str) -> Option<PathBuf> {
    if raw.contains('$') || raw.contains('`') {
        return None;
    }
    if cfg!(windows) {
        return place_windows(dir, raw);
    }
    let p = if raw == "~" {
        home()?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home()?.join(rest)
    } else if raw.starts_with('~') {
        return None;
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        dir?.join(raw)
    };
    Some(landing(&p))
}

/// [`place`] on Windows: `C:\`, `C:/`, `\\?\C:\`, UNC and mixed separators are one path;
/// `C:x`, a rooted `\x` or `/x`, device paths and `\\?\` with `..` are not placed. The
/// output devices stay what they are.
fn place_windows(dir: Option<&Path>, raw: &str) -> Option<PathBuf> {
    if is_sink(Path::new(raw)) || raw.eq_ignore_ascii_case("nul") {
        return Some(PathBuf::from(raw));
    }
    let p = if raw == "~" {
        home()?
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home()?.join(rest)
    } else if raw.starts_with('~') {
        return None;
    } else {
        let base = match dir {
            Some(d) => Some(tamma_core::win_path::WinPath::parse(d.to_str()?)?),
            None => None,
        };
        PathBuf::from(
            tamma_core::win_path::resolve(raw, base.as_ref())?
                .path
                .to_string(),
        )
    };
    Some(landing(&p))
}

/// Output-only devices a read may redirect into.
fn is_sink(p: &Path) -> bool {
    ["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty"]
        .iter()
        .any(|s| p == Path::new(s))
        || p.starts_with("/dev/fd")
        || (cfg!(windows) && p.as_os_str().eq_ignore_ascii_case("nul"))
}

fn owns(folders: &[PathBuf], p: &Path) -> bool {
    if cfg!(windows) {
        return p.to_str().is_some_and(|p| {
            folders
                .iter()
                .any(|f| f.to_str().is_some_and(|f| owns_windows(f, p)))
        });
    }
    p.is_absolute() && folders.iter().any(|f| p.starts_with(f))
}

/// `p` is `folder` or inside it, both read as Windows paths (ASCII case ignored).
fn owns_windows(folder: &str, p: &str) -> bool {
    use tamma_core::win_path::WinPath;
    match (WinPath::parse(folder), WinPath::parse(p)) {
        (Some(f), Some(p)) => p.starts_with(&f),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::ReadPolicy;
    use serde_json::{json, Value};
    use std::process::Command;
    use tamma_decide::decision::{DecisionModule, DecisionOutcome};

    fn req(tool: &str, input: Value) -> ApprovalRequest {
        ApprovalRequest {
            request_id: "r".into(),
            tool_name: tool.into(),
            input,
            tool_use_id: None,
            suggestions: None,
            tool_set: None,
        }
    }

    fn repo(dir: &Path, origin: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            assert!(Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success());
        };
        run(&["init", "-q"]);
        run(&["remote", "add", "origin", origin]);
        std::fs::write(dir.join("README.md"), "x").unwrap();
        tamma_core::paths::canonicalize(dir).unwrap()
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        a: PathBuf,
        a2: PathBuf,
        b: PathBuf,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let a = repo(&tmp.path().join("a"), "https://github.com/acme/a.git");
        let a2 = repo(&tmp.path().join("a-api"), "git@github.com:acme/a-api.git");
        let b = repo(&tmp.path().join("b"), "https://github.com/acme/b.git");
        Fixture {
            _tmp: tmp,
            a,
            a2,
            b,
        }
    }

    fn orch(f: &Fixture) -> ReadPolicy {
        ReadPolicy {
            dial: 100,
            own_scope: Some(OwnScope {
                repos: vec![f.a.clone(), f.a2.clone()],
            }),
            ..ReadPolicy::default()
        }
    }

    fn other(dial: u8) -> ReadPolicy {
        ReadPolicy {
            dial,
            ..ReadPolicy::default()
        }
    }

    fn shell(command: String) -> ApprovalRequest {
        req("Bash", json!({ "command": command }))
    }

    fn write(path: &Path) -> ApprovalRequest {
        req(
            "Write",
            json!({"file_path": path.to_string_lossy(), "content": "x"}),
        )
    }

    /// The outcome and audit of one request, as the live approval path records it.
    fn decide(policy: &ReadPolicy, root: &Path, r: &ApprovalRequest) -> (DecisionOutcome, Value) {
        let d = policy.classify_decision("p", "run", Some(root), r);
        let (decision, audit) = DecisionModule::with_rules(policy.dial).decide_with_audit(&d);
        (
            decision.outcome,
            serde_json::to_value(audit.to_payload()).unwrap(),
        )
    }

    #[test]
    fn writes_into_another_project_are_refused_with_the_key_and_no_path() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        let cases = [
            (write(&f.b.join("README.md")), FS_WRITE),
            (shell(format!("echo hi > {b}/notes.txt")), FS_WRITE),
            (shell(format!("rm {b}/README.md")), FS_WRITE),
            (shell(format!("git -C {b} commit -am x")), GIT_WRITE),
            (shell(format!("cd {b} && git push")), GIT_WRITE),
            (shell(format!("GIT_DIR={b}/.git git add -A")), GIT_WRITE),
            (
                shell(format!("git --git-dir={b}/.git reset --hard")),
                GIT_WRITE,
            ),
            (
                shell("gh issue comment 5 -R acme/b --body hi".into()),
                TRACKER_WRITE,
            ),
            (shell("gh pr merge 7 --repo acme/b".into()), TRACKER_WRITE),
            // Copying another repository in, even into the project itself.
            (
                shell("git clone https://github.com/acme/b.git vendor/b".into()),
                GIT_CLONE,
            ),
            (shell(format!("git fetch {b} main")), GIT_FOREIGN),
            (
                shell("git remote add b https://github.com/acme/b.git".into()),
                GIT_FOREIGN,
            ),
        ];
        for (r, key) in cases {
            assert!(policy.refused(Some(&f.a), &r), "{r:?}");
            let (outcome, audit) = decide(&policy, &f.a, &r);
            assert_eq!(outcome, DecisionOutcome::Refuse, "{r:?}");
            assert_eq!(audit["actionId"], key, "{r:?}");
            assert_eq!(audit["reasonCode"], "outside_project", "{r:?}");
            let text = audit.to_string();
            assert!(!text.contains(&*b) && !text.contains("README"), "{text}");
        }
    }

    #[test]
    fn reads_of_another_project_are_not_refused() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        for r in [
            req("Read", json!({"file_path": f.b.join("README.md")})),
            req("Grep", json!({"pattern": "x", "path": f.b})),
            req(
                "mcp__fs__read_text_file",
                json!({"path": f.b.join("README.md")}),
            ),
            shell(format!("cat {b}/README.md")),
            shell(format!("git -C {b} log --oneline")),
            shell(format!("cd {b} && git diff HEAD~1")),
            shell("gh issue view 5 -R acme/b".into()),
            shell("gh pr list --repo acme/b".into()),
            shell("git fetch origin".into()),
            shell("gh api repos/acme/b/issues".into()),
            shell("gh api -X GET repos/acme/b/pulls".into()),
            shell("gh pr view 4 -Racme/b".into()),
            shell("GH_REPO=acme/b gh issue list".into()),
            shell("gh issue view https://github.com/acme/b/issues/5".into()),
            shell(format!("cd {b} && git log -3 && git status")),
            shell(format!("find {b} -name '*.md'")),
            shell(format!("rg foo {b}")),
            shell(format!("git -C {b} show HEAD | head -5")),
        ] {
            assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
            assert_ne!(
                decide(&policy, &f.a, &r).0,
                DecisionOutcome::Refuse,
                "{r:?}"
            );
        }
    }

    #[test]
    fn every_tracked_repository_and_its_worktrees_are_the_projects_own() {
        let f = fixture();
        let policy = orch(&f);
        let wt = f.a.parent().unwrap().join("a-wt");
        assert!(Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["commit", "-q", "--allow-empty", "-m", "init"])
            .current_dir(&f.a)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args(["worktree", "add", "-q", "-b", "w"])
            .arg(&wt)
            .current_dir(&f.a)
            .status()
            .unwrap()
            .success());
        // Spelled with `/`, which every Windows shell reads the same way (an unquoted `\` is
        // `C:x` to Git Bash: it can't be placed, so it is refused).
        let a2 = f.a2.to_string_lossy().replace('\\', "/");
        let wt_s = wt.to_string_lossy().replace('\\', "/");
        for r in [
            write(&f.a.join("src.rs")),
            write(&f.a2.join("src.rs")),
            write(&wt.join("src.rs")),
            shell(format!("echo hi > {a2}/notes.txt")),
            shell(format!("git -C {a2} commit -am x")),
            shell(format!("git -C {wt_s} commit -am x")),
            shell("echo hi > notes.txt && git add -A".into()),
            shell("gh issue comment 5 -R acme/a-api --body hi".into()),
            shell(format!("cd {a2} && gh issue comment 5 --body hi")),
            shell("GH_REPO=acme/a-api gh issue comment 5 --body hi".into()),
            shell("git push git@github.com:acme/a-api.git main".into()),
            shell("gh api -X POST repos/acme/a-api/issues -f title=x".into()),
        ] {
            assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
        }
        // Inside the project the decision is what it was without the scope.
        for r in [write(&f.a.join("src.rs")), shell("git commit -am x".into())] {
            let plain = ReadPolicy {
                own_scope: None,
                ..policy.clone()
            };
            assert_eq!(
                decide(&policy, &f.a, &r).0,
                decide(&plain, &f.a, &r).0,
                "{r:?}"
            );
        }
    }

    #[test]
    fn every_way_of_pointing_at_another_project_is_refused() {
        let f = fixture();
        let policy = orch(&f);
        let a = f.a.to_string_lossy();
        let b = f.b.to_string_lossy();
        let cases: Vec<(String, &str)> = vec![
            (
                format!("git --git-dir={b}/.git --work-tree={b} commit -am x"),
                GIT_WRITE,
            ),
            (
                format!("GIT_DIR={b}/.git git -C {a} commit -am x"),
                GIT_WRITE,
            ),
            (format!("GIT_WORK_TREE={b} git add -A"), GIT_WRITE),
            (
                format!("export GIT_DIR={b}/.git; git commit -am x"),
                GIT_WRITE,
            ),
            (format!("git -c core.worktree={b} add -A"), GIT_WRITE),
            (format!("(cd {b} && git commit -am x)"), GIT_WRITE),
            (format!("sh -c 'cd {b} && git commit -am x'"), GIT_WRITE),
            (format!("bash -lc \"git -C {b} push\""), GIT_WRITE),
            (format!("echo \"$(git -C {b} commit -am x)\""), GIT_WRITE),
            (format!("env FOO=1 git -C {b} commit -am x"), GIT_WRITE),
            (
                "git fetch --depth 1 https://github.com/acme/b.git".into(),
                GIT_FOREIGN,
            ),
            (
                "git push https://github.com/acme/b.git main".into(),
                GIT_WRITE,
            ),
            ("git push git@github.com:acme/b.git main".into(), GIT_WRITE),
            (
                "git config remote.x.url https://github.com/acme/b.git".into(),
                GIT_FOREIGN,
            ),
            ("gh repo clone acme/b".into(), GIT_CLONE),
            (
                format!("cd {b} && gh issue comment 5 --body hi"),
                TRACKER_WRITE,
            ),
            (
                "GH_REPO=acme/b gh issue comment 5 --body hi".into(),
                TRACKER_WRITE,
            ),
            (
                "export GH_REPO=acme/b && gh pr merge 7".into(),
                TRACKER_WRITE,
            ),
            (
                "gh issue comment 5 -Racme/b --body hi".into(),
                TRACKER_WRITE,
            ),
            (
                "gh issue close https://github.com/acme/b/issues/5".into(),
                TRACKER_WRITE,
            ),
            (
                "gh api -X POST repos/acme/b/issues -f title=x".into(),
                TRACKER_WRITE,
            ),
            (
                "gh api repos/acme/b/issues -f title=x".into(),
                TRACKER_WRITE,
            ),
            (
                "gh api --method=PATCH /repos/acme/b/pulls/4".into(),
                TRACKER_WRITE,
            ),
            (
                "gh api -iX POST repos/acme/b/issues -f title=x".into(),
                TRACKER_WRITE,
            ),
            ("gh api -iXPOST repos/acme/b/issues".into(), TRACKER_WRITE),
            (
                "gh api -if title=x repos/acme/b/issues".into(),
                TRACKER_WRITE,
            ),
            (format!("cat {a}/README.md > {b}/copy.md"), FS_WRITE),
            (format!("git -C {b} diff --output={b}/patch"), GIT_WRITE),
            (format!("find {b} -name '*.md' -delete"), FS_WRITE),
            (format!("echo {b}/README.md | xargs rm"), FS_WRITE),
            ("cd \"$OTHER\" && make".into(), FS_WRITE),
        ];
        for (command, key) in cases {
            let r = shell(command.clone());
            let (outcome, audit) = decide(&policy, &f.a, &r);
            assert_eq!(outcome, DecisionOutcome::Refuse, "{command}");
            assert_eq!(audit["actionId"], key, "{command}");
        }
    }

    #[test]
    fn indirection_and_raw_outside_text_are_refused_before_parsing() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        for command in [
            // Paths inside strings, run by something else.
            format!("git -c alias.x='!rm {b}/x' x"),
            format!("python3 -c 'open(\"{b}/x\", \"w\")'"),
            format!("node -e 'require(\"fs\").rmSync(\"{b}/x\")'"),
            format!("perl -pi -e 's/a/b/' {b}/x"),
            format!("bash <<< 'rm {b}/x'"),
            format!("echo 'rm {b}/x' | sh"),
            "bash -s < steps.sh".into(),
            "sh steps.sh".into(),
            // Redirections, glued or not, with any descriptor.
            format!("echo hi>{b}/x"),
            format!("echo hi >>{b}/x"),
            format!("echo hi 1<>{b}/x"),
            format!("echo hi 3>{b}/x"),
            format!("echo hi >|{b}/x"),
            format!("cat README.md > {b}/x"),
            // Changing folder or reading settings out of sight.
            format!("env -C {b} git commit -am x"),
            format!("env --chdir={b} git commit -am x"),
            format!("env -S\"git -C {b} commit -am x\""),
            "source a.sh && git commit -am x".into(),
            ". ./a.sh && git commit -am x".into(),
            format!("CDPATH={b} cd x && git commit -am x"),
            format!("printf -v GIT_DIR {b}/.git && git commit -am x"),
            "eval \"$STEP\"".into(),
            "exec git commit -am x".into(),
            "ls | xargs touch".into(),
            // Shell keywords in front of indirection.
            "{ source a.sh; } && git commit -am x".into(),
            "if true; then sh steps.sh; fi".into(),
            "! source a.sh && git commit -am x".into(),
            // A variable as a glued redirection target.
            "echo hi>$TMPDIR/pwned".into(),
            "echo hi 3>${TMPDIR}/pwned".into(),
            // A program inside another project is not the read it is named after.
            format!("{b}/test -f x"),
            format!("{b}/cat README.md"),
        ] {
            let (outcome, audit) = decide(&policy, &f.a, &shell(command.clone()));
            assert_eq!(outcome, DecisionOutcome::Refuse, "{command}");
            assert_eq!(audit["reasonCode"], "outside_project", "{command}");
        }
        // Everyday work inside the project, and reads of another, still run.
        for command in [
            "git commit -m \"fix\"".to_owned(),
            "git status".into(),
            "npm test".into(),
            "cargo build".into(),
            "cargo test 2>&1 | tail -20".into(),
            "gh issue comment 5 --body hi".into(),
            "echo hi > notes.txt".into(),
            format!("cat {b}/README.md"),
            format!("git -C {b} log"),
            "gh pr create --head t3/my-branch --title \"fix\" --body hi".into(),
            "echo ok>notes.txt 2>&1".into(),
        ] {
            assert!(
                !policy.refused(Some(&f.a), &shell(command.clone())),
                "{command}"
            );
        }
    }

    #[test]
    fn windows_drive_paths_are_kept_whole_and_compared_without_case() {
        assert_eq!(drive_paths(r"C:\Users\x"), vec![r"C:\Users\x"]);
        assert_eq!(drive_paths("url.C:/a/.insteadOf"), vec!["C:/a/.insteadOf"]);
        assert_eq!(drive_paths(r"C:\a:D:/b"), vec![r"C:\a", "D:/b"]);
        assert!(drive_paths("s:a:b:").is_empty());
        assert!(drive_paths("HEAD:src/a.rs").is_empty());
        let split = split_colons_keeping_drives;
        assert_eq!(split(r"C:\Users\x"), vec![r"C:\Users\x"]);
        assert_eq!(split("url.C:/a/.insteadOf"), vec!["url.C:/a/.insteadOf"]);
        assert_eq!(split(r"C:\a:D:/b"), vec![r"C:\a", "D:/b"]);
        assert_eq!(split("s:a:b:"), vec!["s:a:b:"]);
        assert_eq!(split("HEAD:src/a.rs"), vec!["HEAD", "src/a.rs"]);
        assert_eq!(split(r"x:C:\a"), vec![r"x:C:\a"]);
        assert_eq!(drive_paths(r"x:C:\a"), vec![r"C:\a"]);
        assert_eq!(split("D:notes.txt"), vec!["D:notes.txt"]);
        assert!(owns_windows(r"C:\run", r"c:\RUN\src"));
        assert!(owns_windows(r"C:\run", r"C:\run"));
        assert!(!owns_windows(r"C:\run", r"C:\runner"));
        assert!(!owns_windows(r"C:\run", r"C:\run\..\other"));
        assert!(!owns_windows(r"C:\run", r"\\localhost\C$\run"));
        assert!(!owns_windows(r"C:\run", r"\\?\C:\run\..\other"));
        assert!(!owns_windows(r"C:\run", "relative"));
    }

    /// On Windows every spelling of another project is refused, and every spelling of the
    /// project's own folder is its own. An unquoted `\` is `C:x` to Git Bash, so it can't be
    /// placed: a write through it is refused too.
    #[cfg(windows)]
    #[test]
    fn windows_spellings_of_another_project_are_refused() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy().into_owned();
        let a = f.a.to_string_lossy().into_owned();
        let fwd = |s: &str| s.replace('\\', "/");
        let unc = format!(r"\\localhost\{}$\{}", &a[..1], &a[3..]);
        let verbatim_up = format!(r"\\?\{a}\..\b");
        for command in [
            "rm D:notes.txt".into(),
            "cp src.rs D:notes.txt".into(),
            "git fetch D:other main".into(),
            "D:tool.exe".into(),
            format!("echo hi > {b}\\notes.txt"),
            format!("echo hi > '{b}\\notes.txt'"),
            format!("echo hi > \"{}\"", fwd(&b).to_ascii_uppercase() + "/x"),
            format!("echo hi > '{a}\\..\\b\\x'"),
            format!("echo hi > '{verbatim_up}\\x'"),
            format!("echo hi > '{unc}\\x'"),
            format!("git fetch '{b}' main"),
            format!("git fetch {b} main"),
            format!("find '{b}' -name '*.md' -delete"),
            format!("'{b}\\test.exe' -f x"),
            format!("echo hi > '{}:hidden'", fwd(&b)),
        ] {
            let (outcome, _) = decide(&policy, &f.a, &shell(command.clone()));
            assert_eq!(outcome, DecisionOutcome::Refuse, "{command}");
        }
        for command in [
            format!("echo hi > '{a}\\notes.txt'"),
            format!("echo hi > {}/notes.txt", fwd(&a).to_ascii_uppercase()),
            format!(
                "echo hi > '{}'",
                fwd(&a).to_ascii_lowercase() + "/notes.txt"
            ),
            format!("echo hi > '{}'", fwd(&a) + "/notes.txt. "),
            "echo hi > nul".into(),
            "echo hi 2> NUL".into(),
        ] {
            assert!(
                !policy.refused(Some(&f.a), &shell(command.clone())),
                "{command}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_then_dot_dot_lands_in_the_link_target() {
        let f = fixture();
        let policy = orch(&f);
        std::fs::create_dir_all(f.b.join("sub")).unwrap();
        std::os::unix::fs::symlink(f.b.join("sub"), f.a.join("link")).unwrap();
        let a = f.a.to_string_lossy();
        for r in [
            write(&f.a.join("link/../notes.txt")),
            req("Write", json!({"file_path": "link/../notes.txt"})),
            shell(format!("echo hi > {a}/link/../notes.txt")),
            shell("touch link/../notes.txt".into()),
            shell("echo hi>link/notes.txt".into()),
            shell("echo hi 1<>link/notes.txt".into()),
        ] {
            let refused = policy.outside_project(Some(&f.a), &r);
            assert_eq!(
                refused.map(|e| e.action_id).as_deref(),
                Some(FS_WRITE),
                "{r:?}"
            );
        }
    }

    #[test]
    fn without_a_folder_only_placeable_project_writes_pass() {
        let f = fixture();
        let policy = orch(&f);
        let b = f.b.to_string_lossy();
        for r in [
            write(&f.b.join("README.md")),
            req("Write", json!({"file_path": "notes.md"})),
            shell(format!("echo hi > {b}/x")),
            shell("git commit -am x".into()),
        ] {
            assert!(policy.refused(None, &r), "{r:?}");
        }
        assert!(!policy.refused(None, &write(&f.a.join("src.rs"))));
        assert!(!policy.refused(None, &shell(format!("cat {b}/README.md"))));
    }

    #[test]
    fn callers_without_a_scope_are_unchanged() {
        let f = fixture();
        let b = f.b.to_string_lossy();
        for dial in [0, 75, 100] {
            let policy = other(dial);
            for r in [
                write(&f.b.join("README.md")),
                shell(format!("git -C {b} commit -am x")),
                shell("git clone https://github.com/acme/b.git".into()),
            ] {
                assert!(!policy.refused(Some(&f.a), &r), "{r:?}");
                let (_, audit) = decide(&policy, &f.a, &r);
                assert_ne!(audit["reasonCode"], "outside_project");
            }
        }
    }

    #[test]
    fn origin_is_read_from_the_git_config() {
        assert_eq!(
            origin_url(
                "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:o/r.git\n"
            ),
            Some("git@github.com:o/r.git".into())
        );
    }
}
