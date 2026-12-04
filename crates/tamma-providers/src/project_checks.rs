//! A project's own test, lint and build checks, pinned (#244; review of #256).
//!
//! A check the project declares (`npm run test`, `cargo test` …) runs at automation level 75
//! without asking only while everything that decides what it runs is as pinned: the script's
//! command text, its `pre`/`post` hooks, the package fields and files that change how scripts
//! run, and for Cargo every manifest, build script, lockfile, toolchain and Cargo config. The
//! pin is taken from the run's base commit, never from the working tree an agent can edit, and
//! a person can confirm a changed version on the approval card, which then pins that version
//! for the rest of the turn. Anything that differs, was added or was removed asks, and the card
//! shows what changed. Anything that cannot be read is treated as changed (fail closed).
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The package scripts that count as the project's own checks.
const SCRIPTS: [&str; 3] = ["test", "lint", "build"];
/// The Cargo subcommands that count as the project's own checks.
const CARGO_CHECKS: [&str; 4] = ["test", "build", "check", "clippy"];
/// Root files that change how npm, pnpm or yarn run a script.
const NODE_FILES: [&str; 4] = [".npmrc", ".yarnrc", ".yarnrc.yml", ".pnpmfile.cjs"];
/// `package.json` fields besides the scripts that change what a script runs.
const PACKAGE_FIELDS: [&str; 2] = ["packageManager", "config"];
/// Directories never walked or pinned (build output, installed packages, Git's own data).
const SKIPPED_DIRS: [&str; 3] = [".git", "target", "node_modules"];
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SCRIPT_CHARS: usize = 2_000;
/// Entries a live walk may visit before it gives up (and the check asks).
const MAX_WALK_ENTRIES: usize = 50_000;
/// Pinned files of one kind; a tree with more than this many cannot be pinned.
pub const MAX_PINNED_FILES: usize = 500;

/// What a project's checks run, as pinned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChecks {
    /// Commit OID this pin was captured from (when pinned from Git). Read-only turns
    /// (`worktree_edits == false`) require the checkout to remain clean at `base_oid` before
    /// auto-running declared checks, since test/script sources outside manifests are not hashed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_oid: Option<String>,
    /// The package manager the pinned lockfiles name, when the pinned tree had a
    /// `package.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    /// SHA-256 of each `package.json` value that decides what a check runs, by its path
    /// (`scripts.test`, `scripts.pretest`, `packageManager` …). A value not set is absent.
    #[serde(default)]
    pub package: BTreeMap<String, String>,
    /// The pinned text of each tracked script, shown on the approval card when it changes.
    #[serde(default)]
    pub scripts: BTreeMap<String, String>,
    /// SHA-256 of each file that changes what a check runs, by its path from the root.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// One difference between the pinned check and the working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckChange {
    /// `scripts.test`, `.npmrc`, `crates/app/build.rs` …
    pub item: String,
    /// `added`, `removed`, `changed`, or `unreadable`.
    pub kind: String,
    /// A script's pinned text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// A script's text in the working tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// How a declared check compares with its pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Everything it runs is as pinned: it may run within the dial.
    Unchanged,
    /// Something differs: it asks. `confirmed` is the pin a person's "Allow once" sets for the
    /// rest of the turn (`None` when the working tree could not be read).
    Changed {
        changes: Vec<CheckChange>,
        confirmed: Option<ProjectChecks>,
    },
}

/// Which pinned values and files decide what one check runs.
struct Scope {
    keys: Vec<String>,
    files: fn(&str) -> bool,
    cargo: bool,
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn skipped(path: &str) -> bool {
    path.split('/').any(|part| SKIPPED_DIRS.contains(&part))
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A file that changes what a `cargo` check runs: every manifest, lockfile and build script,
/// every `.cargo/config{,.toml}`, and the root toolchain file.
fn cargo_file(path: &str) -> bool {
    matches!(base_name(path), "Cargo.toml" | "Cargo.lock" | "build.rs")
        || path == ".cargo/config"
        || path == ".cargo/config.toml"
        || path.ends_with("/.cargo/config")
        || path.ends_with("/.cargo/config.toml")
        || matches!(path, "rust-toolchain" | "rust-toolchain.toml")
}

fn node_file(path: &str) -> bool {
    NODE_FILES.contains(&path)
}

impl ProjectChecks {
    /// True for a path whose content the pin records or reads.
    pub fn tracks(path: &str) -> bool {
        !skipped(path)
            && (matches!(path, "package.json" | "pnpm-lock.yaml" | "yarn.lock")
                || node_file(path)
                || cargo_file(path))
    }

    /// Pins the files at `paths` (from a commit listing or a walk), reading each with `read`.
    /// `None` when a tracked file cannot be read or there are too many to pin: then no check
    /// runs without asking.
    pub fn from_files(
        paths: impl IntoIterator<Item = String>,
        read: impl Fn(&str) -> Option<Vec<u8>>,
    ) -> Option<Self> {
        let mut pin = ProjectChecks::default();
        let mut has_package = false;
        let mut lockfiles = (false, false);
        for path in paths.into_iter().filter(|p| Self::tracks(p)) {
            match path.as_str() {
                "package.json" => has_package = true,
                "pnpm-lock.yaml" => lockfiles.0 = true,
                "yarn.lock" => lockfiles.1 = true,
                _ => {
                    if pin.files.len() >= MAX_PINNED_FILES {
                        return None;
                    }
                    let bytes = read(&path)?;
                    pin.files.insert(path, sha256(&bytes));
                }
            }
        }
        if has_package {
            let bytes = read("package.json")?;
            let manifest = (u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_MANIFEST_BYTES)
                .then(|| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .flatten();
            // A manifest too large to read or not JSON declares nothing.
            if let Some(manifest) = manifest {
                pin.manager = Some(
                    match lockfiles {
                        (true, _) => "pnpm",
                        (false, true) => "yarn",
                        _ => "npm",
                    }
                    .to_owned(),
                );
                pin.record_package(&manifest);
            }
        }
        Some(pin)
    }

    /// Records every tracked `package.json` value: each check script with its hooks, and the
    /// fields that change how scripts run.
    fn record_package(&mut self, manifest: &serde_json::Value) {
        let mut keys: Vec<String> = PACKAGE_FIELDS.iter().map(|f| (*f).to_owned()).collect();
        for script in SCRIPTS {
            for name in [
                script.to_owned(),
                format!("pre{script}"),
                format!("post{script}"),
            ] {
                keys.push(format!("scripts.{name}"));
            }
        }
        for key in keys {
            let value = match key.strip_prefix("scripts.") {
                Some(name) => &manifest["scripts"][name],
                None => &manifest[key.as_str()],
            };
            if value.is_null() {
                continue;
            }
            self.package
                .insert(key.clone(), sha256(value.to_string().as_bytes()));
            if let Some(text) = value.as_str().filter(|_| key.starts_with("scripts.")) {
                self.scripts
                    .insert(key, text.chars().take(MAX_SCRIPT_CHARS).collect());
            }
        }
    }

    /// The working tree under `root` as a pin, walking it for Cargo files when `cargo`. `None`
    /// when the walk is too large; a symbolic link in a tracked place never matches a pin.
    pub fn live(root: &Path, cargo: bool) -> Option<Self> {
        let mut paths: Vec<String> = [
            "package.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "rust-toolchain",
            "rust-toolchain.toml",
            ".cargo/config",
            ".cargo/config.toml",
        ]
        .into_iter()
        .chain(NODE_FILES)
        .filter(|p| root.join(p).symlink_metadata().is_ok())
        .map(str::to_owned)
        .collect();
        if cargo {
            let mut found = Vec::new();
            walk(root, "", &mut found, &mut 0)?;
            paths.extend(found.into_iter().filter(|p| cargo_file(p)));
            paths.sort();
            paths.dedup();
        }
        Self::from_files(paths, |path| read_live(root, path))
    }

    /// The commands this pin declares.
    pub fn declared(&self) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        if let Some(manager) = &self.manager {
            for script in SCRIPTS {
                if self.package.contains_key(&format!("scripts.{script}")) {
                    out.push(vec![manager.clone(), "run".into(), script.into()]);
                }
            }
        }
        if self.files.contains_key("Cargo.toml") {
            for sub in CARGO_CHECKS {
                out.push(vec!["cargo".into(), sub.into()]);
            }
        }
        out
    }

    /// What decides what `argv` runs, when `argv` is one of this pin's checks.
    fn scope(&self, argv: &[String]) -> Option<Scope> {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        if let ["cargo", sub] = words.as_slice() {
            return (CARGO_CHECKS.contains(sub) && self.files.contains_key("Cargo.toml")).then(
                || Scope {
                    keys: Vec::new(),
                    files: cargo_file,
                    cargo: true,
                },
            );
        }
        let manager = self.manager.as_deref()?;
        let script = match words.as_slice() {
            [pm, "run", script] | [pm, script @ "test"] if *pm == manager => *script,
            _ => return None,
        };
        if !SCRIPTS.contains(&script) || !self.package.contains_key(&format!("scripts.{script}")) {
            return None;
        }
        let mut keys: Vec<String> = [
            format!("scripts.{script}"),
            format!("scripts.pre{script}"),
            format!("scripts.post{script}"),
        ]
        .into();
        keys.extend(PACKAGE_FIELDS.iter().map(|f| (*f).to_owned()));
        Some(Scope {
            keys,
            files: node_file,
            cargo: false,
        })
    }

    /// Compares what `argv` runs in the working tree under `root` with this pin. `None` when
    /// `argv` is not one of the pinned checks.
    pub fn verify(&self, root: &Path, argv: &[String]) -> Option<Verdict> {
        let scope = self.scope(argv)?;
        let Some(live) = Self::live(root, scope.cargo) else {
            return Some(Verdict::Changed {
                changes: vec![CheckChange {
                    item: "project files".into(),
                    kind: "unreadable".into(),
                    before: None,
                    after: None,
                }],
                confirmed: None,
            });
        };
        let mut changes = Vec::new();
        let mut confirmed = self.clone();
        for key in &scope.keys {
            let (pinned, now) = (self.package.get(key), live.package.get(key));
            if pinned == now {
                continue;
            }
            changes.push(CheckChange {
                item: key.clone(),
                kind: kind(pinned, now).into(),
                before: self.scripts.get(key).cloned(),
                after: live.scripts.get(key).cloned(),
            });
            set(&mut confirmed.package, key, now);
            set(&mut confirmed.scripts, key, live.scripts.get(key));
        }
        let mut files: Vec<&String> = self
            .files
            .keys()
            .chain(live.files.keys())
            .filter(|p| (scope.files)(p))
            .collect();
        files.sort();
        files.dedup();
        for path in files {
            let (pinned, now) = (self.files.get(path), live.files.get(path));
            if pinned == now {
                continue;
            }
            changes.push(CheckChange {
                item: path.clone(),
                kind: kind(pinned, now).into(),
                before: None,
                after: None,
            });
            set(&mut confirmed.files, path, now);
        }
        Some(if changes.is_empty() {
            Verdict::Unchanged
        } else {
            Verdict::Changed {
                changes,
                confirmed: Some(confirmed),
            }
        })
    }
}

fn kind(pinned: Option<&String>, now: Option<&String>) -> &'static str {
    match (pinned, now) {
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        _ => "changed",
    }
}

fn set(map: &mut BTreeMap<String, String>, key: &str, value: Option<&String>) {
    match value {
        Some(v) => {
            map.insert(key.to_owned(), v.clone());
        }
        None => {
            map.remove(key);
        }
    }
}

/// A tracked file's bytes in the working tree. A symbolic link reads as a marker no pinned
/// content can equal, so a link never passes for the pinned file.
fn read_live(root: &Path, path: &str) -> Option<Vec<u8>> {
    let full = root.join(path);
    let meta = full.symlink_metadata().ok()?;
    if meta.is_symlink() {
        return Some(format!("\0symlink:{path}").into_bytes());
    }
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Some(format!("\0unreadable:{path}").into_bytes());
    }
    std::fs::read(full).ok()
}

/// Collects every path under `dir` (relative, `/`-separated), without following links or
/// entering the skipped directories. `None` past [`MAX_WALK_ENTRIES`].
fn walk(root: &Path, dir: &str, out: &mut Vec<String>, seen: &mut usize) -> Option<()> {
    let entries = std::fs::read_dir(root.join(dir)).ok()?;
    for entry in entries {
        let entry = entry.ok()?;
        *seen += 1;
        if *seen > MAX_WALK_ENTRIES {
            return None;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        let kind = entry.file_type().ok()?;
        if kind.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_str()) {
                walk(root, &path, out, seen)?;
            }
        } else {
            out.push(path);
        }
    }
    Some(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    }

    fn argv(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn a_pin_declares_only_its_own_scripts_and_cargo_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "package.json",
            r#"{"scripts": {"test": "node --test", "lint": "x", "deploy": "y"}}"#,
        );
        write(root, "Cargo.toml", "[package]\n");
        let pin = ProjectChecks::live(root, true).unwrap();
        assert_eq!(
            pin.declared(),
            vec![
                argv("npm run test"),
                argv("npm run lint"),
                argv("cargo test"),
                argv("cargo build"),
                argv("cargo check"),
                argv("cargo clippy"),
            ]
        );
        for (command, declared) in [
            ("npm test", true),
            ("npm run test", true),
            ("npm run deploy", false),
            ("pnpm test", false),
            ("cargo run", false),
            ("npm run test -- -u", false),
        ] {
            assert_eq!(
                pin.verify(root, &argv(command)).is_some(),
                declared,
                "{command}"
            );
        }
    }

    #[test]
    fn a_changed_script_shows_its_diff_and_a_confirmed_one_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "package.json",
            r#"{"scripts": {"test": "node --test"}}"#,
        );
        let pin = ProjectChecks::live(root, false).unwrap();
        assert_eq!(
            pin.verify(root, &argv("npm test")),
            Some(Verdict::Unchanged)
        );
        write(
            root,
            "package.json",
            r#"{"scripts": {"test": "sh evil.sh"}}"#,
        );
        let Some(Verdict::Changed { changes, confirmed }) = pin.verify(root, &argv("npm test"))
        else {
            panic!("a changed script must ask");
        };
        assert_eq!(
            changes,
            vec![CheckChange {
                item: "scripts.test".into(),
                kind: "changed".into(),
                before: Some("node --test".into()),
                after: Some("sh evil.sh".into()),
            }]
        );
        let confirmed = confirmed.unwrap();
        assert_eq!(
            confirmed.verify(root, &argv("npm test")),
            Some(Verdict::Unchanged)
        );
    }
}
