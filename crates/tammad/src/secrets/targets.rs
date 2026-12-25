//! Where a secret can be saved: a GitHub repository/organization/environment secret, a
//! Cloudflare Worker secret, this computer's keychain, or a git-ignored project file.
//!
//! Values reach `gh` / `wrangler` only through stdin — never argv, environment, logs or events.
//! The outcome records the target and name only.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use tamma_core::process::Cmd;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_secrets::{SecretRegistry, SecretValue};

/// A save destination kind; each has its own always-ask action id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    GithubSecret,
    GithubEnvSecret,
    CloudflareSecret,
    Keychain,
    File,
}

impl Target {
    /// Governance catalog action id (all always ask the user).
    pub fn action_key(self) -> &'static str {
        match self {
            Target::GithubSecret => "secret.store.github_secret",
            Target::GithubEnvSecret => "secret.store.github_env_secret",
            Target::CloudflareSecret => "secret.store.cloudflare_secret",
            Target::Keychain => "secret.store.keychain",
            Target::File => "secret.store.file",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Target::GithubSecret => "github_secret",
            Target::GithubEnvSecret => "github_env_secret",
            Target::CloudflareSecret => "cloudflare_secret",
            Target::Keychain => "keychain",
            Target::File => "file",
        }
    }
    /// Plain description for the card.
    pub fn describe(self) -> &'static str {
        match self {
            Target::GithubSecret => "GitHub secret",
            Target::GithubEnvSecret => "GitHub environment secret",
            Target::CloudflareSecret => "Cloudflare Worker secret",
            Target::Keychain => "this computer's keychain",
            Target::File => "a project file",
        }
    }
}

/// Action id for adding a secret file to `.gitignore` (a separate, always-ask action).
pub const GITIGNORE_ADD_KEY: &str = "secret.gitignore.add";

/// Where to save, as the agent asked. Every field is non-secret metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub target: Target,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// For `file`: a path inside the project, e.g. `.env.local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

fn safe_word(s: &str, max: usize, extra: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= max
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || extra.contains(&b))
}

impl Destination {
    /// Checks names and scopes before any card is shown.
    pub fn validate(&self) -> Result<(), String> {
        let name_ok = !self.name.is_empty()
            && self.name.len() <= 128
            && (self.name.as_bytes()[0].is_ascii_alphabetic() || self.name.starts_with('_'))
            && self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !name_ok {
            return Err("the secret name must be letters, digits and underscores".into());
        }
        let repo_ok = |r: &Option<String>| {
            r.as_deref().is_some_and(|r| {
                let mut parts = r.split('/');
                matches!((parts.next(), parts.next(), parts.next()), (Some(o), Some(n), None)
                    if safe_word(o, 100, b".") && safe_word(n, 100, b"."))
            })
        };
        let github = matches!(self.target, Target::GithubSecret | Target::GithubEnvSecret);
        if github && self.name.to_ascii_uppercase().starts_with("GITHUB_") {
            // GitHub refuses these for repository, organization and environment secrets alike.
            return Err("GitHub secret names cannot start with GITHUB_".into());
        }
        match self.target {
            Target::GithubSecret => match (&self.repo, &self.org) {
                (Some(_), None) if repo_ok(&self.repo) => {}
                (None, Some(o)) if safe_word(o, 100, b".") => {}
                _ => return Err("give either repo (owner/name) or org".into()),
            },
            Target::GithubEnvSecret => {
                if !repo_ok(&self.repo)
                    || !self
                        .environment
                        .as_deref()
                        .is_some_and(|e| safe_word(e, 255, b". "))
                {
                    return Err("give repo (owner/name) and environment".into());
                }
            }
            Target::CloudflareSecret => {
                if self
                    .worker
                    .as_deref()
                    .is_some_and(|w| !safe_word(w, 63, b""))
                {
                    return Err("the Worker name is not valid".into());
                }
                if self
                    .environment
                    .as_deref()
                    .is_some_and(|e| !safe_word(e, 63, b""))
                {
                    return Err("the Cloudflare environment name is not valid".into());
                }
            }
            Target::Keychain => {}
            Target::File => {
                let p = self.path.as_deref().unwrap_or_default();
                let rel = Path::new(p);
                if p.is_empty()
                    || p.len() > 512
                    || rel.is_absolute()
                    || !rel.components().all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err("give a path inside the project, like .env.local".into());
                }
                // Never into git's own folder (hooks, config) or a .gitignore, which Tamma
                // edits itself to keep the file out of commits. Case-insensitive file systems
                // (macOS, Windows) treat `.GIT` as `.git`.
                let gitty = |c: Component<'_>| {
                    let n = c.as_os_str().to_string_lossy().to_ascii_lowercase();
                    let n = n.trim_end_matches(['.', ' ']);
                    n == ".git" || n == ".gitignore"
                };
                if rel.components().any(gitty) {
                    return Err("a secret can't be written into .git or a .gitignore".into());
                }
            }
        }
        Ok(())
    }

    /// Non-secret metadata for cards and events.
    pub fn summary(&self) -> Value {
        json!({
            "target": self.target.as_str(),
            "name": self.name,
            "repo": self.repo,
            "org": self.org,
            "environment": self.environment,
            "worker": self.worker,
            "path": self.path,
            "action": self.target.action_key(),
        })
    }
}

/// Runs a CLI with the secret on stdin. Swappable for tests.
pub trait Runner: Send + Sync + std::fmt::Debug {
    /// Returns success and a short, already-scrubbed error description. `action` is the save's
    /// action id, recorded with the run.
    fn run(
        &self,
        action: &'static str,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        stdin: &SecretValue,
    ) -> std::io::Result<(bool, String)>;
}

/// A save that takes longer than this is stopped (the value is never left with a hung tool).
pub const RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(
        &self,
        action: &'static str,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        stdin: &SecretValue,
    ) -> std::io::Result<(bool, String)> {
        let mut cmd = Cmd::new(program);
        cmd.args(args)
            .act_as(action)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            // Never prompt: the value comes from stdin only.
            .env("GH_PROMPT_DISABLED", "1")
            .env("CI", "1");
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn()?;
        if let Some(mut pipe) = child.stdin.take() {
            // Closing the pipe right after tells the tool the value is complete.
            pipe.write_all(stdin.expose().as_bytes())?;
        }
        let reader = child.stderr.take().map(|mut e| {
            std::thread::spawn(move || {
                let mut buf = zeroize::Zeroizing::new(Vec::new());
                let _ = e.by_ref().take(64 * 1024).read_to_end(&mut buf);
                buf
            })
        });
        let deadline = std::time::Instant::now() + RUN_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let raw = reader.and_then(|r| r.join().ok()).unwrap_or_default();
        let text = zeroize::Zeroizing::new(String::from_utf8_lossy(&raw).into_owned());
        // Scrub the whole output first, only then shorten it.
        let err = tamma_secrets::guard::scrub(text.trim()).into_owned();
        let err: String = err.chars().take(300).collect();
        match status {
            Some(s) => Ok((s.success(), err)),
            None => Ok((false, "it did not finish in time".into())),
        }
    }
}

/// Everything a save needs besides the value.
pub struct Context<'a> {
    pub registry: &'a SecretRegistry,
    pub runner: &'a dyn Runner,
    pub project_root: Option<&'a Path>,
    /// The user approved adding the file to `.gitignore` (a separate action).
    pub add_to_gitignore: bool,
}

fn cli(
    ctx: &Context<'_>,
    action: &'static str,
    program: &str,
    label: &str,
    args: Vec<String>,
    value: &SecretValue,
) -> Result<Value, String> {
    match ctx
        .runner
        .run(action, program, &args, ctx.project_root, value)
    {
        Ok((true, _)) => Ok(json!({})),
        Ok((false, err)) if err.is_empty() => Err(format!("{label} did not save the secret")),
        Ok((false, err)) => Err(format!("{label} did not save the secret: {err}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("{label} is not installed on this computer"))
        }
        Err(_) => Err(format!("{label} could not be run")),
    }
}

/// Saves `value` to `dest`. Returns non-secret outcome details.
pub fn store(dest: &Destination, value: &SecretValue, ctx: &Context<'_>) -> Result<Value, String> {
    dest.validate()?;
    let name = dest.name.clone();
    match dest.target {
        Target::GithubSecret => {
            let mut args = vec!["secret".into(), "set".into(), name];
            match (&dest.repo, &dest.org) {
                (Some(r), _) => args.extend(["--repo".into(), r.clone()]),
                (None, Some(o)) => args.extend(["--org".into(), o.clone()]),
                _ => return Err("give either repo or org".into()),
            }
            cli(
                ctx,
                dest.target.action_key(),
                "gh",
                "The GitHub CLI",
                args,
                value,
            )
        }
        Target::GithubEnvSecret => {
            let args = vec![
                "secret".into(),
                "set".into(),
                name,
                "--repo".into(),
                dest.repo.clone().unwrap_or_default(),
                "--env".into(),
                dest.environment.clone().unwrap_or_default(),
            ];
            cli(
                ctx,
                dest.target.action_key(),
                "gh",
                "The GitHub CLI",
                args,
                value,
            )
        }
        Target::CloudflareSecret => {
            let mut args = vec!["secret".into(), "put".into(), name];
            if let Some(w) = &dest.worker {
                args.extend(["--name".into(), w.clone()]);
            }
            if let Some(e) = &dest.environment {
                args.extend(["--env".into(), e.clone()]);
            }
            cli(
                ctx,
                dest.target.action_key(),
                "wrangler",
                "Wrangler",
                args,
                value,
            )
        }
        Target::Keychain => {
            let reference = ctx
                .registry
                .store(&format!("user.{name}"), value)
                .map_err(|e| e.message)?;
            Ok(json!({"reference": reference}))
        }
        Target::File => {
            let root = ctx
                .project_root
                .ok_or("this agent is not working in a project folder")?;
            let rel = dest.path.as_deref().unwrap_or_default();
            write_project_file(root, rel, &name, value, ctx.add_to_gitignore)?;
            Ok(json!({}))
        }
    }
}

/// Checks a project file target before a card is shown: inside the project, no symlinks, and
/// whether git ignores it. Returns `Ok(ignored)`.
pub fn check_project_file(root: &Path, rel: &str) -> Result<bool, String> {
    let (root, path) = resolve_inside(root, rel)?;
    Ok(git_ignores(&root, &path))
}

/// Canonical root and the target path, refusing anything outside the project or through a
/// symlink at any component.
fn resolve_inside(root: &Path, rel: &str) -> Result<(PathBuf, PathBuf), String> {
    let root = tamma_core::paths::canonicalize(root)
        .map_err(|_| "the project folder is not available".to_owned())?;
    let relp = Path::new(rel);
    if rel.is_empty()
        || relp.is_absolute()
        || !relp.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return Err("the file must be inside the project".into());
    }
    let mut cur = root.clone();
    for c in relp.components() {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err("the file path goes through a link; Tamma will not write there".into())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("the file path could not be checked".into()),
        }
    }
    let parent = cur
        .parent()
        .ok_or_else(|| "the file must be inside the project".to_owned())?;
    let canon_parent = tamma_core::paths::canonicalize(parent)
        .map_err(|_| "the folder for that file does not exist".to_owned())?;
    if !canon_parent.starts_with(&root) {
        return Err("the file must be inside the project".into());
    }
    if cur.is_dir() {
        return Err("that path is a folder".into());
    }
    Ok((root, cur))
}

fn git_ignores(root: &Path, path: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    tamma_git::Git::system().is_ok_and(|git| {
        // `check-ignore` refuses the runner's literal pathspecs; `./` keeps a leading `:` plain.
        git.cmd(root)
            .env("GIT_LITERAL_PATHSPECS", "0")
            .args(["check-ignore", "-q", "--"])
            .arg(Path::new(".").join(rel))
            .run_allow_fail()
            .is_ok_and(|o| o.success())
    })
}

fn quote(value: &str) -> Result<String, String> {
    if value.contains('\n') || value.contains('\r') {
        return Err("a value with line breaks cannot be saved to a file".into());
    }
    let plain = value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-./:@+=,%".contains(&b));
    if plain {
        return Ok(value.to_owned());
    }
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$")
            .replace('`', "\\`")
    ))
}

/// Merges `NAME=value` into existing text, keeping every other line as it is.
fn merged(existing: &str, name: &str, line: &str) -> zeroize::Zeroizing<String> {
    let mut replaced = false;
    let mut out: Vec<&str> = Vec::new();
    for l in existing.lines() {
        let t = l.trim_start();
        let t = t.strip_prefix("export ").unwrap_or(t);
        let key = t.split('=').next().unwrap_or("").trim();
        if key == name && t.contains('=') {
            if !replaced {
                out.push(line);
                replaced = true;
            }
        } else {
            out.push(l);
        }
    }
    if !replaced {
        out.push(line);
    }
    let mut body = zeroize::Zeroizing::new(out.join("\n"));
    body.push('\n');
    body
}

fn gitignore_with(existing: &str, rel: &Path) -> Option<String> {
    let line = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
    if existing.lines().any(|l| l.trim() == line) {
        return None;
    }
    let mut out = existing.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&line);
    out.push('\n');
    Some(out)
}

/// File access relative to directory handles opened without following links, so swapping a
/// folder for a link while Tamma checks the file (or while `git` runs) cannot redirect the write.
#[cfg(unix)]
mod nofollow {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    use std::path::Path;

    use rustix::fs::{AtFlags, Mode, OFlags, CWD};

    const DIR: OFlags = OFlags::DIRECTORY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
        .union(OFlags::RDONLY);

    /// Opens `root`, then each of `dirs` beneath it, refusing a link at every step.
    pub fn open_dirs(root: &Path, dirs: &[&std::ffi::OsStr]) -> std::io::Result<OwnedFd> {
        let mut fd = rustix::fs::openat(CWD, root, DIR, Mode::empty())?;
        for d in dirs {
            fd = rustix::fs::openat(&fd, *d, DIR, Mode::empty())?;
        }
        Ok(fd)
    }

    /// Whether `path` still names the directory `fd` was opened on.
    pub fn same_dir(fd: &OwnedFd, path: &Path) -> bool {
        match (rustix::fs::fstat(fd), rustix::fs::lstat(path)) {
            (Ok(a), Ok(b)) => a.st_dev == b.st_dev && a.st_ino == b.st_ino,
            _ => false,
        }
    }

    pub fn read(dir: &OwnedFd, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        match rustix::fs::openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                let mut f = std::fs::File::from(fd);
                let mut buf = Vec::new();
                std::io::Read::read_to_end(&mut f, &mut buf)?;
                Ok(Some(buf))
            }
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Puts back what `<name>` held before (`None`: nothing to undo, `Some(None)`: remove it).
    pub fn restore(dir: &OwnedFd, name: &str, before: Option<Option<Vec<u8>>>) {
        match before {
            None => {}
            Some(None) => {
                let _ = rustix::fs::unlinkat(dir, name, AtFlags::empty());
            }
            Some(Some(bytes)) => {
                let _ = write(dir, name, &bytes, 0o644);
            }
        }
    }

    /// Writes `bytes` to `<name>` atomically (temp file + rename in the same directory).
    pub fn write(dir: &OwnedFd, name: &str, bytes: &[u8], mode: u32) -> std::io::Result<()> {
        let tmp = format!(".tamma-{}.tmp", uuid::Uuid::new_v4().simple());
        let result = (|| -> std::io::Result<()> {
            let fd = rustix::fs::openat(
                dir,
                tmp.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(mode as _),
            )?;
            let mut f = std::fs::File::from(fd);
            f.write_all(bytes)?;
            f.sync_all()?;
            rustix::fs::renameat(dir, tmp.as_str(), dir, name)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = rustix::fs::unlinkat(dir, tmp.as_str(), AtFlags::empty());
        }
        result
    }
}

/// Merges `NAME=value` into a git-ignored project file: owner-only (0600), atomic rename,
/// other lines kept as they are, nothing echoed.
pub fn write_project_file(
    root: &Path,
    rel: &str,
    name: &str,
    value: &SecretValue,
    add_ignore: bool,
) -> Result<PathBuf, String> {
    let (root, path) = resolve_inside(root, rel)?;
    let line = zeroize::Zeroizing::new(format!("{name}={}", quote(value.expose())?));
    let rel_path = path
        .strip_prefix(&root)
        .map_err(|_| "the file must be inside the project".to_owned())?
        .to_path_buf();
    let file_name = rel_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the file name is not valid")?
        .to_owned();
    // Fingerprint first: even a crash mid-write leaves nothing the guards don't know about.
    tamma_secrets::guard::remember_secret_path(&path.to_string_lossy());
    #[cfg(unix)]
    {
        let dirs: Vec<&std::ffi::OsStr> = rel_path
            .parent()
            .map(|p| p.components().map(|c| c.as_os_str()).collect())
            .unwrap_or_default();
        let link = |_| "the file path goes through a link; Tamma will not write there".to_owned();
        let root_fd = nofollow::open_dirs(&root, &[]).map_err(link)?;
        let dir_fd = nofollow::open_dirs(&root, &dirs).map_err(link)?;
        let parent = path.parent().ok_or("no parent folder")?;
        // What `.gitignore` held before Tamma touched it (`Some(None)`: it did not exist).
        let mut gitignore_before: Option<Option<Vec<u8>>> = None;
        if !git_ignores(&root, &path) {
            if !add_ignore {
                return Err(format!(
                    "{rel} is not ignored by git, so the secret could be committed. Add it to .gitignore first."
                ));
            }
            let original = nofollow::read(&root_fd, ".gitignore").map_err(|_| {
                ".gitignore is a link or can't be read; Tamma will not change it".to_owned()
            })?;
            let existing = String::from_utf8(original.clone().unwrap_or_default())
                .map_err(|_| ".gitignore is not text".to_owned())?;
            if let Some(updated) = gitignore_with(&existing, &rel_path) {
                nofollow::write(&root_fd, ".gitignore", updated.as_bytes(), 0o644)
                    .map_err(|_| "could not update .gitignore".to_owned())?;
                gitignore_before = Some(original);
            }
            if !git_ignores(&root, &path) {
                nofollow::restore(&root_fd, ".gitignore", gitignore_before.take());
                return Err(format!("{rel} is still not ignored by git"));
            }
        }
        // Re-check after `git` ran: the folders must still be the ones that were checked.
        if !nofollow::same_dir(&root_fd, &root) || !nofollow::same_dir(&dir_fd, parent) {
            nofollow::restore(&root_fd, ".gitignore", gitignore_before.take());
            return Err("the project folder changed while saving; nothing was written".into());
        }
        let existing = match nofollow::read(&dir_fd, &file_name) {
            Ok(b) => b.unwrap_or_default(),
            Err(_) => return Err("the existing file is a link or can't be read".into()),
        };
        let existing = zeroize::Zeroizing::new(
            String::from_utf8(existing).map_err(|_| "the existing file is not text".to_owned())?,
        );
        let body = merged(&existing, name, &line);
        nofollow::write(&dir_fd, &file_name, body.as_bytes(), 0o600)
            .map_err(|_| "the file could not be written".to_owned())?;
        Ok(path)
    }
    #[cfg(windows)]
    {
        let dirs: Vec<&std::ffi::OsStr> = rel_path
            .parent()
            .map(|p| p.components().map(|c| c.as_os_str()).collect())
            .unwrap_or_default();
        let link = |_| "the file path goes through a link; Tamma will not write there".to_owned();
        // Held open (without delete sharing) for the whole save: the folders can't be renamed,
        // removed or swapped for a link while git runs.
        let _pins = pinned::pin_dirs(&root, &dirs).map_err(link)?;
        let parent = path.parent().ok_or("no parent folder")?;
        let gi = root.join(".gitignore");
        let mut gitignore_before: Option<Option<Vec<u8>>> = None;
        if !git_ignores(&root, &path) {
            if !add_ignore {
                return Err(format!(
                    "{rel} is not ignored by git, so the secret could be committed. Add it to .gitignore first."
                ));
            }
            let original = pinned::read(&gi).map_err(|_| {
                ".gitignore is a link or can't be read; Tamma will not change it".to_owned()
            })?;
            let existing = String::from_utf8(original.clone().unwrap_or_default())
                .map_err(|_| ".gitignore is not text".to_owned())?;
            if let Some(updated) = gitignore_with(&existing, &rel_path) {
                pinned::write(&root, &gi, updated.as_bytes(), false)
                    .map_err(|_| "could not update .gitignore".to_owned())?;
                gitignore_before = Some(original);
            }
            if !git_ignores(&root, &path) {
                pinned::restore(&root, &gi, gitignore_before.take());
                return Err(format!("{rel} is still not ignored by git"));
            }
        }
        // Re-check after `git` ran.
        let still = resolve_inside(&root, rel).map(|(_, again)| again == path);
        if still != Ok(true) || pinned::pin_dirs(&root, &dirs).is_err() {
            pinned::restore(&root, &gi, gitignore_before.take());
            return Err("the project folder changed while saving; nothing was written".into());
        }
        let existing = pinned::read(&path)
            .map_err(|_| "the existing file is a link or can't be read".to_owned())?
            .unwrap_or_default();
        let existing = zeroize::Zeroizing::new(
            String::from_utf8(existing).map_err(|_| "the existing file is not text".to_owned())?,
        );
        let body = merged(&existing, name, &line);
        let _ = (parent, &file_name);
        pinned::write(&root, &path, body.as_bytes(), true)
            .map_err(|_| "the file could not be written".to_owned())?;
        Ok(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (add_ignore, line, file_name);
        Err("saving to a project file is not available on this system".into())
    }
}

/// Windows: open without following reparse points (links, junctions), refuse any that is one,
/// keep folders pinned while saving, and write through handles.
#[cfg(windows)]
mod pinned {
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::Path;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_WRITE: u32 = 0x2;

    fn not_reparse(f: &File) -> std::io::Result<()> {
        if f.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other("reparse point"));
        }
        Ok(())
    }

    fn open_dir(p: &Path) -> std::io::Result<File> {
        let f = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)?;
        not_reparse(&f)?;
        if !f.metadata()?.is_dir() {
            return Err(std::io::Error::other("not a folder"));
        }
        Ok(f)
    }

    /// Opens the root and each folder below it; none may be a reparse point. The handles
    /// deny delete sharing, so the folders stay put while they are held.
    pub fn pin_dirs(root: &Path, dirs: &[&std::ffi::OsStr]) -> std::io::Result<Vec<File>> {
        let mut out = vec![open_dir(root)?];
        let mut cur = root.to_path_buf();
        for d in dirs {
            cur.push(d);
            out.push(open_dir(&cur)?);
        }
        Ok(out)
    }

    /// Reads a file through a handle that does not follow reparse points.
    pub fn read(p: &Path) -> std::io::Result<Option<Vec<u8>>> {
        match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)
        {
            Ok(mut f) => {
                not_reparse(&f)?;
                let mut buf = Vec::new();
                f.read_to_end(&mut buf)?;
                Ok(Some(buf))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes through a new handle (temp file in the same pinned folder), then renames it
    /// over `p`. `owner_only` sets an explicit owner-only DACL before any data is written.
    pub fn write(_root: &Path, p: &Path, bytes: &[u8], owner_only: bool) -> std::io::Result<()> {
        if let Ok(existing) = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(p)
        {
            not_reparse(&existing)?;
        }
        let dir = p
            .parent()
            .ok_or_else(|| std::io::Error::other("no folder"))?;
        let tmp = dir.join(format!(".tamma-{}.tmp", uuid::Uuid::new_v4().simple()));
        let result = (|| -> std::io::Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&tmp)?;
            if owner_only {
                tamma_connectors::vault::restrict_owner_only(&tmp, false)?;
            }
            f.write_all(bytes)?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, p)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Puts back what `p` held before (`None`: nothing to undo, `Some(None)`: remove it).
    pub fn restore(root: &Path, p: &Path, before: Option<Option<Vec<u8>>>) {
        match before {
            None => {}
            Some(None) => {
                let _ = std::fs::remove_file(p);
            }
            Some(Some(bytes)) => {
                let _ = write(root, p, &bytes, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let ok = Cmd::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success();
        assert!(ok);
        dir
    }

    fn v(s: &str) -> SecretValue {
        SecretValue::new(s).unwrap()
    }

    #[test]
    fn refuses_a_file_git_does_not_ignore_unless_approved() {
        let repo = git_repo();
        let err = write_project_file(
            repo.path(),
            ".env.local",
            "API_KEY",
            &v("file-marker-0001"),
            false,
        )
        .unwrap_err();
        assert!(err.contains("not ignored"));
        assert!(!repo.path().join(".env.local").exists());
        assert!(!check_project_file(repo.path(), ".env.local").unwrap());
        // The separate, approved action adds it to .gitignore first.
        write_project_file(
            repo.path(),
            ".env.local",
            "API_KEY",
            &v("file-marker-0001"),
            true,
        )
        .unwrap();
        let gi = std::fs::read_to_string(repo.path().join(".gitignore")).unwrap();
        assert!(gi.contains("/.env.local"));
        assert!(check_project_file(repo.path(), ".env.local").unwrap());
    }

    #[test]
    fn refuses_outside_the_project_and_through_links() {
        let repo = git_repo();
        std::fs::write(repo.path().join(".gitignore"), "*.env\n.env*\n").unwrap();
        assert!(
            write_project_file(repo.path(), "../x.env", "A", &v("file-marker-0002"), false)
                .is_err()
        );
        assert!(write_project_file(
            repo.path(),
            "/tmp/x.env",
            "A",
            &v("file-marker-0002"),
            false
        )
        .is_err());
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), repo.path().join("linked")).unwrap();
            let err = write_project_file(
                repo.path(),
                "linked/.env",
                "A",
                &v("file-marker-0002"),
                false,
            )
            .unwrap_err();
            assert!(err.contains("link"));
            std::os::unix::fs::symlink(outside.path().join("t"), repo.path().join(".env")).unwrap();
            assert!(
                write_project_file(repo.path(), ".env", "A", &v("file-marker-0002"), false)
                    .is_err()
            );
            assert!(!outside.path().join("t").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_mid_save_is_detected_and_never_followed() {
        let repo = git_repo();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(repo.path().join("conf")).unwrap();
        let root = tamma_core::paths::canonicalize(repo.path()).unwrap();
        let fd = nofollow::open_dirs(&root, &[std::ffi::OsStr::new("conf")]).unwrap();
        assert!(nofollow::same_dir(&fd, &root.join("conf")));
        // The race: the folder is swapped for a link while git runs.
        std::fs::rename(root.join("conf"), root.join("conf.bak")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("conf")).unwrap();
        assert!(
            !nofollow::same_dir(&fd, &root.join("conf")),
            "the swap is noticed"
        );
        // Writes through the held handle stay in the original folder, never the link target.
        nofollow::write(&fd, ".env", b"A=1\n", 0o600).unwrap();
        assert!(root.join("conf.bak/.env").exists());
        assert!(!outside.path().join(".env").exists());
        // Opening through the link is refused outright.
        assert!(nofollow::open_dirs(&root, &[std::ffi::OsStr::new("conf")]).is_err());
        // A file that is itself a link is not read or replaced through.
        std::os::unix::fs::symlink(outside.path().join("t"), root.join("conf.bak/.env.local"))
            .unwrap();
        let held = nofollow::open_dirs(&root, &[std::ffi::OsStr::new("conf.bak")]).unwrap();
        assert!(nofollow::read(&held, ".env.local").is_err());
    }

    #[test]
    fn a_gitignore_edit_that_does_not_take_effect_is_rolled_back() {
        let repo = git_repo();
        std::fs::write(repo.path().join(".gitignore"), "keep\n").unwrap();
        std::fs::create_dir(repo.path().join("conf")).unwrap();
        // A nested rule un-ignores the file, so Tamma's added line can't take effect.
        std::fs::write(repo.path().join("conf/.gitignore"), "!.env\n").unwrap();
        let err = write_project_file(
            repo.path(),
            "conf/.env",
            "A",
            &v("rollback-marker-0001"),
            true,
        )
        .unwrap_err();
        assert!(err.contains("still not ignored"));
        assert_eq!(
            std::fs::read_to_string(repo.path().join(".gitignore")).unwrap(),
            "keep\n"
        );
        assert!(!repo.path().join("conf/.env").exists());
    }

    #[test]
    fn merges_without_clobbering_and_is_owner_only() {
        let repo = git_repo();
        std::fs::write(repo.path().join(".gitignore"), ".env\n").unwrap();
        let p = repo.path().join(".env");
        std::fs::write(&p, "# keep me\nOTHER=1\nexport API_KEY=old\nLAST=x\n").unwrap();
        write_project_file(
            repo.path(),
            ".env",
            "API_KEY",
            &v("file-marker 0003"),
            false,
        )
        .unwrap();
        let body = std::fs::read_to_string(&p).unwrap();
        assert_eq!(
            body,
            "# keep me\nOTHER=1\nAPI_KEY=\"file-marker 0003\"\nLAST=x\n"
        );
        write_project_file(
            repo.path(),
            ".env",
            "NEW_ONE",
            &v("file-marker-0004"),
            false,
        )
        .unwrap();
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(body.ends_with("LAST=x\nNEW_ONE=file-marker-0004\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(tamma_secrets::guard::is_secret_file(&p.to_string_lossy()));
        assert!(write_project_file(repo.path(), ".env", "A", &v("two\nlines-xx"), false).is_err());
    }

    #[test]
    fn destinations_validate() {
        let d = |t: Target| Destination {
            target: t,
            name: "API_TOKEN".into(),
            repo: None,
            org: None,
            environment: None,
            worker: None,
            path: None,
        };
        assert!(d(Target::GithubSecret).validate().is_err());
        let mut g = d(Target::GithubSecret);
        g.repo = Some("acme/app".into());
        assert!(g.validate().is_ok());
        g.repo = Some("--evil/x".into());
        assert!(g.validate().is_err());
        let mut g = d(Target::GithubSecret);
        g.name = "GITHUB_TOKEN".into();
        g.org = Some("acme".into());
        assert!(g.validate().is_err());
        let mut e = d(Target::GithubEnvSecret);
        e.repo = Some("acme/app".into());
        e.environment = Some("production".into());
        assert!(e.validate().is_ok());
        assert!(d(Target::CloudflareSecret).validate().is_ok());
        let mut bad = d(Target::Keychain);
        bad.name = "has space".into();
        assert!(bad.validate().is_err());
        let mut f = d(Target::File);
        f.path = Some("../up".into());
        assert!(f.validate().is_err());
        for p in [
            ".git/config",
            ".git/hooks/pre-commit",
            "sub/.git/config",
            ".GIT/config",
            ".git./config",
            ".gitignore",
            "sub/.GitIgnore",
        ] {
            f.path = Some(p.into());
            assert!(f.validate().is_err(), "{p}");
        }
        for p in [
            ".env.local",
            ".github/env",
            "config/.gitkeep.env",
            ".gitignored/x",
        ] {
            f.path = Some(p.into());
            assert!(f.validate().is_ok(), "{p}");
        }
        let mut e = d(Target::GithubEnvSecret);
        e.repo = Some("acme/app".into());
        e.environment = Some("production".into());
        e.name = "github_token".into();
        assert!(e.validate().is_err(), "GITHUB_ names are GitHub's own");
    }
}
