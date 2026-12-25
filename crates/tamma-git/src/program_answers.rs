//! What the person answered about the programs a repository's own settings name.
//!
//! [`crate::programs`] stops a step that needs such a program, and leaves the question here:
//! the settings, and every file of the project they run. The person answers it on the
//! project's page in Tamma Desktop. "Use these programs" counts for exactly those settings and
//! those contents; a new setting, or another content of one of the files, is a new question.
//!
//! One small file per repository, in Tamma's data. It is on this computer only: the settings'
//! values are never logged, never in an event and never in an error.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::error::{GitError, Result};
use crate::runner::split_nul;

/// Where the answers are kept. Unset (a tool that isn't the daemon, a test): no answer counts
/// and no question is kept.
static FOLDER: RwLock<Option<PathBuf>> = RwLock::new(None);

/// One change of an answer at a time.
static CHANGES: Mutex<()> = Mutex::new(());

/// The most files of a project one question covers. Past it the programs can't be used.
const MAX_FILES: usize = 400;
/// Stands for the content of a file that can't be read.
const UNREAD: &str = "unread";
/// The largest such file.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// The largest one searched for the names of further files.
const MAX_SEARCHED_BYTES: usize = 1024 * 1024;
/// The most links followed for one name.
const MAX_LINKS: usize = 16;

/// Keeps the answers in `folder` from now on.
pub fn keep_in(folder: PathBuf) {
    *FOLDER.write().unwrap_or_else(PoisonError::into_inner) = Some(folder);
}

/// When a program would start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// A file is written to a working copy, or stored from it.
    Files,
    Merge,
    Sign,
    /// Tamma connects to the project's remote.
    Connect,
    /// The setting can't be read, so nobody can say.
    Unknown,
}

/// One setting naming a program.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Program {
    pub setting: String,
    pub value: String,
    pub when: When,
    /// Git LFS with its standard commands, which isn't installed on this computer.
    #[serde(default)]
    pub missing: bool,
}

/// What the person is asked about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub programs: BTreeSet<Program>,
    /// The settings files naming them, for the person to find them.
    #[serde(default)]
    pub named_in: BTreeSet<String>,
    /// The project's files the programs are or name, with each content met.
    pub files: BTreeMap<String, BTreeSet<String>>,
    /// Files another version holds with other content than the folder does now, and which: a
    /// branch, a commit, `index`. The person is told, since a yes covers those too.
    #[serde(default)]
    pub elsewhere: BTreeMap<String, BTreeSet<String>>,
    /// The files can't all be read, or are too many: the programs can't be used.
    #[serde(default)]
    pub unread_files: bool,
}

impl Question {
    /// What an answer names: another setting or content makes another one.
    pub fn fingerprint(&self) -> String {
        let text = serde_json::to_vec(&(&self.programs, &self.files, self.unread_files));
        hex::encode(Sha256::digest(text.unwrap_or_default()))
    }

    /// Whether "use these programs" can be answered: everything they run is known.
    pub fn answerable(&self) -> bool {
        !self.unread_files
            && self
                .programs
                .iter()
                .all(|p| p.when != When::Unknown && !p.missing)
    }

    /// The project's files that can't be read, or are too big to check.
    pub fn unread(&self) -> Vec<&str> {
        let files = self.files.iter();
        files
            .filter(|(_, contents)| contents.contains(UNREAD))
            .map(|(path, _)| path.as_str())
            .collect()
    }

    /// Whether the yes to `self` covers `now`.
    fn covers(&self, now: &Question) -> bool {
        now.answerable()
            && self.programs == now.programs
            && now.files.iter().all(|(path, contents)| {
                self.files
                    .get(path)
                    .is_some_and(|known| contents.is_subset(known))
            })
    }

    /// The settings and files that are new or different from `before`.
    fn changes(&self, before: &Question) -> Vec<String> {
        let settings = self
            .programs
            .difference(&before.programs)
            .map(|p| &p.setting);
        let gone = before
            .programs
            .iter()
            .map(|p| &p.setting)
            .filter(|s| !self.programs.iter().any(|p| p.setting == **s));
        let files = self
            .files
            .iter()
            .filter(|(path, contents)| {
                before
                    .files
                    .get(*path)
                    .is_none_or(|known| !contents.is_subset(known))
            })
            .map(|(path, _)| path);
        let mut all: Vec<String> = settings.chain(gone).chain(files).cloned().collect();
        all.sort();
        all.dedup();
        all
    }
}

/// One repository's file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    asked: Option<Question>,
    #[serde(default)]
    used: Option<Question>,
    /// The question answered with "stop".
    #[serde(default)]
    stopped: Option<String>,
}

/// Where a project stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Its settings name no program of their own.
    None,
    /// Waiting for the person.
    Asked,
    /// The person said to stop at the steps that need them.
    Stopped,
    /// The person said to use them.
    Used,
}

/// A project's question and where it stands, for the person at this computer.
#[derive(Debug, Clone, Serialize)]
pub struct Standing {
    pub state: State,
    pub fingerprint: Option<String>,
    pub question: Option<Question>,
    pub answerable: bool,
    /// What is different from what they said yes to.
    pub changed: Vec<String>,
    /// A step stopped at it.
    pub waiting: bool,
}

/// The person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Use,
    Stop,
}

fn file_of(common_dir: &Path) -> Option<PathBuf> {
    let folder = FOLDER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()?;
    let real = tamma_core::paths::canonicalize(common_dir).ok()?;
    let name = hex::encode(Sha256::digest(real.to_string_lossy().as_bytes()));
    Some(folder.join(format!("{name}.json")))
}

fn read(common_dir: &Path) -> Kept {
    file_of(common_dir)
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn change(common_dir: &Path, with: impl FnOnce(&mut Kept) -> Result<()>) -> Result<Kept> {
    let _one = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut kept = read(common_dir);
    let before = serde_json::to_vec(&kept)?;
    with(&mut kept)?;
    let bytes = serde_json::to_vec(&kept)?;
    if bytes != before {
        let file = file_of(common_dir)
            .ok_or_else(|| GitError::Conflict("answers can't be kept here".into()))?;
        write(&file, &bytes)?;
    }
    Ok(kept)
}

/// Written beside and renamed, so no reader sees half of it. Only this user can read it.
fn write(file: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let beside = file.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&beside)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&beside, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    Ok(written?)
}

/// Whether the person said to use programs with these settings, files aside.
pub(crate) fn may_use(common_dir: &Path, now: &Question) -> bool {
    let used = read(common_dir).used;
    used.is_some_and(|used| used.programs == now.programs)
}

/// Whether the person said to use exactly these.
pub(crate) fn used(common_dir: &Path, now: &Question) -> bool {
    read(common_dir).used.is_some_and(|used| used.covers(now))
}

/// Leaves the question a step stopped at for the person.
pub(crate) fn ask(common_dir: &Path, question: &Question) {
    if file_of(common_dir).is_none() {
        return;
    }
    let kept = change(common_dir, |kept| {
        kept.asked = Some(question.clone());
        Ok(())
    });
    if kept.is_err() {
        // The step stops all the same, and says where to look.
        tracing::warn!("a question about the project's git settings could not be kept");
    }
}

/// Forgets a question an earlier step left because it couldn't read a version, which nobody
/// could answer. If that is still so, the step stops there again.
pub(crate) fn forget_unread(common_dir: &Path) {
    let unread = |q: &Question| q.unread_files || !q.unread().is_empty();
    if read(common_dir).asked.as_ref().is_some_and(unread) {
        let forgotten = change(common_dir, |kept| {
            kept.asked = kept.asked.take().filter(|q| !unread(q));
            Ok(())
        });
        if forgotten.is_err() {
            tracing::warn!("a question about the project's git settings could not be cleared");
        }
    }
}

/// Where the repository stands, given what its settings name `now` (`None`: nothing).
pub(crate) fn standing(common_dir: &Path, now: Option<&Question>) -> Standing {
    let kept = read(common_dir);
    let Some(now) = now else {
        return Standing {
            state: State::None,
            fingerprint: None,
            question: None,
            answerable: false,
            changed: Vec::new(),
            waiting: false,
        };
    };
    let waiting = kept.asked.is_some();
    // A step can have met other contents than the folder holds now (another version): one
    // answer is for both, while the settings are the same.
    let mut question = now.clone();
    if let Some(asked) = kept.asked.filter(|a| a.programs == now.programs) {
        question.unread_files |= asked.unread_files;
        for (path, versions) in asked.elsewhere {
            question.elsewhere.entry(path).or_default().extend(versions);
        }
        for (path, contents) in asked.files {
            question.files.entry(path).or_default().extend(contents);
        }
    }
    let fingerprint = question.fingerprint();
    let state = if kept
        .used
        .as_ref()
        .is_some_and(|used| used.covers(&question))
    {
        State::Used
    } else if kept.stopped.as_ref() == Some(&fingerprint) {
        State::Stopped
    } else {
        State::Asked
    };
    Standing {
        state,
        fingerprint: Some(fingerprint),
        answerable: question.answerable(),
        changed: match (&kept.used, state) {
            (Some(used), State::Asked | State::Stopped) => question.changes(used),
            _ => Vec::new(),
        },
        question: Some(question),
        waiting: waiting && state != State::Used,
    }
}

/// Records the person's answer to the question with this `fingerprint`: the one they were
/// shown, or nothing is recorded.
pub(crate) fn answer(
    common_dir: &Path,
    now: Option<&Question>,
    fingerprint: &str,
    answer: Answer,
) -> Result<Standing> {
    let shown = standing(common_dir, now);
    let question = match shown.question {
        Some(q) if shown.fingerprint.as_deref() == Some(fingerprint) => q,
        _ => {
            return Err(GitError::Conflict(
                "the project's git settings changed since they were shown; look again".into(),
            ))
        }
    };
    if answer == Answer::Use && !question.answerable() {
        return Err(GitError::Conflict(
            "these programs can't be used: not everything they run can be read".into(),
        ));
    }
    change(common_dir, |kept| {
        match answer {
            Answer::Use => {
                let mut question = question.clone();
                // Another version's content they said yes to before stays known.
                if let Some(before) = kept.used.take().filter(|b| b.programs == question.programs) {
                    for (path, contents) in before.files {
                        question.files.entry(path).or_default().extend(contents);
                    }
                }
                kept.used = Some(question);
                kept.asked = None;
                kept.stopped = None;
            }
            Answer::Stop => {
                kept.used = None;
                kept.stopped = Some(fingerprint.to_owned());
                kept.asked = Some(question.clone());
            }
        }
        Ok(())
    })?;
    Ok(standing(common_dir, now))
}

/// Runs `git` with these arguments in the command's folder, where nothing may be fetched.
pub(crate) type Run<'a> = &'a dyn Fn(&[OsString]) -> Result<Vec<u8>>;

/// The folders of one repository.
#[derive(Debug)]
pub(crate) struct Folders {
    /// The top of the working copy; the git folder itself where there is none.
    top: PathBuf,
    pub common: PathBuf,
}

pub(crate) fn folders(run: Run<'_>) -> Result<Folders> {
    let ask = |what: &[&str]| -> Result<Vec<PathBuf>> {
        let args = ["rev-parse", "--path-format=absolute"].iter().chain(what);
        let out = run(&args.map(OsString::from).collect::<Vec<_>>())?;
        String::from_utf8_lossy(&out)
            .lines()
            .map(|l| Ok(tamma_core::paths::canonicalize(Path::new(l))?))
            .collect()
    };
    let odd = || GitError::Conflict("unexpected git output".into());
    // A repository without a working copy has no top.
    let found =
        ask(&["--git-common-dir", "--show-toplevel"]).or_else(|_| ask(&["--git-common-dir"]))?;
    let common = found.first().cloned().ok_or_else(odd)?;
    let top = found.get(1).cloned().unwrap_or_else(|| common.clone());
    Ok(Folders { top, common })
}

/// A version of the project's files.
enum Version {
    /// What is on disk now.
    Disk,
    /// What `git ls-files`/`git ls-tree` with these arguments lists.
    Stored(Vec<&'static str>, Option<String>),
}

/// What a name in a version is.
#[derive(Clone)]
enum Found {
    Missing,
    Folder,
    File(Vec<u8>),
    Link(String),
    Unread,
}

/// Adds to `question` the project's files its programs run or name, and what those name in
/// turn, as on disk and in every version `command` could write. `writes`: it writes files, so
/// a program can start on what another version brings.
pub(crate) fn add_files(
    question: &mut Question,
    folders: &Folders,
    command: &[OsString],
    writes: bool,
    run: Run<'_>,
) -> Result<()> {
    let values: Vec<String> = question.programs.iter().map(|p| p.value.clone()).collect();
    let values: Vec<&str> = values.iter().map(String::as_str).collect();
    let mut versions = vec![(None, Version::Disk)];
    if writes {
        let index = Version::Stored(vec!["ls-files", "-s"], None);
        versions.push((Some("index".to_owned()), index));
        let mut trees: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        let named = command.iter().skip(1).filter_map(|a| a.to_str());
        for name in named.flat_map(|a| a.split("..")).chain(["HEAD"]) {
            if name.is_empty() || name.starts_with('-') || name.contains(['\n', '\0']) {
                continue;
            }
            let tree = format!("{name}^{{tree}}");
            let args = ["rev-parse", "--verify", "--quiet", &tree].map(OsString::from);
            // Not a version: a path, a message.
            if let Ok(tree) = run(&args) {
                let tree = String::from_utf8_lossy(&tree).trim().to_owned();
                trees.entry(tree).or_default().insert(name);
            }
        }
        versions.extend(trees.into_iter().filter(|(tree, _)| !tree.is_empty()).map(
            |(tree, names)| {
                // As the person would look for it: a branch rather than `HEAD`.
                let name = names.iter().find(|n| **n != "HEAD").unwrap_or(&"HEAD");
                let stored = Version::Stored(vec!["ls-tree", "--full-tree"], Some(tree));
                (Some((*name).to_owned()), stored)
            },
        ));
    }
    let mut here = BTreeMap::new();
    for (name, version) in versions {
        let mut search = Search {
            folders,
            version,
            run,
            known: HashMap::new(),
            asked: HashSet::new(),
            files: BTreeMap::new(),
            unread: false,
        };
        search.all(&values)?;
        question.unread_files |= search.unread;
        for (path, content) in &search.files {
            let known = question.files.entry(path.clone()).or_default();
            known.insert(content.clone());
            if let Some(name) = name.as_ref().filter(|_| here.get(path) != Some(content)) {
                let elsewhere = question.elsewhere.entry(path.clone()).or_default();
                elsewhere.insert(name.clone());
            }
        }
        if name.is_none() {
            here = search.files;
        }
    }
    Ok(())
}

struct Search<'a> {
    folders: &'a Folders,
    version: Version,
    run: Run<'a>,
    known: HashMap<String, Found>,
    /// The names a stored version was asked for.
    asked: HashSet<String>,
    files: BTreeMap<String, String>,
    unread: bool,
}

impl Search<'_> {
    fn all(&mut self, values: &[&str]) -> Result<()> {
        let mut seen = BTreeSet::new();
        let mut next: BTreeSet<String> =
            values.iter().flat_map(|v| self.candidates(v, "")).collect();
        while !next.is_empty() {
            self.look_up(&next)?;
            let mut found = BTreeSet::new();
            for path in &next {
                if let Some((path, bytes)) = self.resolve(path)? {
                    if bytes.len() <= MAX_SEARCHED_BYTES && !bytes.contains(&0) {
                        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
                        found.extend(self.candidates(&String::from_utf8_lossy(&bytes), folder));
                    }
                }
                if self.files.len() > MAX_FILES {
                    self.unread = true;
                    return Ok(());
                }
            }
            seen.append(&mut next);
            next = found.difference(&seen).cloned().collect();
        }
        Ok(())
    }

    /// The paths `text` may name, from the top of the project (`.git/` for the git folder).
    fn candidates(&self, text: &str, folder: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for word in words(text) {
            let mut bases = vec![word.clone()];
            // `import a.b`, `python -m a.b`.
            if word.contains('.') && !word.contains('/') {
                let module = word.replace('.', "/");
                bases.push(format!("{module}.py"));
                bases.push(module);
            }
            let bare = word.rsplit('/').next().is_some_and(|n| !n.contains('.'));
            if bare {
                bases.extend(EXTENSIONS.iter().map(|e| format!("{word}.{e}")));
            }
            for base in bases {
                if let Some(path) = self.inside(Path::new(&base)) {
                    out.insert(path);
                }
                let relative = base.trim_start_matches('/');
                out.extend(normal("", relative));
                out.extend(normal(".git", relative));
                if !folder.is_empty() {
                    out.extend(normal(folder, relative));
                }
            }
        }
        out
    }

    /// An absolute path as one of the project's, also when it is spelled another way: through
    /// a link to the project, in other letter case, or as Git's shell on Windows writes it.
    fn inside(&self, path: &Path) -> Option<String> {
        let drive = path
            .to_str()
            .and_then(shell_drive)
            .filter(|_| cfg!(windows));
        let path = drive.as_deref().map_or(path, Path::new);
        if !path.is_absolute() {
            return None;
        }
        self.under(path).or_else(|| {
            let real = path.ancestors().find_map(|above| {
                let real = tamma_core::paths::canonicalize(above).ok()?;
                Some(real.join(path.strip_prefix(above).ok()?))
            })?;
            self.under(&real)
        })
    }

    fn under(&self, path: &Path) -> Option<String> {
        let at = |root: &Path, prefix: &str| {
            let rest = path.strip_prefix(root).ok()?;
            normal(prefix, &rest.to_string_lossy().replace('\\', "/"))
        };
        at(&self.folders.common, ".git").or_else(|| at(&self.folders.top, ""))
    }

    /// Reads `paths` and every folder above them in a stored version, in as few calls as fit.
    fn look_up(&mut self, paths: &BTreeSet<String>) -> Result<()> {
        let Version::Stored(command, tree) = &self.version else {
            return Ok(());
        };
        let mut wanted = BTreeSet::new();
        for path in paths.iter().filter(|p| !in_git(p)) {
            let ends = path.match_indices('/').map(|(at, _)| at);
            for end in ends.chain([path.len()]) {
                let name = &path[..end];
                if !self.asked.contains(name) {
                    wanted.insert(name.to_owned());
                }
            }
        }
        let (command, tree) = (command.clone(), tree.clone());
        self.asked.extend(wanted.iter().cloned());
        let mut wanted = wanted.into_iter().peekable();
        while wanted.peek().is_some() {
            // Well under the shortest command line a system allows.
            let mut length = 0;
            let mut some = Vec::new();
            while let Some(name) = wanted.next_if(|n| length + n.len() < 16_000) {
                length += name.len() + 20;
                some.push(name);
            }
            let mut args: Vec<OsString> = command.iter().map(OsString::from).collect();
            args.push("-z".into());
            args.extend(tree.iter().map(OsString::from));
            args.push("--".into());
            args.extend(some.iter().map(|p| {
                OsString::from(if tree.is_some() {
                    p.clone()
                } else {
                    format!(":(top,literal){p}")
                })
            }));
            let listed = (self.run)(&args)?;
            for line in split_nul(&listed).filter(|l| !l.is_empty()) {
                let line = String::from_utf8_lossy(line);
                let Some((facts, path)) = line.split_once('\t') else {
                    continue;
                };
                let mut facts = facts.split(' ');
                let mode = facts.next().unwrap_or_default();
                let oid = if tree.is_some() {
                    facts.nth(1)
                } else {
                    facts.next()
                };
                let found = match (mode, oid) {
                    ("120000" | "100644" | "100755", Some(oid)) => {
                        let bytes = (self.run)(&["cat-file", "blob", oid].map(OsString::from));
                        match bytes {
                            Err(_) => Found::Unread,
                            Ok(b) if mode == "120000" => {
                                Found::Link(String::from_utf8_lossy(&b).into_owned())
                            }
                            Ok(b) => Found::File(b),
                        }
                    }
                    _ => Found::Folder,
                };
                self.known.insert(path.to_owned(), found);
            }
        }
        Ok(())
    }

    /// What `path` is here. What a stored version doesn't hold is as on disk.
    fn found(&mut self, path: &str) -> Found {
        if let Some(found) = self.known.get(path) {
            return found.clone();
        }
        let real = match path.strip_prefix(".git") {
            Some("") => self.folders.common.clone(),
            Some(rest) if rest.starts_with('/') => self.folders.common.join(&rest[1..]),
            _ => self.folders.top.join(path),
        };
        let found = match std::fs::symlink_metadata(&real) {
            Err(_) => Found::Missing,
            Ok(m) if m.is_dir() => Found::Folder,
            Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(&real) {
                Ok(to) => Found::Link(to.to_string_lossy().into_owned()),
                Err(_) => Found::Unread,
            },
            Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => {
                std::fs::read(&real).map_or(Found::Unread, Found::File)
            }
            Ok(m) if m.is_file() => Found::Unread,
            Ok(_) => Found::Missing,
        };
        self.known.insert(path.to_owned(), found.clone());
        found
    }

    /// The file `path` leads to, through links in the project. Notes it, and each link.
    fn resolve(&mut self, path: &str) -> Result<Option<(String, Vec<u8>)>> {
        let mut path = path.to_owned();
        'links: for _ in 0..MAX_LINKS {
            if matches!(self.version, Version::Stored(..)) {
                self.look_up(&BTreeSet::from([path.clone()]))?;
            }
            let ends: Vec<usize> = path
                .match_indices('/')
                .map(|(at, _)| at)
                .chain([path.len()])
                .collect();
            for end in ends {
                let name = path[..end].to_owned();
                match self.found(&name) {
                    Found::Missing => return Ok(None),
                    Found::Folder => {}
                    Found::Unread => {
                        self.unread = true;
                        self.files.insert(name, UNREAD.into());
                        return Ok(None);
                    }
                    Found::File(_) if end < path.len() => return Ok(None),
                    Found::File(bytes) => {
                        self.files.insert(name.clone(), content(&bytes));
                        return Ok(Some((name, bytes)));
                    }
                    Found::Link(to) => {
                        self.files.insert(name.clone(), format!("link:{to}"));
                        let folder = name.rsplit_once('/').map_or("", |(folder, _)| folder);
                        let rest = path[end..].trim_start_matches('/');
                        let to = format!("{}/{rest}", to.replace('\\', "/"));
                        let next = if Path::new(&to).is_absolute() {
                            self.inside(Path::new(&to))
                        } else {
                            normal(folder, &to)
                        };
                        // Out of the project: the person's own files.
                        let Some(next) = next else { return Ok(None) };
                        path = next;
                        continue 'links;
                    }
                }
            }
            return Ok(None);
        }
        // Too many links to follow, or a circle of them.
        self.unread = true;
        self.files.insert(path, UNREAD.into());
        Ok(None)
    }
}

const EXTENSIONS: &[&str] = &[
    "sh", "py", "js", "mjs", "cjs", "ts", "rb", "pl", "bash", "zsh", "ps1", "cmd", "bat", "exe",
];

fn in_git(path: &str) -> bool {
    path == ".git" || path.starts_with(".git/")
}

/// `/c/work/x` as `c:/work/x`.
pub(crate) fn shell_drive(path: &str) -> Option<String> {
    let (drive, rest) = path.strip_prefix('/')?.split_once('/')?;
    let letter = drive.len() == 1 && drive.chars().all(|c| c.is_ascii_alphabetic());
    letter.then(|| format!("{drive}:/{rest}"))
}

/// Line ends don't change what runs, and differ between a working copy and what git stores.
fn content(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    let mut rest = bytes;
    while let Some(at) = rest.windows(2).position(|w| w == b"\r\n") {
        hash.update(&rest[..at]);
        rest = &rest[at + 1..];
    }
    hash.update(rest);
    hex::encode(hash.finalize())
}

/// `path` from `folder`, without `.` and `..`; `None` when it leaves the project or is empty.
fn normal(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(p) => parts.push(p.to_str()?),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::CurDir | Component::RootDir => {}
            Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Everything in `text` that could be a file's name: its words, as a shell and as Windows would
/// read a `\`, and what stands between quotes.
fn words(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut add = |word: &str| {
        let word = word.trim_end_matches('.').trim_end_matches('/');
        let named = word.chars().any(|c| c.is_alphanumeric());
        if named && word.len() <= 512 {
            out.insert(word.to_owned());
        }
    };
    let part = |c: char| c.is_alphanumeric() || "_./-+@~%#".contains(c) || !c.is_ascii();
    for shell in [true, false] {
        let mut word = String::new();
        // `$DIR/file`: the file's name is what follows the variable's.
        let mut variable = false;
        let mut chars = text.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match shell {
                    true => word.extend(chars.next().filter(|c| *c != '\n')),
                    false => word.push('/'),
                }
            } else if part(c) {
                word.push(c);
            } else {
                add(&word);
                if let Some(at) = word.find('/').filter(|_| variable) {
                    add(&word[at..]);
                }
                word.clear();
                variable = c == '$';
            }
        }
        add(&word);
        if let Some(at) = word.find('/').filter(|_| variable) {
            add(&word[at..]);
        }
    }
    for quote in ['"', '\'', '`'] {
        for line in text.lines() {
            for quoted in line.split(quote).skip(1) {
                add(quoted);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_found_however_they_are_written() {
        let found = words(r#"sh "tools dir/a.sh" $GIT_DIR/x;b\ c.sh 'd' e\f.cmd|python -m g.h"#);
        for name in ["tools dir/a.sh", "/x", "b c.sh", "d", "e/f.cmd", "g.h"] {
            assert!(found.contains(name), "{name}");
        }
    }

    #[test]
    fn a_path_stays_in_the_project() {
        assert_eq!(normal("a/b", "../c.sh").as_deref(), Some("a/c.sh"));
        assert_eq!(normal("a", "./b//c").as_deref(), Some("a/b/c"));
        assert_eq!(normal("a", "../../c"), None);
        assert_eq!(normal("a", ".."), None);
    }

    #[test]
    fn a_drive_as_the_shell_writes_it() {
        assert_eq!(shell_drive("/c/a/b.sh").as_deref(), Some("c:/a/b.sh"));
        assert_eq!(shell_drive("/tmp/b.sh"), None);
        assert_eq!(shell_drive("c/a"), None);
    }

    #[test]
    fn line_ends_are_the_same_content() {
        assert_eq!(content(b"a\r\nb\r\n"), content(b"a\nb\n"));
        assert_ne!(content(b"a\rb"), content(b"a\nb"));
        assert_ne!(content(b"ab"), content(b"a\nb"));
    }
}
