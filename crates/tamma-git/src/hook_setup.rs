//! The project's commit hooks, and whether an agent changed them (`git-commit-push`).
//!
//! Hooks belong to the person or their team, so Tamma runs them for an agent's commit as the
//! person's own `git commit` would, unless the agent changed the hook setup during its run.
//! "Changed" is decided by content against two references:
//!
//! * tracked setup files (`.husky/**`, `lefthook*`, `.pre-commit-config.yaml`, lint-staged and
//!   simple-git-hooks configs, `package.json`'s hook and dependency fields, lockfiles, and the
//!   files of a tracked hooks folder) against the run's base commit;
//! * the hook programs in the hooks folder that git actually runs (`git rev-parse --git-path
//!   hooks`, which follows `core.hooksPath` from every config scope) that aren't tracked:
//!   against the same folder in the original checkout when that is a different folder, else
//!   against the [`HookBaseline`] recorded when the agent's checkout was made.
//!
//! Anything that can't be checked against one of those counts as changed (fail closed).
//! Hook programs and config files are read to compare them; secret files never are. Names
//! found here stay on this computer: they go on the person's approval card and nowhere else.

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

/// `package.json` fields that set up hooks, or the tools and dependencies they run.
const PACKAGE_FIELDS: &[&str] = &[
    "scripts",
    "lint-staged",
    "simple-git-hooks",
    "husky",
    "gitHooks",
    "ghooks",
    "pre-commit",
    "precommit",
    "config",
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
    "overrides",
    "resolutions",
    "pnpm",
    "workspaces",
    "packageManager",
];

/// Largest setup file compared (a bigger one counts as changed).
const MAX_SETUP_BYTES: u64 = 64 * 1024 * 1024;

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
}

/// Whether the hooks may run as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookVerdict {
    /// No hook would run.
    NoHooks,
    /// Hooks would run, and nothing in their setup changed in this run.
    Unchanged,
    /// Hooks would run and their setup changed (or can't be checked): the files, by name,
    /// and a digest of what they hold now (an answer about them covers exactly that).
    Changed { files: Vec<String>, digest: String },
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
        checkout.join(raw)
    };
    Ok(std::fs::canonicalize(&dir).unwrap_or(dir))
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
        dirs.push(std::fs::canonicalize(&dir).unwrap_or(dir));
    }
    dirs.dedup();
    Ok(dirs)
}

/// The hook programs in `dir`: every entry but `*.sample`, by name, with a digest of its
/// content and whether it may be run. A missing folder has none.
fn hook_files(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sample") || name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            // Husky's own runner files live one level down (`_/h`): compare those too.
            for (sub, digest) in hook_files(&path) {
                out.insert(format!("{name}/{sub}"), digest);
            }
            continue;
        }
        out.insert(name, file_digest(&path).unwrap_or_else(unreadable));
    }
    out
}

/// A digest no other file can have: something that couldn't be read never compares equal.
fn unreadable() -> String {
    format!("unreadable:{}", uuid::Uuid::new_v4())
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

fn file_digest(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        // Where it points, and what is there now.
        let content = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= MAX_SETUP_BYTES)
            .and_then(|_| std::fs::read(path).ok())
            .map(|b| text_digest(&b))
            .unwrap_or_default();
        return Some(format!(
            "link:{}:{content}",
            sha(target.to_string_lossy().as_bytes())
        ));
    }
    if !meta.is_file() || meta.len() > MAX_SETUP_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{}{}", text_digest(&bytes), exec_mark(&meta)))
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

/// The fields of a `package.json` that matter here, as one digest.
fn package_digest(bytes: &[u8]) -> String {
    let Ok(serde_json::Value::Object(all)) = serde_json::from_slice::<serde_json::Value>(bytes)
    else {
        return format!("invalid:{}", text_digest(bytes));
    };
    let picked: BTreeMap<&str, &serde_json::Value> = PACKAGE_FIELDS
        .iter()
        .filter_map(|k| all.get(*k).map(|v| (*k, v)))
        .collect();
    sha(serde_json::to_string(&picked)
        .unwrap_or_default()
        .as_bytes())
}

fn digest_of(path: &str, bytes: &[u8]) -> String {
    if path.rsplit('/').next() == Some("package.json") {
        package_digest(bytes)
    } else {
        text_digest(bytes)
    }
}

/// A setup file as it is in the checkout now (`None`: not there).
fn digest_now(checkout: &Path, path: &str) -> Option<String> {
    let full = checkout.join(path);
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(&full).ok()?;
        return Some(format!("link:{}", sha(target.to_string_lossy().as_bytes())));
    }
    if !meta.is_file() || meta.len() > MAX_SETUP_BYTES {
        return Some(unreadable());
    }
    match std::fs::read(&full) {
        Ok(bytes) => Some(digest_of(path, &bytes)),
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
        digest_of(path, &blob.stdout)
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
    let dir = hooks_dir(git, checkout)?;
    Ok(HookBaseline {
        base: crate::hygiene::head_commit(git, checkout)?,
        hooks_dir: Some(dir.to_string_lossy().into_owned()),
        hooks: hook_files(&dir),
    })
}

/// Whether the hooks git would run in `checkout` may run as they are. `original` is the
/// person's own checkout the agent's was made from (when it is another folder).
pub fn verify(
    git: &Git,
    checkout: &Path,
    baseline: Option<&HookBaseline>,
    original: Option<&Path>,
) -> Result<HookVerdict> {
    let top = std::fs::canonicalize(checkout)?;
    let dir = hooks_dir(git, &top)?;
    let now = hook_files(&dir);
    if now.is_empty() {
        return Ok(HookVerdict::NoHooks);
    }
    let hooks_rel = dir
        .strip_prefix(&top)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"));
    // Name → what it holds now.
    let mut changed: BTreeMap<String, String> = BTreeMap::new();

    // Tracked setup files, against the base commit.
    let listed = list(
        git,
        &top,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut paths: BTreeSet<String> = listed
        .into_iter()
        .filter(|p| is_setup_path(p, hooks_rel.as_deref()))
        .collect();
    let tracked_now = paths.clone();
    match baseline.and_then(|b| b.base.as_deref()) {
        Some(base) => {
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
            for p in &paths {
                let current = digest_now(&top, p);
                if current != digest_base(git, &top, base, p)? {
                    changed.insert(p.clone(), current.unwrap_or_else(|| "missing".into()));
                }
            }
        }
        // Nothing to check them against.
        None => {
            for p in &paths {
                let current = digest_now(&top, p).unwrap_or_else(|| "missing".into());
                changed.insert(p.clone(), current);
            }
        }
    }

    // The hook programs git runs that the base commit doesn't hold.
    let shown = |name: &str| match &hooks_rel {
        Some(rel) if !rel.is_empty() => format!("{rel}/{name}"),
        _ => format!("hooks/{name}"),
    };
    let untracked: Vec<(&String, &String)> = now
        .iter()
        .filter(|(name, _)| !tracked_now.contains(&shown(name)))
        .collect();
    let original_hooks = match original {
        Some(o) => {
            let other = hooks_dir(git, o)?;
            (other != dir).then(|| hook_files(&other))
        }
        None => None,
    };
    let recorded = baseline.filter(|b| b.hooks_dir.as_deref() == Some(&*dir.to_string_lossy()));
    for (name, digest) in untracked {
        let same = match (&original_hooks, recorded) {
            (Some(theirs), _) => theirs.get(name) == Some(digest),
            (None, Some(b)) => b.hooks.get(name) == Some(digest),
            (None, None) => false,
        };
        if !same {
            changed.insert(shown(name), digest.clone());
        }
    }
    if changed.is_empty() {
        return Ok(HookVerdict::Unchanged);
    }
    let mut all = String::new();
    for (name, digest) in &changed {
        all.push_str(name);
        all.push('\0');
        all.push_str(digest);
        all.push('\0');
    }
    Ok(HookVerdict::Changed {
        files: changed.into_keys().collect(),
        digest: sha(all.as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn package_json_compares_only_hook_and_dependency_fields() {
        let a = br#"{"name":"a","version":"1.0.0","scripts":{"t":"x"}}"#;
        let b = br#"{"name":"a","version":"2.0.0","scripts":{"t":"x"}}"#;
        let c = br#"{"name":"a","version":"1.0.0","scripts":{"t":"y"}}"#;
        assert_eq!(package_digest(a), package_digest(b));
        assert_ne!(package_digest(a), package_digest(c));
        assert_ne!(package_digest(b"{"), package_digest(a));
    }

    #[test]
    fn line_endings_do_not_count() {
        assert_eq!(text_digest(b"a\r\nb\r\n"), text_digest(b"a\nb\n"));
        assert_ne!(text_digest(b"a\nb\n"), text_digest(b"a\nc\n"));
    }
}
