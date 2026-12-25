//! The instruction files a Claude Code turn starts with. Claude Code loads the project's own
//! `CLAUDE.md` files and rules, and what they import; Tamma keeps that to files of the project
//! that hold no secrets. The agent reads any other file through a tool call, which asks.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use tamma_core::paths::canonicalize;
use tamma_sensitive_paths::{
    is_secret_path, SECRET_DIRS, SECRET_NAMES, SECRET_PREFIXES, SECRET_SUFFIXES,
};

/// What a turn does not load by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// For Claude Code's `claudeMdExcludes`.
    pub globs: Vec<String>,
    /// For the person, as the project names each file; [`ALL_INSTRUCTIONS`] alone when none of
    /// the project's instructions load.
    pub names: Vec<String>,
}

/// Stands for all the project's instructions: they could not be checked, so none load.
pub(crate) const ALL_INSTRUCTIONS: &str = "*";

/// Instruction files in a folder, beside the rules in its `.claude/rules`.
const FILES: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", ".claude/CLAUDE.md"];

const GIT_TIME: Duration = Duration::from_secs(5);
const WALK_TIME: Duration = Duration::from_millis(500);
const WALK_ENTRIES: usize = 50_000;
/// How many instruction files are looked at, and how much of each.
const MOST_FILES: usize = 2_000;
const MOST_BYTES: u64 = 1024 * 1024;
/// The globs travel in one command-line argument, which Windows ends at 32,767 characters.
const MOST_GLOBS: usize = 16_000;

impl LeftOut {
    /// For a turn in `cwd` whose Claude Code runs with the home folder `home`.
    pub(crate) fn of(cwd: Option<&Path>, home: Option<&Path>) -> LeftOut {
        let secrets = secret_globs();
        let Some((given, cwd)) = cwd.and_then(|dir| Some((dir, canonicalize(dir).ok()?))) else {
            return LeftOut {
                globs: secrets,
                names: Vec::new(),
            };
        };
        let mut search = Search::new(&cwd, home);
        let checked = search
            .instructions(WALK_ENTRIES)
            .and_then(|files| search.read(files));
        let mut globs = search.globs(given);
        let mut names: Vec<String> = search.names.into_iter().collect();
        if checked.is_none() || globs.iter().map(String::len).sum::<usize>() > MOST_GLOBS {
            globs = [&search.top, &cwd]
                .into_iter()
                .flat_map(|dir| folder_globs(dir))
                .chain(folder_globs(given))
                .collect();
            globs.dedup();
            names = vec![ALL_INSTRUCTIONS.to_owned()];
        }
        globs.extend(secrets);
        LeftOut { globs, names }
    }
}

/// `None` from a step: the project could not be checked in full.
struct Search {
    cwd: PathBuf,
    home: Option<PathBuf>,
    /// The repository's folder, or `cwd` when it is in none.
    top: PathBuf,
    /// Files and folders that lead elsewhere, as they are written.
    out: BTreeSet<PathBuf>,
    names: BTreeSet<String>,
}

impl Search {
    fn new(cwd: &Path, home: Option<&Path>) -> Search {
        let home = home.and_then(|dir| canonicalize(dir).ok());
        let top = cwd
            .ancestors()
            // A home folder kept in git is not a project.
            .take_while(|dir| !home.as_ref().is_some_and(|h| h.starts_with(dir)))
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(cwd);
        Search {
            cwd: cwd.to_path_buf(),
            home,
            top: top.to_path_buf(),
            out: BTreeSet::new(),
            names: BTreeSet::new(),
        }
    }

    /// The project's instruction files, those of the folders above in its repository too, and
    /// their `.claude` and rules folders where they are links.
    fn instructions(&self, most: usize) -> Option<BTreeSet<PathBuf>> {
        let folders = self
            .cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(&self.top));
        let mut found = BTreeSet::new();
        for dir in folders {
            let own = FILES.iter().chain(&[".claude", ".claude/rules"]);
            found.extend(own.map(|file| dir.join(file)));
            if dir != self.cwd {
                let (rules, all) = walk(&dir.join(".claude/rules"), most);
                found.extend(rules);
                if !all {
                    return None;
                }
            }
        }
        found.retain(|path| path.symlink_metadata().is_ok());
        let (walked, all) = walk(&self.cwd, most);
        found.extend(walked);
        match git_lists(&self.cwd) {
            Some(listed) => found.extend(listed),
            None if all => {}
            None => return None,
        }
        Some(found)
    }

    /// Whether a turn may load the file really at `path` by itself.
    fn in_project(&self, path: &Path) -> bool {
        (path.starts_with(&self.cwd) || path.starts_with(&self.top)) && !is_secret_path(path)
    }

    /// Notes each of `files`, and each file they import, that leads elsewhere.
    fn read(&mut self, files: BTreeSet<PathBuf>) -> Option<()> {
        let mut waiting: VecDeque<(PathBuf, Option<String>)> =
            files.into_iter().map(|file| (file, None)).collect();
        let mut seen = HashSet::new();
        while let Some((path, imported_as)) = waiting.pop_front() {
            let Ok(real) = canonicalize(&path) else {
                continue;
            };
            if !self.in_project(&real) {
                let name = imported_as.unwrap_or_else(|| {
                    let inside = path.strip_prefix(&self.cwd).unwrap_or(&path);
                    inside.to_string_lossy().replace('\\', "/")
                });
                self.names.insert(name);
                self.out.insert(path);
                continue;
            }
            if !real.is_file() || !seen.insert(path.clone()) {
                continue;
            }
            if seen.len() > MOST_FILES {
                return None;
            }
            let mut text = Vec::new();
            let file = std::fs::File::open(&real).ok()?;
            file.take(MOST_BYTES + 1).read_to_end(&mut text).ok()?;
            if text.len() as u64 > MOST_BYTES {
                return None;
            }
            let text = String::from_utf8_lossy(&text);
            for folder in [path.parent(), real.parent()].into_iter().flatten() {
                for (import, name) in imports(&text, folder, self.home.as_deref()) {
                    waiting.push_back((import, Some(name)));
                }
            }
        }
        Some(())
    }

    /// The globs of what leads elsewhere, also with the turn's folder as it was `given`.
    fn globs(&self, given: &Path) -> Vec<String> {
        let mut globs = Vec::new();
        for path in &self.out {
            let inside = path.strip_prefix(&self.cwd).ok();
            let given = inside.filter(|_| given != self.cwd).map(|p| given.join(p));
            for path in [Some(path.clone()), given, canonicalize(path).ok()]
                .into_iter()
                .flatten()
            {
                if path.is_dir() {
                    globs.extend(folder_globs(&path));
                } else if let (true, Some(folder)) = (is_instructions(&path), path.parent()) {
                    // Found by its name, which may be written in other letters.
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let name = any_case(&path_glob(Path::new(name.as_ref())));
                    globs.push(format!("{}/{name}", path_glob(folder)));
                } else {
                    globs.push(path_glob(&path));
                }
            }
        }
        globs.sort();
        globs.dedup();
        globs
    }
}

/// Whether Claude Code loads the file at `path` by itself, or it is a folder of such files.
fn is_instructions(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let is = |part: &std::ffi::OsStr, name: &str| part.eq_ignore_ascii_case(name);
    let parts: Vec<_> = path.iter().collect();
    is(name.as_ref().as_ref(), "CLAUDE.md")
        || is(name.as_ref().as_ref(), "CLAUDE.local.md")
        || is(name.as_ref().as_ref(), ".claude")
        || parts
            .windows(2)
            .any(|two| is(two[0], ".claude") && is(two[1], "rules"))
}

/// The instruction files in `root`, ignored ones too, without following a link; and whether
/// that is all of them. Installed packages are not looked through.
fn walk(root: &Path, most: usize) -> (Vec<PathBuf>, bool) {
    let started = Instant::now();
    let mut found = Vec::new();
    let mut folders = VecDeque::from([root.to_path_buf()]);
    let mut seen = 0;
    while let Some(folder) = folders.pop_front() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            seen += 1;
            if seen > most || started.elapsed() > WALK_TIME {
                return (found, false);
            }
            let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let name = entry.file_name();
            if folder && name != ".git" && name != "node_modules" {
                folders.push_back(entry.path());
            } else if !folder && is_instructions(&entry.path()) {
                found.push(entry.path());
            }
        }
    }
    (found, true)
}

/// The instruction files in `cwd` git tracks or would add. `None` when git does not say.
fn git_lists(cwd: &Path) -> Option<Vec<PathBuf>> {
    let git = tamma_git::Git::system().ok()?;
    let git = git.with_deadline(Some(Instant::now() + GIT_TIME));
    let args = ["ls-files", "-z", "-c", "-o", "--exclude-standard"];
    let out = git.cmd(cwd).args(args).run().ok()?;
    let files = tamma_git::runner::split_nul(&out.stdout)
        .map(|path| cwd.join(String::from_utf8_lossy(path).as_ref()))
        .filter(|path| is_instructions(path));
    Some(files.collect())
}

/// The files `text` may import (`@docs/a.md`, `@~/a.md`), from `folder`, each with how it is
/// written. Takes more for an import than Claude Code does, never less.
fn imports(text: &str, folder: &Path, home: Option<&Path>) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices('@') {
        let mut word = String::new();
        let mut rest = text[at + 1..].chars().peekable();
        while let Some(c) = rest.next() {
            match c {
                '\\' if rest.peek() == Some(&' ') => word.extend(rest.next()),
                c if c.is_whitespace() || c == '#' => break,
                c => word.push(c),
            }
        }
        let short = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        for name in [word.as_str(), short] {
            let path = match (name.strip_prefix("~/"), home) {
                (Some(rest), Some(home)) => plain(&home.join(rest)),
                _ => plain(&folder.join(name)),
            };
            if !name.is_empty() && path.is_file() {
                found.push((path, name.to_owned()));
                break;
            }
        }
    }
    found
}

/// `path` without its `.` and `..`, as it is written: no link is followed.
fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// Globs for `path` and all that is in it.
fn folder_globs(path: &Path) -> [String; 2] {
    let glob = path_glob(path);
    [format!("{glob}/**"), glob]
}

/// `path` as a glob. Claude Code's globs have no escape that holds,
/// so a character that means something in one is any single character.
fn path_glob(path: &Path) -> String {
    let path = tamma_core::paths::simplified(path).to_string_lossy();
    let part = |c| match c {
        '\\' if cfg!(windows) => '/',
        '\\' | '*' | '[' | ']' | '{' | '}' | '(' | ')' | '!' | '+' | '@' | '|' => '?',
        c => c,
    };
    path.chars().map(part).collect()
}

/// `glob` with each letter in either case: a file system may not tell them apart.
fn any_case(glob: &str) -> String {
    let mut out = String::new();
    for c in glob.chars() {
        if c.is_ascii_alphabetic() {
            out.extend(['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']']);
        } else {
            out.push(c);
        }
    }
    out
}

/// Secret files, wherever they are.
fn secret_globs() -> Vec<String> {
    let dirs = SECRET_DIRS.iter().map(|d| format!("**/{d}/**"));
    let names = SECRET_NAMES.iter().map(|n| format!("**/{n}"));
    let prefixes = SECRET_PREFIXES.iter().map(|p| format!("**/{p}*"));
    let suffixes = SECRET_SUFFIXES.iter().map(|s| format!("**/*{s}"));
    let globs = dirs.chain(names).chain(prefixes).chain(suffixes);
    globs.map(|glob| any_case(&glob)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{create_dir_all, write};

    /// A project with an ordinary set of instructions, beside a folder that is not in it.
    struct Place {
        _tmp: tempfile::TempDir,
        project: PathBuf,
        outside: PathBuf,
    }

    fn place() -> Place {
        let tmp = tempfile::tempdir().unwrap();
        let base = canonicalize(tmp.path()).unwrap();
        let (project, outside) = (base.join("project"), base.join("outside"));
        for dir in ["docs", "sub [1]", ".claude/rules", "ignored"] {
            create_dir_all(project.join(dir)).unwrap();
        }
        create_dir_all(&outside).unwrap();
        write(outside.join("note.md"), "x").unwrap();
        write(project.join("docs/a.md"), "More: @b.md").unwrap();
        write(project.join("docs/b.md"), "x").unwrap();
        write(project.join(".env"), "x").unwrap();
        write(project.join(".gitignore"), "ignored/\n").unwrap();
        write(project.join(".claude/rules/r.md"), "x").unwrap();
        write(
            project.join("CLAUDE.md"),
            "See @docs/a.md, mail a@b.example, npm i @types/node @missing.md\n",
        )
        .unwrap();
        Place {
            _tmp: tmp,
            project,
            outside,
        }
    }

    fn init(dir: &Path) {
        let git = tamma_git::Git::system().unwrap();
        git.cmd(dir).args(["init", "-q"]).run().unwrap();
    }

    fn left_out(dir: &Path) -> LeftOut {
        LeftOut::of(Some(dir), dir.parent())
    }

    #[test]
    fn a_projects_own_instructions_all_load() {
        for repository in [false, true] {
            let p = place();
            if repository {
                init(&p.project);
            }
            let out = left_out(&p.project);
            assert_eq!(out.names, Vec::<String>::new());
            assert_eq!(out.globs, secret_globs());
        }
    }

    #[test]
    fn an_import_from_elsewhere_or_of_a_secret_is_left_out_and_named() {
        let p = place();
        write(
            p.project.join("docs/b.md"),
            "- **@../../outside/note.md**, @../.env#x, @~/outside/c.md and @../docs/a.md",
        )
        .unwrap();
        write(p.outside.join("a b.md"), "x").unwrap();
        write(p.outside.join("c.md"), "x").unwrap();
        write(
            p.project.join("sub [1]/CLAUDE.md"),
            "@../../outside/a\\ b.md",
        )
        .unwrap();
        let out = left_out(&p.project);
        assert_eq!(
            out.names,
            [
                "../../outside/a b.md",
                "../../outside/note.md",
                "../.env",
                "~/outside/c.md"
            ]
        );
        for path in ["note.md", "a b.md", "c.md"].map(|f| p.outside.join(f)) {
            assert!(out.globs.contains(&path_glob(&path)), "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn instructions_behind_a_link_out_of_the_project_are_left_out_and_named() {
        use std::os::unix::fs::symlink;
        for repository in [false, true] {
            let p = place();
            let note = p.outside.join("note.md");
            for link in ["CLAUDE.local.md", "sub [1]/CLAUDE.md", "ignored/CLAUDE.md"] {
                symlink(&note, p.project.join(link)).unwrap();
            }
            symlink("../../.env", p.project.join(".claude/rules/a.md")).unwrap();
            symlink(&p.outside, p.project.join("data")).unwrap();
            // A link that stays in the project is an ordinary file.
            symlink("../CLAUDE.md", p.project.join("docs/CLAUDE.md")).unwrap();
            if repository {
                init(&p.project);
            }
            let out = left_out(&p.project);
            let named = [
                ".claude/rules/a.md",
                "CLAUDE.local.md",
                "ignored/CLAUDE.md",
                "sub [1]/CLAUDE.md",
            ];
            assert_eq!(out.names, named);
            let base = path_glob(&p.project);
            for name in [".claude/rules/a.md", "sub ?1?/CLAUDE.md"] {
                let (folder, file) = name.rsplit_once('/').unwrap();
                let glob = format!("{base}/{folder}/{}", any_case(file));
                assert!(out.globs.contains(&glob), "{glob}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_rules_folder_that_is_a_link_out_is_left_out_with_all_in_it() {
        let p = place();
        let rules = p.project.join(".claude/rules");
        std::fs::remove_dir_all(&rules).unwrap();
        std::os::unix::fs::symlink(&p.outside, &rules).unwrap();
        let out = left_out(&p.project);
        assert_eq!(out.names, [".claude/rules"]);
        assert!(out.globs.contains(&format!("{}/**", path_glob(&rules))));
    }

    #[test]
    fn rules_of_the_folders_above_in_the_repository_are_checked() {
        let p = place();
        init(&p.project);
        let rules = p.project.join(".claude/rules");
        std::fs::create_dir_all(rules.join("more")).unwrap();
        write(rules.join("more/r.md"), "@../../../../outside/r.md").unwrap();
        write(p.outside.join("r.md"), "x").unwrap();
        write(p.project.join(".env"), "x").unwrap();
        let inner = p.project.join("sub [1]");
        let left_out = || LeftOut::of(Some(&inner), None);
        assert_eq!(left_out().names, ["../../../../outside/r.md"]);
        #[cfg(unix)]
        {
            std::fs::remove_dir_all(&rules).unwrap();
            std::os::unix::fs::symlink(&p.outside, &rules).unwrap();
            let globs = left_out().globs;
            assert!(
                globs.contains(&format!("{}/**", path_glob(&rules))),
                "{globs:?}"
            );
        }
    }

    #[test]
    fn instructions_that_cannot_be_checked_do_not_load_at_all() {
        // An import list too long for the command line.
        let p = place();
        let mut text = String::new();
        for i in 0..200 {
            write(p.outside.join(format!("{i:0>90}.md")), "x").unwrap();
            text.push_str(&format!("@../outside/{i:0>90}.md\n"));
        }
        write(p.project.join("CLAUDE.md"), text).unwrap();
        // A file too large to be read.
        let q = place();
        let large = vec![b'x'; usize::try_from(MOST_BYTES).unwrap() + 1];
        write(q.project.join("docs/a.md"), large).unwrap();
        for project in [&p.project, &q.project] {
            let out = left_out(project);
            assert_eq!(out.names, [ALL_INSTRUCTIONS]);
            assert!(out.globs.contains(&format!("{}/**", path_glob(project))));
            assert!(out.globs.iter().map(String::len).sum::<usize>() < 2 * MOST_GLOBS);
        }
    }

    #[test]
    fn without_an_answer_from_git_the_folder_itself_is_checked() {
        let p = place();
        write(p.project.join("CLAUDE.md"), "@../outside/a.md\n").unwrap();
        write(p.outside.join("a.md"), "x").unwrap();
        // Not a repository git can read.
        write(p.project.join(".git"), "gitdir: nowhere\n").unwrap();
        assert!(git_lists(&p.project).is_none());
        let search = Search::new(&p.project, None);
        assert!(search.instructions(WALK_ENTRIES).is_some());
        assert!(search.instructions(1).is_none(), "neither saw everything");
        assert_eq!(left_out(&p.project).names.len(), 1);
    }

    #[test]
    fn a_glob_takes_either_case_and_no_special_character() {
        assert_eq!(path_glob(Path::new("/a/s [1].x")), "/a/s ?1?.x");
        for glob in ["**/.env", "**/*.pem", "**/.ssh/**", "**/id_rsa*"] {
            assert!(secret_globs().contains(&any_case(glob)), "{glob}");
        }
    }
}
