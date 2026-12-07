//! The project's hooks, and what changed in their setup during an agent's run
//! (`git-commit-push`).
//!
//! Hooks run code from the project: their own programs, and the tools, configs and scripts
//! those run, over files the agent wrote. So Tamma never runs them for an agent without the
//! person's OK (`repo.commit.hooks_changed`) until a verified sandbox exists. What [`check`]
//! finds only shapes that question: whether any hook would run, which setup files changed in
//! this run (by name, for the person's card on this computer only), and a digest an answer
//! covers.
//!
//! "Changed" is decided by content against:
//!
//! * the run's base commit, for setup files (`.husky/**`, `lefthook*`, `.pre-commit-config.yaml`,
//!   lint-staged and simple-git-hooks configs, `package.json`, lockfiles, and the files of a
//!   hooks folder inside the checkout), tracked or not, ignored or not;
//! * the [`HookBaseline`] recorded when the agent's checkout was made, for the hook programs
//!   git runs that aren't tracked (else the same folder in the original checkout, when that is
//!   a different folder).
//!
//! A different hooks folder from the baseline's, a setup file that is a link (or under one),
//! and anything that can't be checked count as changed (fail closed). Links are never
//! followed: a link counts by where it points. Files with secret names are never read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::runner::{split_nul, Git};

/// Lockfiles: hooks run tools from `node_modules`, which these pin.
const LOCKFILES: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

/// Largest setup file compared (a bigger one counts as changed).
const MAX_SETUP_BYTES: u64 = 64 * 1024 * 1024;

/// How deep the hooks folder is read: its files, and one folder down (husky's `_/h`). A
/// folder deeper than that can't be checked.
const MAX_HOOK_DEPTH: usize = 2;

/// Most entries read from the hooks folder; past it, the rest can't be checked.
const MAX_HOOK_ENTRIES: usize = 2_000;

/// What something that can't be checked holds: it never compares equal (see [`same`]).
const UNVERIFIABLE: &str = "unverifiable";

/// The hook programs in a checkout's hooks folder when its agent's run began, with the commit
/// it began at. Local only (kept in the threads database).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookBaseline {
    /// `HEAD` when the checkout was made.
    pub base: Option<String>,
    /// The hooks folder git used then.
    pub hooks_dir: Option<String>,
    /// Hook name → digest.
    pub hooks: BTreeMap<String, String>,
    /// Verified managed pre-commit form. Retains only the user's digest for a chained hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_pre_commit: Option<String>,
    /// The checkout's git folders and guarded settings ([`crate::repo_guard`]).
    #[serde(default)]
    pub repo: Option<crate::repo_guard::RepoState>,
}

/// What [`check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCheck {
    /// A hook program is in the folder git runs hooks from.
    pub present: bool,
    /// Setup files that changed in this run or can't be checked, by name. Local only.
    pub changed: Vec<String>,
    /// The hook programs and setup as they are now: an answer about running them covers
    /// exactly this.
    pub digest: String,
}

/// The folder git runs hooks from in `checkout` (absolute).
pub fn hooks_dir(git: &Git, checkout: &Path) -> Result<PathBuf> {
    let out = git
        .cmd(checkout)
        .args(["rev-parse", "--git-path", "hooks"])
        .run()?;
    let raw = PathBuf::from(out.text());
    let dir = if raw.is_absolute() {
        raw
    } else {
        tamma_core::paths::canonicalize(checkout)?.join(raw)
    };
    Ok(dir)
}

/// The repository's git folders for `checkout` (its own and the common one, absolute): the
/// places besides the checkout that hook programs may live in.
pub fn git_dirs(git: &Git, checkout: &Path) -> Result<Vec<PathBuf>> {
    let out = git
        .cmd(checkout)
        .args(["rev-parse", "--absolute-git-dir", "--git-common-dir"])
        .run()?;
    let mut dirs = Vec::new();
    for line in out.text().lines().filter(|l| !l.is_empty()) {
        let raw = PathBuf::from(line);
        let dir = if raw.is_absolute() {
            raw
        } else {
            checkout.join(raw)
        };
        dirs.push(tamma_core::paths::canonicalize(&dir).unwrap_or(dir));
    }
    dirs.dedup();
    Ok(dirs)
}

/// The hook programs in `dir`: every entry but `*.sample` and dot files, by name, with a digest
/// of its content and whether it may be run. A missing folder has none. Links are never
/// followed; a folder is read [`MAX_HOOK_DEPTH`] deep and [`MAX_HOOK_ENTRIES`] wide at most.
#[derive(Default)]
struct HookFiles {
    digests: BTreeMap<String, String>,
    managed_pre_commit: Option<String>,
}

const MANAGED_ONLY: &str = "managed";

fn hook_files(
    checkout: &Path,
    dir: &Path,
    git_dirs: &[PathBuf],
    cli: Option<&crate::secret_hook::BundledCli>,
) -> HookFiles {
    fn walk(
        dir: &Path,
        prefix: &str,
        depth: usize,
        budget: &mut usize,
        trusted: Option<(&crate::secret_hook::BundledCli, &[&Path])>,
        out: &mut HookFiles,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if *budget == 0 {
                out.digests
                    .insert(format!("{prefix}…"), UNVERIFIABLE.into());
                return;
            }
            *budget -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sample") || name.starts_with('.') {
                continue;
            }
            let key = format!("{prefix}{name}");
            match entry.file_type() {
                // Husky's own runner files live one level down (`_/h`): compare those too.
                Ok(t) if t.is_dir() => {
                    if depth + 1 < MAX_HOOK_DEPTH {
                        walk(
                            &entry.path(),
                            &format!("{key}/"),
                            depth + 1,
                            budget,
                            None,
                            out,
                        );
                    } else {
                        out.digests.insert(key, UNVERIFIABLE.into());
                    }
                }
                _ => {
                    let pre_commit = trusted.filter(|_| key == "pre-commit");
                    let (digest, managed) = file_digest(&entry.path(), pre_commit)
                        .unwrap_or_else(|| (unreadable(), None));
                    if managed.is_some() {
                        out.managed_pre_commit = managed;
                    }
                    out.digests.insert(key, digest);
                }
            }
        }
    }
    // Inspect the path before read_dir. A symlink in the path means the
    // hook setup requires approval, with a digest of the link alone.
    let (mut path, tail) = match dir.strip_prefix(checkout) {
        Ok(tail) => (checkout.to_path_buf(), tail),
        Err(_) => (PathBuf::new(), dir),
    };
    for part in tail.components() {
        path.push(part);
        if matches!(
            part,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        let digest = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => continue,
            Ok(meta) if meta.is_symlink() => link_digest(&path).unwrap_or_else(unreadable),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return HookFiles::default(),
            _ => unreadable(),
        };
        return HookFiles {
            digests: BTreeMap::from([(String::new(), digest)]),
            ..HookFiles::default()
        };
    }
    let mut out = HookFiles::default();
    let mut budget = MAX_HOOK_ENTRIES;
    let excluded: Vec<_> = std::iter::once(checkout)
        .chain(git_dirs.iter().map(PathBuf::as_path))
        .collect();
    let trusted = cli
        .filter(|_| {
            git_dirs
                .last()
                .is_some_and(|common| dir == common.join("hooks"))
        })
        .map(|cli| (cli, excluded.as_slice()));
    walk(&path, "", 0, &mut budget, trusted, &mut out);
    out
}

/// What something that couldn't be read holds.
fn unreadable() -> String {
    UNVERIFIABLE.into()
}

/// Whether two digests show the same content: something that can't be checked never does.
fn same(a: Option<&str>, b: Option<&str>) -> bool {
    a == b && a != Some(UNVERIFIABLE)
}

/// A secret file name: never opened.
fn secret_name(path: &Path) -> bool {
    tamma_sensitive_paths::is_secret_path(path)
}

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// Line endings don't count (a Windows checkout writes CRLF for an LF blob).
fn text_digest(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    sha(&out)
}

fn link_digest(path: &Path) -> Option<String> {
    let target = std::fs::read_link(path).ok()?;
    Some(format!("link:{}", sha(target.to_string_lossy().as_bytes())))
}

/// A hook program's digest. A link counts by where it points (never what is there); a secret
/// file name is never opened.
fn file_digest(
    path: &Path,
    trusted: Option<(&crate::secret_hook::BundledCli, &[&Path])>,
) -> Option<(String, Option<String>)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return link_digest(path).map(|d| (d, None));
    }
    if !meta.is_file() || meta.len() > MAX_SETUP_BYTES || secret_name(path) {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let with_mode = |bytes: &[u8]| format!("{}{}", text_digest(bytes), exec_mark(&meta));
    let raw = with_mode(&bytes);
    let managed = trusted
        .filter(|_| crate::secret_hook::executable_hook(&meta))
        .and_then(|(cli, excluded)| cli.recognize(&bytes, excluded))
        .map(|kind| match kind {
            crate::secret_hook::ManagedHook::Created => MANAGED_ONLY.into(),
            crate::secret_hook::ManagedHook::Chained(range) => {
                let mut user = bytes;
                user.drain(range);
                with_mode(&user)
            }
        });
    Some((raw, managed))
}

#[cfg(unix)]
fn exec_mark(meta: &std::fs::Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        ":x"
    } else {
        ""
    }
}

#[cfg(not(unix))]
fn exec_mark(_meta: &std::fs::Metadata) -> &'static str {
    ""
}

/// Whether `path` (relative to the checkout's top) is part of the hook setup.
fn is_setup_path(path: &str, hooks_rel: Option<&str>) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.starts_with(".husky/")
        || hooks_rel.is_some_and(|h| !h.is_empty() && path.starts_with(&format!("{h}/")))
        || (name.starts_with("lefthook")
            && [".yml", ".yaml", ".json", ".jsonc", ".toml"]
                .iter()
                .any(|e| name.ends_with(e)))
        || path.split('/').any(|c| c.starts_with(".lefthook"))
        || name == ".pre-commit-config.yaml"
        || name == ".pre-commit-config.yml"
        || name.starts_with(".lintstagedrc")
        || name.starts_with("lint-staged.config.")
        || name.starts_with(".simple-git-hooks")
        || name.starts_with("simple-git-hooks.")
        || name == "package.json"
        || LOCKFILES.contains(&name)
}

/// A setup file as it is in the checkout now (`None`: not there).
fn digest_now(checkout: &Path, path: &str) -> Option<String> {
    // A folder on the way that is a link: the file is wherever that points (never followed).
    let mut at = checkout.to_path_buf();
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        at.push(part);
        let meta = std::fs::symlink_metadata(&at).ok()?;
        if meta.file_type().is_symlink() {
            return link_digest(&at);
        }
        if !meta.is_dir() {
            return None;
        }
    }
    let full = checkout.join(path);
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if meta.file_type().is_symlink() {
        return link_digest(&full);
    }
    if !meta.is_file() || meta.len() > MAX_SETUP_BYTES || secret_name(&full) {
        return Some(unreadable());
    }
    match std::fs::read(&full) {
        Ok(bytes) => Some(text_digest(&bytes)),
        Err(_) => Some(unreadable()),
    }
}

/// A setup file as it is in `base` (`None`: not there).
fn digest_base(git: &Git, checkout: &Path, base: &str, path: &str) -> Result<Option<String>> {
    let out = git
        .cmd(checkout)
        .args(["ls-tree", "-z", "--end-of-options", base, "--", path])
        .run()?;
    let Some(rec) = split_nul(&out.stdout).find(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let rec = String::from_utf8_lossy(rec);
    let meta = rec.split('\t').next().unwrap_or_default();
    let fields: Vec<&str> = meta.split(' ').collect();
    let (Some(mode), Some(oid)) = (fields.first(), fields.get(2)) else {
        return Ok(Some(unreadable()));
    };
    let blob = git.cmd(checkout).args(["cat-file", "blob", oid]).run()?;
    Ok(Some(if *mode == "120000" {
        format!(
            "link:{}",
            sha(String::from_utf8_lossy(&blob.stdout).as_bytes())
        )
    } else {
        text_digest(&blob.stdout)
    }))
}

fn list(git: &Git, checkout: &Path, args: &[&str]) -> Result<Vec<String>> {
    let out = git.cmd(checkout).args(args).run()?;
    Ok(split_nul(&out.stdout)
        .filter(|r| !r.is_empty())
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect())
}

/// What [`verify`] compares later: the hook programs in `checkout`'s hooks folder now, and
/// the commit it is at. Taken when an agent's checkout is made.
pub fn baseline(git: &Git, checkout: &Path) -> Result<HookBaseline> {
    baseline_with_cli(
        git,
        checkout,
        crate::secret_hook::BundledCli::current().as_ref(),
    )
}

fn baseline_with_cli(
    git: &Git,
    checkout: &Path,
    cli: Option<&crate::secret_hook::BundledCli>,
) -> Result<HookBaseline> {
    let checkout = &tamma_core::paths::canonicalize(checkout)?;
    let dir = hooks_dir(git, checkout)?;
    let hooks = hook_files(checkout, &dir, &git_dirs(git, checkout)?, cli);
    Ok(HookBaseline {
        base: crate::hygiene::head_commit(git, checkout)?,
        hooks_dir: Some(dir.to_string_lossy().into_owned()),
        hooks: hooks.digests,
        managed_pre_commit: hooks.managed_pre_commit,
        repo: Some(crate::repo_guard::snapshot(git, checkout)?),
    })
}

/// Setup files on disk that git doesn't list (ignored ones too): at the checkout's top, and
/// in `.husky` and `.lefthook*`. Links are listed without following them.
fn on_disk(top: &Path, hooks_rel: Option<&str>) -> BTreeSet<String> {
    fn walk(top: &Path, rel: &str, out: &mut BTreeSet<String>, budget: &mut usize) {
        let Ok(entries) = std::fs::read_dir(top.join(rel)) else {
            return;
        };
        for entry in entries.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let path = format!("{rel}/{}", entry.file_name().to_string_lossy());
            match entry.file_type() {
                Ok(t) if t.is_dir() => walk(top, &path, out, budget),
                _ => {
                    out.insert(path);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    let mut budget = 10_000;
    let Ok(entries) = std::fs::read_dir(top) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if dir && (name == ".husky" || name.starts_with(".lefthook")) {
            walk(top, &name, &mut out, &mut budget);
        } else if !dir && is_setup_path(&name, hooks_rel) {
            out.insert(name);
        }
    }
    out
}

/// What the hooks git would run in `checkout` are now, and what changed in their setup (see
/// the module docs). `original` is the person's own checkout the agent's was made from.
pub fn check(
    git: &Git,
    checkout: &Path,
    baseline: Option<&HookBaseline>,
    original: Option<&Path>,
) -> Result<HookCheck> {
    check_with_cli(
        git,
        checkout,
        baseline,
        original,
        crate::secret_hook::BundledCli::current().as_ref(),
    )
}

fn check_with_cli(
    git: &Git,
    checkout: &Path,
    baseline: Option<&HookBaseline>,
    original: Option<&Path>,
    cli: Option<&crate::secret_hook::BundledCli>,
) -> Result<HookCheck> {
    let top = tamma_core::paths::canonicalize(checkout)?;
    let dir = hooks_dir(git, &top)?;
    let dir_text = dir.to_string_lossy().into_owned();
    let now = hook_files(&top, &dir, &git_dirs(git, &top)?, cli);
    let hooks_rel = dir
        .strip_prefix(&top)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    // Name → what it holds now.
    let mut changed: BTreeMap<String, String> = BTreeMap::new();
    let mut state: BTreeMap<String, String> = BTreeMap::new();

    // A different hooks folder from the one recorded (or none recorded): changed.
    if baseline.and_then(|b| b.hooks_dir.as_deref()) != Some(dir_text.as_str()) {
        changed.insert("core.hooksPath".into(), sha(dir_text.as_bytes()));
    }

    // Setup files: tracked, untracked and ignored, against the base commit.
    let tracked: BTreeSet<String> = list(git, &top, &["ls-files", "-z", "--cached"])?
        .into_iter()
        .filter(|p| is_setup_path(p, hooks_rel.as_deref()))
        .collect();
    let mut paths: BTreeSet<String> = list(
        git,
        &top,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?
    .into_iter()
    .filter(|p| is_setup_path(p, hooks_rel.as_deref()))
    .collect();
    paths.extend(on_disk(&top, hooks_rel.as_deref()));
    // Untracked files in the hooks folder are hook programs, compared below.
    let in_hooks = |p: &str| {
        hooks_rel
            .as_deref()
            .is_some_and(|h| !h.is_empty() && p.starts_with(&format!("{h}/")))
    };
    paths.retain(|p| !in_hooks(p));
    paths.extend(tracked.iter().cloned());
    let base = baseline.and_then(|b| b.base.as_deref());
    if let Some(base) = base {
        for p in list(
            git,
            &top,
            &[
                "ls-tree",
                "-r",
                "-z",
                "--name-only",
                "--end-of-options",
                base,
            ],
        )? {
            if is_setup_path(&p, hooks_rel.as_deref()) {
                paths.insert(p);
            }
        }
    }
    for p in &paths {
        let current = digest_now(&top, p);
        let shown = current.clone().unwrap_or_else(|| "missing".into());
        state.insert(p.clone(), shown.clone());
        let link = current.as_deref().is_some_and(|d| d.starts_with("link:"));
        let differs = match base {
            Some(base) => !same(
                current.as_deref(),
                digest_base(git, &top, base, p)?.as_deref(),
            ),
            None => true,
        };
        if link || differs {
            changed.insert(p.clone(), shown);
        }
    }

    // The hook programs git runs that aren't tracked: against the baseline (which always
    // wins), else the original checkout's own folder.
    let shown = |name: &str| match &hooks_rel {
        _ if name.is_empty() => "core.hooksPath".into(),
        Some(rel) if !rel.is_empty() => format!("{rel}/{name}"),
        _ => format!("hooks/{name}"),
    };
    let recorded = baseline.filter(|b| b.hooks_dir.as_deref() == Some(dir_text.as_str()));
    let original_hooks = match (recorded, original) {
        (None, Some(o)) => {
            let o = tamma_core::paths::canonicalize(o)?;
            let other = hooks_dir(git, &o)?;
            if other != dir {
                Some(hook_files(&o, &other, &git_dirs(git, &o)?, cli))
            } else {
                None
            }
        }
        _ => None,
    };
    let before = recorded
        .map(|b| (&b.hooks, b.managed_pre_commit.as_deref()))
        .or_else(|| {
            original_hooks
                .as_ref()
                .map(|h| (&h.digests, h.managed_pre_commit.as_deref()))
        });
    for (name, digest) in &now.digests {
        state.insert(shown(name), digest.clone());
        if tracked.contains(&shown(name)) {
            continue;
        }
        let unchanged = !name.is_empty()
            && before.is_some_and(|(hooks, old_managed)| {
                let previous = hooks.get(name).map(String::as_str);
                same(previous, Some(digest))
                    || (name == "pre-commit"
                        && now.managed_pre_commit.as_deref().is_some_and(|new| {
                            Some(new) == old_managed
                                || if new == MANAGED_ONLY {
                                    previous.is_none()
                                } else {
                                    previous == Some(new)
                                }
                        }))
            });
        if !unchanged {
            changed.insert(shown(name), digest.clone());
        }
    }
    if before.is_some_and(|(hooks, _)| hooks.contains_key("pre-commit"))
        && !now.digests.contains_key("pre-commit")
        && !tracked.contains(&shown("pre-commit"))
    {
        changed.insert(shown("pre-commit"), "missing".into());
    }

    let mut all = format!("{dir_text}\0");
    for (name, digest) in state.iter().chain(changed.iter()) {
        all.push_str(name);
        all.push('\0');
        all.push_str(digest);
        all.push('\0');
    }
    Ok(HookCheck {
        present: !now.digests.is_empty(),
        changed: changed.into_keys().collect(),
        digest: sha(all.as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_plain_hook_in_a_git_checkout(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let git = Git::system()?;
        git.cmd(dir.path())
            .args(["init", "-q", "--template="])
            .run()?;
        let hooks = dir.path().join(".git").join("hooks");
        std::fs::create_dir_all(&hooks)?;
        std::fs::write(hooks.join("pre-commit"), b"#!/bin/sh\nexit 0\n")?;

        let recorded = baseline(&git, dir.path())?;
        assert!(recorded.hooks.contains_key("pre-commit"));
        assert!(check(&git, dir.path(), Some(&recorded), None)?.present);
        Ok(())
    }

    #[test]
    fn setup_paths() {
        for p in [
            ".husky/pre-commit",
            "lefthook.yml",
            "pkg/lefthook-local.yaml",
            ".lefthook/pre-commit/x.sh",
            ".pre-commit-config.yaml",
            ".lintstagedrc.json",
            "lint-staged.config.mjs",
            ".simple-git-hooks.cjs",
            "package.json",
            "apps/web/package.json",
            "pnpm-lock.yaml",
            "githooks/pre-commit",
        ] {
            assert!(is_setup_path(p, Some("githooks")), "{p}");
        }
        for p in ["src/main.rs", "README.md", "husky.md", "githooksx/a"] {
            assert!(!is_setup_path(p, Some("githooks")), "{p}");
        }
    }

    #[test]
    fn line_endings_do_not_count() {
        assert_eq!(text_digest(b"a\r\nb\r\n"), text_digest(b"a\nb\n"));
        assert_ne!(text_digest(b"a\nb\n"), text_digest(b"a\nc\n"));
    }

    #[test]
    fn managed_install_and_cli_moves_preserve_the_user_hook_baseline(
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        use crate::secret_hook::{self, BundledCli, InstallOutcome};

        let temp = tempfile::tempdir()?;
        let root = tamma_core::paths::canonicalize(temp.path())?;
        let repo = root.join("repo");
        std::fs::create_dir(&repo)?;
        let git = Git::system()?;
        git.cmd(&repo).args(["init", "-q", "--template="]).run()?;
        let bundled = |folder: &str| -> std::io::Result<PathBuf> {
            let dir = root.join(folder);
            std::fs::create_dir(&dir)?;
            let path = dir.join(if cfg!(windows) { "tamma.exe" } else { "tamma" });
            std::fs::write(&path, b"fixture")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
            }
            Ok(path)
        };
        let old_path = bundled("old")?;
        let new_path = bundled("new")?;
        let old = BundledCli::beside(&old_path).ok_or("old fixture was not recognized")?;
        let new = BundledCli::beside(&new_path).ok_or("new fixture was not recognized")?;

        for user in [None, Some(b"#!/bin/sh\necho lint\n".as_slice())] {
            let path = secret_hook::hook_path(&git, &repo)?;
            if let Some(bytes) = user {
                std::fs::write(&path, bytes)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
                }
            }
            let before = baseline_with_cli(&git, &repo, Some(&old))?;
            let InstallOutcome::Installed(record) =
                secret_hook::install(&git, &repo, &old_path, None)?
            else {
                return Err("fixture installation failed".into());
            };
            assert!(
                check_with_cli(&git, &repo, Some(&before), None, Some(&old))?
                    .changed
                    .is_empty()
            );
            let before_move = baseline_with_cli(&git, &repo, Some(&old))?;
            let InstallOutcome::Installed(record) =
                secret_hook::install(&git, &repo, &new_path, Some(&record))?
            else {
                return Err("fixture move failed".into());
            };
            assert!(
                check_with_cli(&git, &repo, Some(&before_move), None, Some(&new))?
                    .changed
                    .is_empty()
            );
            let clean = std::fs::read(&path)?;
            let mut edited = clean.clone();
            edited.extend(b"echo changed\n");
            std::fs::write(&path, edited)?;
            assert_eq!(
                check_with_cli(&git, &repo, Some(&before_move), None, Some(&new))?.changed,
                [".git/hooks/pre-commit"]
            );
            std::fs::write(&path, clean)?;
            secret_hook::remove(&record)?;
        }
        Ok(())
    }
}
