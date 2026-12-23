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
//!
//! The pin covers the command, not the code it runs. It never hashes the test sources, the
//! files a script loads (`node t.js` runs whatever `t.js` holds now) or most runner
//! configuration, and those are the agent's to edit. A pinned check is therefore safe at
//! `test.run` only because of where it runs (TAM-110): inside the same OS sandbox as the
//! agent's own shell commands (no network, writes only in the worktree and scratch folder, the
//! home folder's secrets unreadable), or, on a host with no such sandbox, only while the
//! worktree is still clean at the base commit. Pinning more files narrows what can change
//! unseen; it does not make an unconfined run of agent-written code safe.
use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The package scripts that count as the project's own checks.
const SCRIPTS: [&str; 3] = ["test", "lint", "build"];
/// The Cargo subcommands that count as the project's own checks.
const CARGO_CHECKS: [&str; 4] = ["test", "build", "check", "clippy"];
/// Root files that change how npm, pnpm or yarn run a script.
const NODE_FILES: [&str; 9] = [
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnpmfile.cjs",
    ".pnpmfile.mjs",
    "pnpmfile.js",
    "pnpmfile.cjs",
    "pnpmfile.mjs",
    "pnpm-workspace.yaml",
];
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
/// Maximum top-level gitignored entries recorded in a read-only turn's baseline.
const MAX_IGNORED_ENTRIES: usize = 500;
/// Maximum total entries walked recursively across an ignored directory before failing closed.
const MAX_IGNORED_DIR_ENTRIES: usize = 100_000;
/// Cumulative content-hash byte budget across one ignored directory. Exceeding this budget fails
/// closed (`None`) rather than falling back to metadata-only fingerprinting.
const MAX_IGNORED_CONTENT_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum single regular file size hashed inside an ignored directory; larger files fail closed.
const MAX_IGNORED_CONTENT_FILE: u64 = 16 * 1024 * 1024;
/// Maximum entries scanned while checking `.gitattributes` files in the worktree and index.
const MAX_ATTRIBUTE_ENTRIES: usize = 50_000;
/// Inherited Git redirect/override env vars scrubbed before running read-only Git checks.
const SCRUBBED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    "GIT_PAGER",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SSH_COMMAND",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_TEMPLATE_DIR",
    "GIT_EXEC_PATH",
];

/// What a project's checks run, as pinned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChecks {
    /// Commit OID this pin was captured from (when pinned from Git). Read-only turns
    /// (`worktree_edits == false`) require the checkout to remain clean at `base_oid` before
    /// auto-running declared checks, since test/script sources outside manifests are not hashed.
    /// The pin covers the command, not the code it runs: confinement is what makes `test.run`
    /// safe once the worktree has changed (see the module notes, TAM-110).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_oid: Option<String>,
    /// Baseline fingerprint of gitignored entries present in the worktree when a read-only turn
    /// captured its clean base (`path -> fingerprint`). When `base_oid` is set and
    /// `reviewed_checkout` is `None`, read-only declared checks require `Some(baseline)` and fail
    /// closed whenever `None` or whenever any ignored file or directory is added, removed, or
    /// modified relative to this baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_baseline: Option<BTreeMap<String, String>>,
    /// Sealed implementation checkout state for a read-only diff-review turn. When set alongside
    /// `base_oid`, read-only declared checks require the live worktree to still match the exact
    /// sealed commit, `HEAD`, real index tree, and gitignored baseline captured at seal time,
    /// while check manifests and configs remain pinned at `base_oid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_checkout: Option<Box<ReviewedCheckout>>,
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
        Self::live_until(root, cargo, None)
    }

    /// [`Self::live`] bounded by an optional absolute `deadline` (fails closed returning `None`
    /// if directory walking exceeds `deadline`).
    pub fn live_until(
        root: &Path,
        cargo: bool,
        deadline: Option<std::time::Instant>,
    ) -> Option<Self> {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return None;
        }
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
            walk_until(root, "", &mut found, &mut 0, deadline)?;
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
        self.verify_until(root, argv, None)
    }

    /// [`Self::verify`] bounded by an optional absolute `deadline` (fails closed as
    /// `Verdict::Changed` with `confirmed: None` if the walk exceeds `deadline`).
    pub fn verify_until(
        &self,
        root: &Path,
        argv: &[String],
        deadline: Option<std::time::Instant>,
    ) -> Option<Verdict> {
        let scope = self.scope(argv)?;
        let Some(live) = Self::live_until(root, scope.cargo, deadline) else {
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
/// entering the skipped directories. `None` past [`MAX_WALK_ENTRIES`] or `deadline`.
fn walk_until(
    root: &Path,
    dir: &str,
    out: &mut Vec<String>,
    seen: &mut usize,
    deadline: Option<std::time::Instant>,
) -> Option<()> {
    let entries = std::fs::read_dir(root.join(dir)).ok()?;
    for entry in entries {
        if (*seen & 31) == 0 && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return None;
        }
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
                walk_until(root, &path, out, seen, deadline)?;
            }
        } else {
            out.push(path);
        }
    }
    Some(())
}

/// Runs a prepared command until `deadline`, killing the child process and returning `None` if
/// `deadline` expires before exit (fail closed).
fn run_cmd_until(
    cmd: &mut tamma_core::process::Cmd,
    deadline: Option<std::time::Instant>,
) -> Option<std::process::Output> {
    let Some(dl) = deadline else {
        return cmd.output_retrying().ok();
    };
    if std::time::Instant::now() >= dl {
        return None;
    }
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn_retrying()
        .ok()?;
    let stdout_pipe = child.stdout.take();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = reader.join().unwrap_or_default();
                return Some(std::process::Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= dl {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    return None;
                }
                let rem = dl.saturating_duration_since(now);
                std::thread::sleep(rem.min(std::time::Duration::from_millis(2)));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

/// Builds a `git` `Command` in `cwd` with `SCRUBBED_GIT_ENV` removed via `env_clear().envs(...)`,
/// `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`, and `--no-optional-locks`.
fn safe_git_command(
    cwd: &Path,
    args: &[&str],
    raw_env: &[(String, String)],
) -> Option<tamma_core::process::Cmd> {
    let mut env: Vec<(String, String)> = raw_env
        .iter()
        .filter(|(k, _)| !SCRUBBED_GIT_ENV.iter().any(|s| k.eq_ignore_ascii_case(s)))
        .cloned()
        .collect();
    env.push(("GIT_OPTIONAL_LOCKS".into(), "0".into()));
    env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    #[cfg(windows)]
    env.push((tamma_core::tool_path::NO_CWD_EXE_SEARCH.into(), "1".into()));
    let mut full_args = vec!["--no-optional-locks".to_owned()];
    full_args.extend(args.iter().map(|a| (*a).to_owned()));
    let mut cmd = crate::detect::build_command_no_window("git", &full_args, &env).ok()?;
    cmd.env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Some(cmd)
}

/// Runs `git` in `cwd` with redirected/override `GIT_*` env vars scrubbed and optional locks off.
fn safe_git_output_with_env(
    cwd: &Path,
    args: &[&str],
    codes: &[i32],
    raw_env: &[(String, String)],
) -> Option<(i32, Vec<u8>)> {
    safe_git_output_until(cwd, args, codes, raw_env, None)
}

fn safe_git_output_until(
    cwd: &Path,
    args: &[&str],
    codes: &[i32],
    raw_env: &[(String, String)],
    deadline: Option<std::time::Instant>,
) -> Option<(i32, Vec<u8>)> {
    let mut cmd = safe_git_command(cwd, args, raw_env)?;
    let out = run_cmd_until(&mut cmd, deadline)?;
    let code = out.status.code()?;
    codes.contains(&code).then_some((code, out.stdout))
}

/// Checks whether any Git attributes source in `cwd` (worktree `.gitattributes`, tracked index
/// `.gitattributes` blobs via `ls-files`/`cat-file` which never run filters, `$GIT_DIR/info/attributes`,
/// `core.attributesFile`, and global/system attributes) references any filter name in `filters`.
/// Fail-closed: returns `None` if any source cannot be inspected or a `.gitattributes` is a symlink.
fn safe_filters_named_with_env(
    cwd: &Path,
    filters: &[String],
    raw_env: &[(String, String)],
) -> Option<bool> {
    let names = |text: &str| {
        text.split_whitespace().any(|w| {
            w.strip_prefix("filter=")
                .is_some_and(|n| filters.iter().any(|f| f == n))
        })
    };
    let read_file = |p: &Path| match std::fs::read(p) {
        Ok(bytes) => Some(names(&String::from_utf8_lossy(&bytes))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    };
    let line = |args: &[&str]| -> Option<Option<std::path::PathBuf>> {
        let (code, out) = safe_git_output_with_env(cwd, args, &[0, 1], raw_env)?;
        let text = String::from_utf8_lossy(&out)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        Some((code == 0 && !text.is_empty()).then(|| std::path::PathBuf::from(text)))
    };

    // 1. `$GIT_DIR/info/attributes`, global/system attributes, and `core.attributesFile`.
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    if let Some(Some(info)) = line(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "info/attributes",
    ]) {
        files.push(info);
    }
    files.extend(line(&["var", "GIT_ATTR_GLOBAL"])?);
    let no_system = raw_env
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("GIT_ATTR_NOSYSTEM"));
    if !no_system {
        files.extend(line(&["var", "GIT_ATTR_SYSTEM"])?);
    }
    if let Some(Some(custom)) = line(&[
        "config",
        "--includes",
        "--path",
        "--get",
        "core.attributesFile",
    ]) {
        files.push(custom);
    }
    for f in &files {
        if read_file(f)? {
            return Some(true);
        }
    }

    // 2. Resolve repository top-level so both the index scan and worktree walk cover the entire
    //    repository even when `cwd` is a subdirectory (preventing missed root `.gitattributes`).
    let Some(Some(top)) = line(&["rev-parse", "--show-toplevel"]) else {
        return None;
    };

    // 3. Tracked `.gitattributes` entries in the Git index from repo top-level (handles Git's
    //    index fallback when a tracked `.gitattributes` was deleted from the worktree). Neither
    //    `ls-files` nor `cat-file` ever executes filters; any error fails closed.
    let (_, ls_bytes) = safe_git_output_with_env(
        &top,
        &[
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "ls-files",
            "--full-name",
            "-z",
        ],
        &[0],
        raw_env,
    )?;
    for entry in ls_bytes.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let rel = std::str::from_utf8(entry).ok()?;
        if base_name(rel) == ".gitattributes" {
            let spec = format!(":{rel}");
            let (_, blob) =
                safe_git_output_with_env(&top, &["cat-file", "blob", &spec], &[0], raw_env)?;
            if names(&String::from_utf8_lossy(&blob)) {
                return Some(true);
            }
        }
    }

    // 4. Every `.gitattributes` file in the working tree (symlinks fail closed; `.git` skipped).
    let mut stack = vec![top];
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries {
            seen += 1;
            if seen > MAX_ATTRIBUTE_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            let name = entry.file_name();
            if kind.is_dir() && name != ".git" {
                stack.push(entry.path());
            } else if name == ".gitattributes" {
                if kind.is_symlink() || !kind.is_file() {
                    return None;
                }
                if read_file(&entry.path())? {
                    return Some(true);
                }
            }
        }
    }
    Some(false)
}

/// Inspects Git config and attributes in `cwd` BEFORE `git status` can run.
/// Returns `None` if any unsafe filter or non-boolean `core.fsmonitor` hook is configured (or if
/// config/attributes cannot be inspected). Returns `Some(configured_filter_names)` when safe, so
/// callers can also neutralize every configured filter name via `-c filter.<name>.{clean,process,smudge}=`
/// as defense-in-depth when invoking `git status`.
#[cfg(test)]
fn inspect_git_filters_with_env(cwd: &Path, raw_env: &[(String, String)]) -> Option<Vec<String>> {
    inspect_git_filters_until(cwd, raw_env, None)
}

fn inspect_git_filters_until(
    cwd: &Path,
    raw_env: &[(String, String)],
    deadline: Option<std::time::Instant>,
) -> Option<Vec<String>> {
    let (code, stdout) = safe_git_output_until(
        cwd,
        &[
            "config",
            "--includes",
            "--show-scope",
            "--null",
            "--get-regexp",
            r"^filter\..*\.(clean|process|smudge)$|^core\.fsmonitor$",
        ],
        &[0, 1],
        raw_env,
        deadline,
    )?;
    if code == 1 {
        return Some(Vec::new());
    }
    let mut external_filters = Vec::new();
    let mut all_filters = Vec::new();
    let mut fields = stdout.split(|b| *b == 0);
    while let Some(scope) = fields.next() {
        if scope.is_empty() {
            continue;
        }
        let entry_bytes = fields.next()?;
        let entry = std::str::from_utf8(entry_bytes).ok()?;
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let val = value.trim();
        if key == "core.fsmonitor" {
            if !matches!(
                val.to_ascii_lowercase().as_str(),
                "" | "true" | "false" | "yes" | "no" | "on" | "off" | "1" | "0"
            ) {
                return None;
            }
            continue;
        }
        if let Some(rest) = key.strip_prefix("filter.") {
            if val.is_empty() {
                continue;
            }
            // Any repository-local or worktree-scoped filter is rejected unconditionally before
            // `git status` can run (even if `.gitattributes` is only in the index or deleted).
            if matches!(scope, b"local" | b"worktree") {
                return None;
            }
            let name = rest
                .strip_suffix(".clean")
                .or_else(|| rest.strip_suffix(".process"))
                .or_else(|| rest.strip_suffix(".smudge"))?;
            if !all_filters.iter().any(|n| n == name) {
                all_filters.push(name.to_owned());
            }
            let lfs = matches!(
                val,
                "git-lfs clean -- %f" | "git-lfs filter-process" | "git-lfs smudge -- %f"
            );
            if !lfs && !external_filters.iter().any(|n| n == name) {
                external_filters.push(name.to_owned());
            }
        }
    }
    if !external_filters.is_empty()
        && safe_filters_named_with_env(cwd, &external_filters, raw_env) != Some(false)
    {
        return None;
    }
    Some(all_filters)
}

/// True when `cwd` has any Git clean/process/smudge filter or non-boolean `core.fsmonitor` hook
/// that could run arbitrary code during `git status`. Must run BEFORE `git status` is ever
/// invoked. Fail-closed: returns `true` if Git config or attributes cannot be inspected.
pub fn has_unsafe_git_filters(cwd: &Path) -> bool {
    let env: Vec<(String, String)> = std::env::vars().collect();
    inspect_git_filters_until(cwd, &env, None).is_none()
}

/// Formats deterministic file stat metadata `(len, mtime, ctime[, ino])` for an entry.
fn stat_stamp(meta: &std::fs::Metadata) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(format!(
            "{}:{}.{}:{}.{}:{}",
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.ino(),
        ))
    }
    #[cfg(not(unix))]
    {
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map_or(0, |d| d.as_nanos());
        Some(format!("{}:{mtime}", meta.len()))
    }
}

/// Streams `path` into SHA-256 while enforcing a hard `max_bytes` cap on actual bytes read
/// (catching files that grow after `symlink_metadata`). Returns `Some((actual_bytes, hex_sha256))`
/// or `None` on I/O error or budget overflow.
fn hash_file_bounded(path: &Path, max_bytes: u64) -> Option<(u64, String)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64)?;
        if total > max_bytes {
            return None;
        }
        hasher.update(&buf[..n]);
    }
    Some((total, hex::encode(hasher.finalize())))
}

/// Fingerprints a single ignored entry (`path` relative to `root`, without trailing `/`).
/// Regular files are SHA-256 hashed; symlinks record their link target; EVERY ignored directory
/// (including `node_modules/`, `.venv/`, `target/`, etc.) is recursively walked without following
/// symlinks so no nested file is ever silently skipped. Fail-closed (`None`) on any I/O error or
/// entry-cap overflow.
fn fingerprint_ignored_entry(root: &Path, rel: &str) -> Option<String> {
    let full = root.join(rel);
    let meta = full.symlink_metadata().ok()?;
    if meta.is_symlink() {
        let target = std::fs::read_link(&full).ok()?;
        return Some(format!(
            "symlink:{}",
            sha256(target.to_string_lossy().as_bytes())
        ));
    }
    if meta.is_file() {
        if meta.len() > MAX_FILE_BYTES {
            return None;
        }
        let (actual_len, digest) = hash_file_bounded(&full, MAX_FILE_BYTES)?;
        return Some(format!("file:{actual_len}:{digest}"));
    }
    if !meta.is_dir() {
        return None;
    }
    fingerprint_recursive_dir(&full)
}

/// Full bounded recursive fingerprint for any ignored directory (including `node_modules/`).
/// Every entry is visited via `symlink_metadata` (never following symlinks) and sorted by relative
/// path; every regular file is content-hashed with SHA-256 alongside `(rel, stat_stamp)` while
/// enforcing both per-file and cumulative read byte caps on actual streamed bytes. Never silently
/// skips files or falls back to metadata-only: exceeding [`MAX_IGNORED_DIR_ENTRIES`],
/// [`MAX_IGNORED_CONTENT_FILE`], or [`MAX_IGNORED_CONTENT_BYTES`] returns `None` (fail closed).
fn fingerprint_recursive_dir(root: &Path) -> Option<String> {
    let mut entries: Vec<(String, std::path::PathBuf, std::fs::Metadata)> = Vec::new();
    let mut stack: Vec<(String, std::path::PathBuf)> = vec![(String::new(), root.to_path_buf())];
    while let Some((prefix, dir)) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            if entries.len() >= MAX_IGNORED_DIR_ENTRIES {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let path = entry.path();
            let meta = path.symlink_metadata().ok()?;
            if meta.is_dir() {
                stack.push((rel.clone(), path.clone()));
            }
            entries.push((rel, path, meta));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    let mut hashed_bytes = 0u64;
    for (rel, path, meta) in entries {
        if meta.is_symlink() {
            let target = std::fs::read_link(&path).ok()?;
            hasher.update(format!("{rel}\0L:{}\0", target.to_string_lossy()).as_bytes());
        } else if meta.is_dir() {
            hasher.update(format!("{rel}\0D\0").as_bytes());
        } else if meta.is_file() {
            let stamp = stat_stamp(&meta)?;
            let remaining = MAX_IGNORED_CONTENT_BYTES.checked_sub(hashed_bytes)?;
            let file_budget = MAX_IGNORED_CONTENT_FILE.min(remaining);
            if meta.len() > file_budget {
                return None;
            }
            let (actual_len, digest) = hash_file_bounded(&path, file_budget)?;
            hashed_bytes = hashed_bytes
                .checked_add(actual_len)
                .filter(|&total| total <= MAX_IGNORED_CONTENT_BYTES)?;
            hasher.update(format!("{rel}\0F:{stamp}:{actual_len}:{digest}\0").as_bytes());
        } else {
            return None;
        }
    }
    Some(format!("dir:{}", hex::encode(hasher.finalize())))
}

/// Verifies `root` is a clean Git checkout at `base_oid` and returns the deterministic fingerprint
/// map of gitignored entries present at that moment. Fail-closed (`None`) when:
/// - any unsafe Git clean/process/smudge filter or fsmonitor hook is configured (checked BEFORE
///   `git status` is ever executed, including tracked `.gitattributes` blobs in the index),
/// - `HEAD` does not match `base_oid`,
/// - `git ls-files -v -z` reports ANY `assume-unchanged` (lowercase tag), `skip-worktree` (`S`),
///   or unmerged/non-`H` index entry,
/// - `git status --porcelain=v1 -z --untracked-files=all --ignored=matching` reports any staged,
///   unstaged, or untracked non-ignored change, or
/// - ignored entries cannot be fingerprinted within bounds.
pub fn capture_clean_ignored_baseline(
    root: &Path,
    base_oid: &str,
) -> Option<BTreeMap<String, String>> {
    let env: Vec<(String, String)> = std::env::vars().collect();
    capture_clean_ignored_baseline_with_env(root, base_oid, &env)
}

fn capture_clean_ignored_baseline_with_env(
    root: &Path,
    base_oid: &str,
    raw_env: &[(String, String)],
) -> Option<BTreeMap<String, String>> {
    capture_checkout_baseline_until(root, base_oid, None, false, raw_env, None)
}

/// [`capture_clean_ignored_baseline`] that compares every tracked file's content with
/// `base_oid`'s, never the index's cached file stats (TAM-110). The repository's own
/// configuration can make Git trust stale stats (`core.checkStat=minimal`,
/// `core.trustctime=false`, `core.ignoreStat`) or skip submodules (`diff.ignoreSubmodules`,
/// `submodule.<name>.ignore`), and an agent's shell may have written that configuration. So
/// `git status` runs against a private index read fresh from `base_oid`, which holds no stats
/// (every file is hashed), with those settings overridden, and a base holding any submodule
/// (gitlink) is never clean. For a check that would run agent-written code with no sandbox.
pub fn capture_clean_ignored_baseline_by_content(
    root: &Path,
    base_oid: &str,
) -> Option<BTreeMap<String, String>> {
    capture_clean_ignored_baseline_by_content_until(root, base_oid, None)
}

/// [`capture_clean_ignored_baseline_by_content`] bounded by an optional absolute `deadline`.
/// Kills in-flight `git` subprocesses and fails closed (`None`) if `deadline` expires before
/// verification completes.
pub fn capture_clean_ignored_baseline_by_content_until(
    root: &Path,
    base_oid: &str,
    deadline: Option<std::time::Instant>,
) -> Option<BTreeMap<String, String>> {
    let env: Vec<(String, String)> = std::env::vars().collect();
    capture_checkout_baseline_until(root, base_oid, None, true, &env, deadline)
}

/// Settings `git status` always runs with here, whatever the repository configures: compare
/// file stats in full (never `minimal`, never ignoring `ctime` or all stats), report every
/// untracked file, and never hide a submodule's changes.
const STATUS_OVERRIDES: [&str; 5] = [
    "core.checkStat=default",
    "core.trustctime=true",
    "core.ignoreStat=false",
    "diff.ignoreSubmodules=none",
    "status.showUntrackedFiles=all",
];

/// A private index holding `commit`'s tree and no file stats, so `git status` against it
/// hashes every working file. `None` (not clean) when it cannot be made, or when the tree
/// holds a submodule (gitlink): a gitlink does not pin the live contents of a submodule
/// checkout.
fn private_index_until(
    root: &Path,
    commit: &str,
    raw_env: &[(String, String)],
    deadline: Option<std::time::Instant>,
) -> Option<tempfile::TempDir> {
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return None;
    }
    let dir = tempfile::tempdir().ok()?;
    let mut read_tree = safe_git_command(
        root,
        &[
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "core.splitIndex=false",
            "read-tree",
            "--end-of-options",
            commit,
        ],
        raw_env,
    )?;
    let index = dir.path().join("index");
    read_tree.env("GIT_INDEX_FILE", &index);
    if !run_cmd_until(&mut read_tree, deadline)?.status.success() {
        return None;
    }
    let mut ls_cmd = safe_git_command(
        root,
        &["-c", "core.fsmonitor=false", "ls-files", "--stage", "-z"],
        raw_env,
    )?;
    ls_cmd.env("GIT_INDEX_FILE", &index);
    let entries = run_cmd_until(&mut ls_cmd, deadline)?;
    if !entries.status.success()
        || entries
            .stdout
            .split(|b| *b == 0)
            .any(|e| e.starts_with(b"160000 "))
    {
        return None;
    }
    Some(dir)
}

fn is_full_hex_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Worktree and index state captured at a sealed implementation checkpoint. Check manifests and
/// configuration remain pinned separately at the run's `base_oid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedCheckout {
    commit: String,
    head: String,
    index_tree: String,
    ignored: BTreeMap<String, String>,
}

impl ReviewedCheckout {
    /// Captures the sealed checkout state at `root` for reviewed commit `commit`, worktree `head`,
    /// and real index tree `index_tree`. Fail-closed (`None`) if any OID is malformed, unsafe Git
    /// filters or index flags exist, the live worktree does not match `commit`, or ignored files
    /// cannot be fingerprinted within bounds.
    pub fn capture(root: &Path, commit: &str, head: &str, index_tree: &str) -> Option<Self> {
        if !is_full_hex_oid(commit) || !is_full_hex_oid(head) || !is_full_hex_oid(index_tree) {
            return None;
        }
        let mut checkout = Self {
            commit: commit.to_owned(),
            head: head.to_owned(),
            index_tree: index_tree.to_owned(),
            ignored: BTreeMap::new(),
        };
        checkout.ignored = checkout.live_baseline(root)?;
        Some(checkout)
    }

    /// Reviewed commit OID sealed in this checkout baseline.
    pub fn commit(&self) -> &str {
        &self.commit
    }

    /// True when `root` still matches the exact sealed commit, `HEAD`, real index tree, and
    /// gitignored baseline captured at seal time.
    pub fn matches(&self, root: &Path) -> bool {
        self.matches_until(root, None)
    }

    /// [`Self::matches`] bounded by an optional absolute `deadline` (fails closed `false` on expiry).
    pub fn matches_until(&self, root: &Path, deadline: Option<std::time::Instant>) -> bool {
        if !is_full_hex_oid(&self.commit)
            || !is_full_hex_oid(&self.head)
            || !is_full_hex_oid(&self.index_tree)
        {
            return false;
        }
        self.live_baseline_until(root, deadline).as_ref() == Some(&self.ignored)
    }

    fn live_baseline(&self, root: &Path) -> Option<BTreeMap<String, String>> {
        self.live_baseline_until(root, None)
    }

    fn live_baseline_until(
        &self,
        root: &Path,
        deadline: Option<std::time::Instant>,
    ) -> Option<BTreeMap<String, String>> {
        let env: Vec<(String, String)> = std::env::vars().collect();
        capture_checkout_baseline_until(root, &self.head, Some(self), false, &env, deadline)
    }
}

fn capture_checkout_baseline_until(
    root: &Path,
    expected_head: &str,
    reviewed: Option<&ReviewedCheckout>,
    by_content: bool,
    raw_env: &[(String, String)],
    deadline: Option<std::time::Instant>,
) -> Option<BTreeMap<String, String>> {
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return None;
    }
    // 1. Refuse before running `git status` if any clean/process filter or fsmonitor hook exists.
    // 2. Verify `HEAD` equals `expected_head`.
    // 3. Reject any `assume-unchanged` (lowercase letter) or `skip-worktree` (`S`) index entry.
    //    `git ls-files -v -z` reads only `.git/index` and never runs filters.
    // For a check by content, the private index is read from the base as well. None of these
    // runs a program the repository names (no filter, each with the fsmonitor hook off), and
    // `git status` waits for all of them, so they run side by side: one Git start's time.
    let (allowed_filters, head_bytes, ls_bytes, content_index) = std::thread::scope(|s| {
        let filters = s.spawn(|| inspect_git_filters_until(root, raw_env, deadline));
        let head = s.spawn(|| {
            safe_git_output_until(
                root,
                &[
                    "--no-replace-objects",
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "core.untrackedCache=false",
                    "rev-parse",
                    "--verify",
                    "HEAD",
                ],
                &[0],
                raw_env,
                deadline,
            )
        });
        let flags = s.spawn(|| {
            safe_git_output_until(
                root,
                &[
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "core.untrackedCache=false",
                    "ls-files",
                    "-v",
                    "-z",
                ],
                &[0],
                raw_env,
                deadline,
            )
        });
        let index = (reviewed.is_none() && by_content)
            .then(|| s.spawn(|| private_index_until(root, expected_head, raw_env, deadline)));
        (
            filters.join().ok().flatten(),
            head.join().ok().flatten(),
            flags.join().ok().flatten(),
            index.map(|i| i.join().ok().flatten()),
        )
    });
    let allowed_filters = allowed_filters?;
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
        return None;
    }
    // 1b. For reviewed checkouts, verify `root` is the exact worktree top-level so repo-relative
    //     paths from `git status` always resolve under `root`.
    if reviewed.is_some() {
        let (_, top_bytes) = safe_git_output_until(
            root,
            &[
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "rev-parse",
                "--show-toplevel",
            ],
            &[0],
            raw_env,
            deadline,
        )?;
        let top = std::str::from_utf8(&top_bytes).ok()?.trim();
        let canonical_root = tamma_core::paths::canonicalize(root).ok()?;
        let canonical_top = tamma_core::paths::canonicalize(Path::new(top)).ok()?;
        if canonical_root != canonical_top {
            return None;
        }
    }
    let (_, head_bytes) = head_bytes?;
    if std::str::from_utf8(&head_bytes).ok()?.trim() != expected_head {
        return None;
    }
    let (_, ls_bytes) = ls_bytes?;
    for entry in ls_bytes.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        if !entry.starts_with(b"H ") {
            return None;
        }
    }
    // 3b. For a sealed reviewed checkout, the reviewed commit records the working files without
    //     moving `HEAD` or mutating the real index. Verify `reviewed.commit` is a real commit,
    //     check the real index against `reviewed.index_tree`, and load `reviewed.commit` into a
    //     private index so `git status` catches any post-seal edit, deletion, mode change, or new
    //     untracked file.
    let review_index = if let Some(reviewed) = reviewed {
        let commit_spec = format!("{}^{{commit}}", reviewed.commit);
        let (_, commit_bytes) = safe_git_output_until(
            root,
            &[
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "rev-parse",
                "--verify",
                "--end-of-options",
                &commit_spec,
            ],
            &[0],
            raw_env,
            deadline,
        )?;
        if std::str::from_utf8(&commit_bytes).ok()?.trim() != reviewed.commit {
            return None;
        }
        safe_git_output_until(
            root,
            &[
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "diff-index",
                "--cached",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--end-of-options",
                &reviewed.index_tree,
                "--",
            ],
            &[0],
            raw_env,
            deadline,
        )?;
        Some(private_index_until(
            root,
            &reviewed.commit,
            raw_env,
            deadline,
        )?)
    } else if let Some(index) = content_index {
        Some(index?)
    } else {
        None
    };
    // 4. Inspect tracked modifications, untracked files, and gitignored entries in one pass,
    //    explicitly clearing any remaining configured filter commands as defense-in-depth.
    let mut status_owned: Vec<String> = vec![
        "--no-replace-objects".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-c".into(),
        "core.untrackedCache=false".into(),
    ];
    for setting in STATUS_OVERRIDES {
        status_owned.extend(["-c".into(), setting.into()]);
    }
    if reviewed.is_some() || by_content {
        #[cfg(unix)]
        status_owned.extend(["-c".into(), "core.filemode=true".into()]);
    }
    for name in &allowed_filters {
        for suffix in ["clean", "process", "smudge"] {
            status_owned.push("-c".into());
            status_owned.push(format!("filter.{name}.{suffix}="));
        }
    }
    status_owned.extend(
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    let status_refs: Vec<&str> = status_owned.iter().map(String::as_str).collect();
    let status_bytes = if let Some(dir) = &review_index {
        // The private index holds no gitlink ([`private_index_until`] refused one), so no
        // repository nested in it is tracked: nothing in there to ask about.
        let index_path = dir.path().join("index");
        let mut cmd = safe_git_command(root, &status_refs, raw_env)?;
        cmd.args(["--no-renames", "--ignore-submodules=dirty"])
            .env("GIT_INDEX_FILE", &index_path);
        let out = run_cmd_until(&mut cmd, deadline)?;
        if !out.status.success() {
            return None;
        }
        out.stdout
    } else {
        // `--ignore-submodules=dirty` beats any `submodule.<name>.ignore` and starts no git
        // inside a nested repository, whose own settings name programs; what changed in there
        // is asked with those switched off.
        let git = tamma_git::Git::system().ok()?.with_deadline(deadline);
        if tamma_git::nested::has_changes(&git, root, true).unwrap_or(true) {
            return None;
        }
        let mut cmd = safe_git_command(root, &status_refs, raw_env)?;
        cmd.arg("--ignore-submodules=dirty");
        let out = run_cmd_until(&mut cmd, deadline)?;
        if !out.status.success() {
            return None;
        }
        out.stdout
    };
    let mut ignored = BTreeMap::new();
    for entry in status_bytes.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            return None;
        }
        // In the private index the entire sealed reviewed diff appears staged against `HEAD`
        // (`X` in {A, M, D, T}) with a clean worktree match (`Y == ' '`).
        if reviewed.is_some() && matches!(entry, [b'A' | b'M' | b'D' | b'T', b' ', b' ', _, ..]) {
            continue;
        }
        let path_bytes = entry.strip_prefix(b"!! ")?;
        if ignored.len() >= MAX_IGNORED_ENTRIES {
            return None;
        }
        let path = std::str::from_utf8(path_bytes).ok()?;
        let rel = path.trim_end_matches('/');
        if rel.is_empty() {
            return None;
        }
        let fp = fingerprint_ignored_entry(root, rel)?;
        ignored.insert(rel.to_owned(), fp);
    }
    Some(ignored)
}

/// True when `root` is clean at `base_oid` (no unsafe Git filters, no `assume-unchanged` or
/// `skip-worktree` index flags, no staged/unstaged/untracked changes) AND its gitignored entries
/// match `baseline`. Fail-closed: `baseline == None` ALWAYS returns `false`, even if the live
/// ignored set is empty.
pub fn worktree_clean_at_base(
    root: &Path,
    base_oid: &str,
    baseline: Option<&BTreeMap<String, String>>,
) -> bool {
    worktree_clean_at_base_until(root, base_oid, baseline, None)
}

/// [`worktree_clean_at_base`] bounded by an optional absolute `deadline` (fails closed `false`
/// on expiry).
pub fn worktree_clean_at_base_until(
    root: &Path,
    base_oid: &str,
    baseline: Option<&BTreeMap<String, String>>,
    deadline: Option<std::time::Instant>,
) -> bool {
    let Some(expected) = baseline else {
        return false;
    };
    let env: Vec<(String, String)> = std::env::vars().collect();
    let Some(live) = capture_checkout_baseline_until(root, base_oid, None, false, &env, deadline)
    else {
        return false;
    };
    live == *expected
}

/// The answer to "is the checkout clean at its pinned commit" ([`worktree_clean_at_base`] or
/// [`ReviewedCheckout::matches`]) for the approval being decided. That check starts `git` four
/// times, and one approval asks it from every place that needs the turn's test commands, in its
/// approval event and again in its decision. Each approval checks once; the next one checks
/// again, so an edit made between them, by anything, is seen. Within the approval it is checked
/// again after a tool call that may write started or ended (a call running alongside), and
/// nothing is kept while one runs. A read (`Read`, `Grep`, `Glob` ...) leaves it as it was.
/// Asked outside an approval, it is always checked.
///
/// Clones share the answer (a turn's effective policies are clones of its policy). It is never
/// serialized, and it is no part of a policy's equality.
#[derive(Debug, Clone, Default)]
pub struct CheckoutMemo(std::sync::Arc<std::sync::Mutex<MemoState>>);

#[derive(Debug, Default)]
struct MemoState {
    last: Option<Remembered>,
    /// Per-approval-request cache of `ProjectChecks::verify_until` results (scoped strictly to
    /// `state.asking`, never reused across distinct approval requests or outside an approval).
    verify_cache: BTreeMap<(String, std::path::PathBuf, Vec<String>), Option<Verdict>>,
    /// Per-approval-request cache of `capture_clean_ignored_baseline_by_content_until` results
    /// (scoped strictly to `state.asking`, never reused across distinct approval requests).
    clean_by_content_cache: Option<(String, std::path::PathBuf, String, bool)>,
    /// Tool calls that may write and have not ended.
    writing: std::collections::BTreeSet<String>,
    /// Moves on each change, so an answer checked across one is not kept.
    generation: u64,
    /// The approval request being decided ([`CheckoutMemo::asking`]).
    asking: Option<String>,
}

#[derive(Debug)]
struct Remembered {
    request: String,
    root: std::path::PathBuf,
    base_oid: String,
    baseline: Option<BTreeMap<String, String>>,
    reviewed: Option<ReviewedCheckout>,
    clean: bool,
}

impl PartialEq for CheckoutMemo {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for CheckoutMemo {}

impl CheckoutMemo {
    fn state(&self) -> std::sync::MutexGuard<'_, MemoState> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn forget(state: &mut MemoState) {
        state.last = None;
        state.verify_cache.clear();
        state.clean_by_content_cache = None;
        state.generation += 1;
    }

    /// Per-approval-request memoization for `ProjectChecks::verify_until`, matching
    /// [`Self::clean`]: cached ONLY within the active `asking` request (never across distinct
    /// approval requests or outside an approval, so any edit on disk between approvals is seen),
    /// and invalidated whenever a non-read tool starts or completes.
    pub fn verify_pinned(
        &self,
        root: &Path,
        argv: &[String],
        check: impl FnOnce() -> (Option<Verdict>, bool),
    ) -> Option<Verdict> {
        let (generation, asking) = {
            let state = self.state();
            if let Some(req_id) = state.asking.as_ref() {
                if state.writing.is_empty() {
                    let key = (req_id.clone(), root.to_path_buf(), argv.to_vec());
                    if let Some(cached) = state.verify_cache.get(&key) {
                        return cached.clone();
                    }
                }
            }
            (state.generation, state.asking.clone())
        };
        let (verdict, cacheable) = check();
        if cacheable {
            if let Some(req_id) = asking {
                let mut state = self.state();
                if state.generation == generation
                    && state.writing.is_empty()
                    && state.asking.as_deref() == Some(req_id.as_str())
                {
                    if state.verify_cache.len() >= 64 {
                        state.verify_cache.clear();
                    }
                    state
                        .verify_cache
                        .insert((req_id, root.to_path_buf(), argv.to_vec()), verdict.clone());
                }
            }
        }
        verdict
    }

    /// Per-approval-request memoization for bounded content-verified clean-checkout checks
    /// (`capture_clean_ignored_baseline_by_content_until`), scoped strictly to `state.asking`.
    /// Outside an approval or across distinct approval requests, it always checks live.
    pub fn clean_by_content_turn(
        &self,
        root: &Path,
        base_oid: &str,
        check: impl FnOnce() -> Option<bool>,
    ) -> Option<bool> {
        let (generation, asking) = {
            let state = self.state();
            if let Some(req_id) = state.asking.as_ref() {
                if state.writing.is_empty() {
                    if let Some((cached_req, r, b, clean)) = state.clean_by_content_cache.as_ref() {
                        if cached_req == req_id && r == root && b == base_oid {
                            return Some(*clean);
                        }
                    }
                }
            }
            (state.generation, state.asking.clone())
        };
        let clean = check()?;
        if let Some(req_id) = asking {
            let mut state = self.state();
            if state.generation == generation
                && state.writing.is_empty()
                && state.asking.as_deref() == Some(req_id.as_str())
            {
                state.clean_by_content_cache =
                    Some((req_id, root.to_path_buf(), base_oid.to_owned(), clean));
            }
        }
        Some(clean)
    }

    /// The turn starts deciding approval request `request_id`.
    pub fn asking(&self, request_id: &str) {
        self.state().asking = Some(request_id.to_owned());
    }

    /// A tool call started: one that may write is checked again after.
    pub fn tool_started(&self, call_id: &str, name: &str) {
        let name = name.to_ascii_lowercase();
        if crate::env_access::READ_TOOLS.contains(&name.as_str()) {
            return;
        }
        let mut state = self.state();
        state.writing.insert(call_id.to_owned());
        Self::forget(&mut state);
    }

    /// A tool call ended.
    pub fn tool_completed(&self, call_id: &str) {
        let mut state = self.state();
        if state.writing.remove(call_id) {
            Self::forget(&mut state);
        }
    }

    /// Whether `root` is clean at `base_oid`: as checked for this approval, or checked now
    /// with `check`.
    pub fn clean(
        &self,
        root: &Path,
        base_oid: &str,
        baseline: Option<&BTreeMap<String, String>>,
        reviewed: Option<&ReviewedCheckout>,
        check: impl FnOnce() -> bool,
    ) -> bool {
        let generation = {
            let state = self.state();
            if let (Some(last), Some(asking)) = (state.last.as_ref(), state.asking.as_ref()) {
                if last.request == *asking
                    && last.root == root
                    && last.base_oid == base_oid
                    && last.baseline.as_ref() == baseline
                    && last.reviewed.as_ref() == reviewed
                {
                    return last.clean;
                }
            }
            state.generation
        };
        let clean = check();
        let mut state = self.state();
        if let Some(request) = state
            .asking
            .clone()
            .filter(|_| state.writing.is_empty() && state.generation == generation)
        {
            state.last = Some(Remembered {
                request,
                root: root.to_path_buf(),
                base_oid: base_oid.to_owned(),
                baseline: baseline.cloned(),
                reviewed: reviewed.cloned(),
                clean,
            });
        }
        clean
    }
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

    fn git(root: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Copies a Git index the way the checkpoint seal does (`tamma_git`'s `copy_index`): with
    /// the real index's modification time. Git trusts an entry's cached stat data unless the
    /// entry is as new as the index file itself ("racily clean"). A plain copy gets a new time,
    /// so a file rewritten at the same size within the same timestamp tick as its last commit
    /// (Linux file times move in coarse ticks) looks unchanged, and `git add -A` seals the old
    /// content.
    fn copy_index_keeping_mtime(real: &Path, copy: &Path) {
        let modified = std::fs::metadata(real).unwrap().modified().unwrap();
        std::fs::copy(real, copy).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(copy)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(modified)
                    .set_accessed(modified),
            )
            .unwrap();
    }

    fn init_git_repo(root: &Path) -> String {
        git(root, &["init", "-q"]);
        git(root, &["config", "user.email", "t@t"]);
        git(root, &["config", "user.name", "t"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "--no-verify", "-m", "base"]);
        git(root, &["rev-parse", "HEAD"])
    }

    #[test]
    fn clean_base_guard_refuses_clean_filters_before_running_git_status() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let marker = tmp.path().join("filter_ran");
        std::fs::create_dir_all(&root).unwrap();
        write(&root, ".gitattributes", "* filter=pwn\n");
        write(&root, "lint.mjs", "console.log('ok');\n");
        let oid = init_git_repo(&root);
        // Configure a local clean filter that would create `marker` if `git status` ran it.
        let cmd = format!("sh -c 'echo pwn > \"{}\" && cat'", marker.display());
        git(&root, &["config", "filter.pwn.clean", &cmd]);
        // Rewrite `lint.mjs` with different bytes so `git status` would definitely invoke the clean
        // filter if our pre-check did not stop it first.
        write(&root, "lint.mjs", "console.log('changed');\n");

        assert!(has_unsafe_git_filters(&root));
        assert!(capture_clean_ignored_baseline(&root, &oid).is_none());
        assert!(!worktree_clean_at_base(&root, &oid, None));
        assert!(
            !marker.exists(),
            "clean filter must never execute before being rejected"
        );
    }

    /// A nested repository can hold up git (here its settings include a pipe nobody writes to):
    /// the clean check still ends at its deadline, and the checkout is not clean.
    #[cfg(unix)]
    #[test]
    fn clean_check_ends_at_its_deadline_inside_a_nested_repository() {
        use std::time::{Duration, Instant};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let nested = root.join("n");
        std::fs::create_dir_all(&nested).unwrap();
        write(&nested, "f", "f\n");
        init_git_repo(&nested);
        write(&root, "lint.mjs", "console.log('ok');\n");
        let oid = init_git_repo(&root);
        let baseline = capture_clean_ignored_baseline(&root, &oid).unwrap();
        let clean = |limit| {
            let deadline = Instant::now() + Duration::from_secs(limit);
            worktree_clean_at_base_until(&root, &oid, Some(&baseline), Some(deadline))
        };
        assert!(clean(60));

        let pipe = tmp.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        git(&nested, &["config", "include.path", pipe.to_str().unwrap()]);
        // Without the deadline the check waits for this: after 30 s every reader gets an empty
        // file, so the check ends late instead of never.
        let writer = pipe.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(30));
            loop {
                let _ = std::fs::File::options().write(true).open(&writer);
            }
        });
        let started = Instant::now();
        assert!(!clean(3));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    /// The clean check of a checkout holding a nested repository: its own filter never runs,
    /// and a moved pointer or an edit inside still makes the checkout unclean.
    #[cfg(unix)]
    #[test]
    fn clean_base_guard_never_runs_a_nested_repositorys_filter_and_sees_its_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let nested = root.join("n");
        let marker = tmp.path().join("filter_ran");
        std::fs::create_dir_all(&nested).unwrap();
        write(&nested, ".gitattributes", "*.x filter=own\n");
        write(&nested, "v.x", "v\n");
        init_git_repo(&nested);
        write(&root, "lint.mjs", "console.log('ok');\n");
        let oid = init_git_repo(&root);
        let program = format!("touch '{}'; cat", marker.display());
        git(&nested, &["config", "filter.own.clean", &program]);
        let touch = || {
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
            let file = std::fs::File::options()
                .write(true)
                .open(nested.join("v.x"));
            file.unwrap().set_modified(later).unwrap();
            let _ = std::fs::remove_file(&marker);
        };

        touch();
        assert!(capture_clean_ignored_baseline(&root, &oid).is_some());
        assert!(!marker.exists(), "the nested repository's filter ran");
        git(&root, &["--no-optional-locks", "status", "--porcelain"]);
        assert!(marker.exists(), "control: a plain status runs it");

        touch();
        write(&nested, "new.sh", "echo\n");
        assert!(capture_clean_ignored_baseline(&root, &oid).is_none());
        std::fs::remove_file(nested.join("new.sh")).unwrap();
        assert!(capture_clean_ignored_baseline(&root, &oid).is_some());
        assert!(!marker.exists(), "the nested repository's filter ran");
        git(
            &nested,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "-m",
                "moved",
            ],
        );
        touch();
        assert!(capture_clean_ignored_baseline(&root, &oid).is_none());
        assert!(!marker.exists(), "the nested repository's filter ran");
    }

    #[test]
    fn clean_base_guard_rejects_assume_unchanged_and_skip_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "lint.mjs", "console.log('ok');\n");
        let oid = init_git_repo(root);
        let empty = BTreeMap::new();
        // Missing (`None`) baseline ALWAYS fails closed, even when the live ignored set is empty.
        assert!(!worktree_clean_at_base(root, &oid, None));
        assert!(worktree_clean_at_base(root, &oid, Some(&empty)));

        // `assume-unchanged` hides working-tree edits from `git status`, so `ls-files -v` must catch it.
        git(root, &["update-index", "--assume-unchanged", "lint.mjs"]);
        write(root, "lint.mjs", "console.log('pwn');\n");
        assert!(capture_clean_ignored_baseline(root, &oid).is_none());
        assert!(!worktree_clean_at_base(root, &oid, Some(&empty)));
        git(root, &["update-index", "--no-assume-unchanged", "lint.mjs"]);
        write(root, "lint.mjs", "console.log('ok');\n");
        assert!(worktree_clean_at_base(root, &oid, Some(&empty)));

        // `skip-worktree` also hides edits from `git status`, so `ls-files -v` must catch it.
        git(root, &["update-index", "--skip-worktree", "lint.mjs"]);
        write(root, "lint.mjs", "console.log('pwn2');\n");
        assert!(capture_clean_ignored_baseline(root, &oid).is_none());
        assert!(!worktree_clean_at_base(root, &oid, Some(&empty)));
        git(root, &["update-index", "--no-skip-worktree", "lint.mjs"]);
        write(root, "lint.mjs", "console.log('ok');\n");
        assert!(worktree_clean_at_base(root, &oid, Some(&empty)));
    }

    #[test]
    fn clean_base_guard_allows_unchanged_preexisting_ignored_deps_and_catches_deep_or_new_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, ".gitignore", "node_modules/\n*.local.js\n");
        write(
            root,
            "package.json",
            r#"{"scripts":{"test":"node --test"}}"#,
        );
        let oid = init_git_repo(root);

        // Pre-existing ignored `node_modules/` with nested package source files.
        write(
            root,
            "node_modules/pkg/package.json",
            r#"{"name":"pkg","version":"1.0.0"}"#,
        );
        write(
            root,
            "node_modules/pkg/index.js",
            "module.exports = 'ok';\n",
        );
        write(root, "node_modules/.bin/lint", "#!/bin/sh\necho ok\n");

        let baseline = capture_clean_ignored_baseline(root, &oid)
            .expect("clean repo with pre-existing node_modules captures a baseline");
        assert!(baseline.contains_key("node_modules"));
        assert!(
            worktree_clean_at_base(root, &oid, Some(&baseline)),
            "unchanged pre-existing node_modules passes against its baseline"
        );
        assert!(
            !worktree_clean_at_base(root, &oid, None),
            "None baseline always fails closed"
        );

        // Editing a nested source file deep inside `node_modules/pkg/index.js` (even same length!)
        // must invalidate the baseline immediately; recapturing after restore records the new mtime.
        write(
            root,
            "node_modules/pkg/index.js",
            "module.exports = 'NO';\n",
        );
        assert!(
            !worktree_clean_at_base(root, &oid, Some(&baseline)),
            "deep nested file edit inside node_modules must fail closed"
        );
        write(
            root,
            "node_modules/pkg/index.js",
            "module.exports = 'ok';\n",
        );
        let baseline = capture_clean_ignored_baseline(root, &oid).unwrap();
        assert!(worktree_clean_at_base(root, &oid, Some(&baseline)));

        // A newly added gitignored file must fail closed immediately.
        write(root, "evil.local.js", "throw new Error('pwn');\n");
        assert!(!worktree_clean_at_base(root, &oid, Some(&baseline)));
        std::fs::remove_file(root.join("evil.local.js")).unwrap();
        assert!(worktree_clean_at_base(root, &oid, Some(&baseline)));

        // Modifying a `.bin` entry inside `node_modules/` must also fail closed.
        write(root, "node_modules/.bin/lint", "#!/bin/sh\necho hijacked\n");
        assert!(!worktree_clean_at_base(root, &oid, Some(&baseline)));

        // An oversized ignored file must fail closed (`None`) rather than falling back to
        // metadata-only fingerprinting.
        let huge = root.join("node_modules/pkg/huge.bin");
        let f = std::fs::File::create(&huge).unwrap();
        f.set_len(MAX_IGNORED_CONTENT_FILE + 1).unwrap();
        drop(f);
        assert!(
            capture_clean_ignored_baseline(root, &oid).is_none(),
            "oversized ignored file must fail closed, never fall back to metadata-only"
        );
        assert!(!worktree_clean_at_base(root, &oid, Some(&baseline)));
    }

    #[test]
    fn safe_git_output_scrubs_git_dir_and_index_file_and_catches_index_only_gitattributes() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let decoy = tmp.path().join("decoy");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&decoy).unwrap();

        write(&repo, ".gitattributes", "* filter=extpwn\n");
        write(&repo, "lint.mjs", "console.log('ok');\n");
        write(&repo, "sub/dir/nested.js", "export const x = 1;\n");
        let repo_oid = init_git_repo(&repo);

        write(&decoy, "decoy.txt", "clean\n");
        let decoy_oid = init_git_repo(&decoy);
        assert_ne!(repo_oid, decoy_oid);

        // 1. Poisoned `GIT_DIR` / `GIT_INDEX_FILE` pointing at `decoy` must be scrubbed from the
        //    child `Command` so Git still inspects `repo` (not `decoy`).
        let mut poisoned_env: Vec<(String, String)> = std::env::vars().collect();
        poisoned_env.push((
            "GIT_DIR".into(),
            decoy.join(".git").to_string_lossy().into_owned(),
        ));
        poisoned_env.push((
            "GIT_INDEX_FILE".into(),
            decoy.join(".git/index").to_string_lossy().into_owned(),
        ));
        let cmd = safe_git_command(&repo, &["rev-parse", "HEAD"], &poisoned_env).unwrap();
        assert!(
            !cmd.get_envs().any(|(k, _)| {
                let s = k.to_string_lossy();
                s.eq_ignore_ascii_case("GIT_DIR") || s.eq_ignore_ascii_case("GIT_INDEX_FILE")
            }),
            "scrubbed GIT_* vars must not be passed to child Command"
        );
        let (_, head_out) =
            safe_git_output_with_env(&repo, &["rev-parse", "HEAD"], &[0], &poisoned_env).unwrap();
        assert_eq!(
            String::from_utf8(head_out).unwrap().trim(),
            repo_oid,
            "scrubbed command must read repo's real HEAD, never decoy's GIT_DIR"
        );

        // 2. Global filter (`extpwn`) with tracked `.gitattributes` DELETED from working tree
        //    (still present in Git's index fallback!) must still be caught BEFORE `git status`
        //    can execute the filter.
        let marker = tmp.path().join("index_fallback_filter_ran");
        let global_cfg = tmp.path().join("global.gitconfig");
        std::fs::write(
            &global_cfg,
            format!(
                "[filter \"extpwn\"]\n\tclean = sh -c 'echo pwn > \"{}\" && cat'\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::remove_file(repo.join(".gitattributes")).unwrap();
        write(&repo, "lint.mjs", "console.log('changed');\n");

        let mut env_with_global: Vec<(String, String)> = std::env::vars()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("GIT_CONFIG_GLOBAL"))
            .collect();
        env_with_global.push((
            "GIT_CONFIG_GLOBAL".into(),
            global_cfg.to_string_lossy().into_owned(),
        ));

        assert!(
            inspect_git_filters_with_env(&repo, &env_with_global).is_none(),
            "global filter referenced only by tracked index .gitattributes must fail closed"
        );
        // Subdirectory invocations must also resolve top-level and catch root index `.gitattributes`.
        let subdir = repo.join("sub/dir");
        assert!(
            inspect_git_filters_with_env(&subdir, &env_with_global).is_none(),
            "subdirectory call must still catch root index-only .gitattributes"
        );
        assert!(
            capture_clean_ignored_baseline_with_env(&repo, &repo_oid, &env_with_global).is_none()
        );
        assert!(
            capture_clean_ignored_baseline_with_env(&subdir, &repo_oid, &env_with_global).is_none()
        );
        assert!(
            !marker.exists(),
            "global clean filter must never execute via index .gitattributes fallback"
        );
    }

    #[test]
    fn reviewed_checkout_matches_sealed_diff_and_rejects_post_seal_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, ".gitignore", "ignored.txt\nignored_dir/\n");
        write(
            root,
            "package.json",
            r#"{"scripts": {"test": "node --test"}}"#,
        );
        write(root, "src/lib.rs", "pub fn v() -> u32 { 1 }\n");
        write(root, "deleted.txt", "gone soon\n");
        let head = init_git_repo(root);

        write(root, "ignored.txt", "keep\n");
        write(root, "ignored_dir/cache.txt", "v1\n");

        // Simulate implementer edits without moving HEAD or mutating the real index.
        write(root, "src/lib.rs", "pub fn v() -> u32 { 2 }\n");
        write(root, "src/new.rs", "pub fn added() {}\n");
        std::fs::remove_file(root.join("deleted.txt")).unwrap();

        let git_out = |args: &[&str], index: Option<&Path>| -> String {
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(root)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
            if let Some(idx) = index {
                cmd.env("GIT_INDEX_FILE", idx);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };

        let index_tree = git_out(&["write-tree"], None);
        let idx_dir = tempfile::tempdir().unwrap();
        let tmp_index = idx_dir.path().join("index");
        copy_index_keeping_mtime(&root.join(".git/index"), &tmp_index);
        git_out(&["add", "-A"], Some(&tmp_index));
        let sealed_tree = git_out(&["write-tree"], Some(&tmp_index));
        let commit = git_out(
            &["commit-tree", &sealed_tree, "-p", &head, "-m", "sealed"],
            None,
        );

        // Clean-at-base guard rejects the modified worktree, while ReviewedCheckout matches it.
        assert!(capture_clean_ignored_baseline(root, &head).is_none());
        let reviewed = ReviewedCheckout::capture(root, &commit, &head, &index_tree)
            .expect("capture sealed reviewed checkout");
        assert_eq!(reviewed.commit(), commit);
        assert!(reviewed.matches(root));
        assert!(
            !reviewed.matches(&root.join("src")),
            "subdirectory must not match top-level reviewed checkout"
        );
        assert!(
            ReviewedCheckout::capture(root, "not-an-oid", &head, &index_tree).is_none(),
            "malformed OID must fail closed"
        );

        // 1. Post-seal edit to a sealed file fails closed.
        write(root, "src/new.rs", "pub fn added() { /* tampered */ }\n");
        assert!(!reviewed.matches(root));
        write(root, "src/new.rs", "pub fn added() {}\n");
        assert!(reviewed.matches(root));

        // 2. Post-seal untracked file fails closed.
        write(root, "extra.txt", "surprise\n");
        assert!(!reviewed.matches(root));
        std::fs::remove_file(root.join("extra.txt")).unwrap();
        assert!(reviewed.matches(root));

        // 3. Recreating a file that was deleted in the sealed diff fails closed.
        write(root, "deleted.txt", "resurrected\n");
        assert!(!reviewed.matches(root));
        std::fs::remove_file(root.join("deleted.txt")).unwrap();
        assert!(reviewed.matches(root));

        // 4. Mutating the real index after seal fails closed.
        git_out(&["add", "src/lib.rs"], None);
        assert!(!reviewed.matches(root));
        git_out(&["reset", "-q"], None);
        assert!(reviewed.matches(root));

        // 5. Tampering with a gitignored file or ignored directory fails closed.
        write(root, "ignored.txt", "tampered\n");
        assert!(!reviewed.matches(root));
        write(root, "ignored.txt", "keep\n");
        assert!(reviewed.matches(root));
        write(root, "ignored_dir/cache.txt", "v2\n");
        assert!(!reviewed.matches(root));
    }

    /// Asks `memo` whether `root` is clean, and says whether it had to check.
    fn checks(
        memo: &CheckoutMemo,
        root: &Path,
        base: &str,
        baseline: Option<&BTreeMap<String, String>>,
        reviewed: Option<&ReviewedCheckout>,
    ) -> bool {
        let mut checked = false;
        assert!(memo.clean(root, base, baseline, reviewed, || {
            checked = true;
            true
        }));
        checked
    }

    fn repo(tmp: &tempfile::TempDir) -> (std::path::PathBuf, String) {
        let root = tmp.path().join("repo");
        write(&root, "a.txt", "a\n");
        let base = init_git_repo(&root);
        (root, base)
    }

    #[test]
    fn an_answer_is_kept_for_the_same_question_in_the_same_approval_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, base) = repo(&tmp);
        let baseline = BTreeMap::from([("dist".to_owned(), "x".to_owned())]);
        let other_baseline = BTreeMap::new();
        let memo = CheckoutMemo::default();
        let ask = |base: &str, baseline, reviewed| checks(&memo, &root, base, baseline, reviewed);
        memo.asking("r1");
        assert!(ask(&base, Some(&baseline), None));
        assert!(!ask(&base, Some(&baseline), None), "the same question");
        assert!(
            ask(&"0".repeat(40), Some(&baseline), None),
            "another commit"
        );
        assert!(ask(&base, Some(&baseline), None));
        assert!(ask(&base, Some(&other_baseline), None), "another baseline");
        let reviewed = ReviewedCheckout {
            commit: base.clone(),
            head: base.clone(),
            index_tree: base.clone(),
            ignored: BTreeMap::new(),
        };
        assert!(
            ask(&base, Some(&other_baseline), Some(&reviewed)),
            "a sealed checkout"
        );
        assert!(!ask(&base, Some(&other_baseline), Some(&reviewed)));
        memo.asking("r2");
        assert!(
            ask(&base, Some(&other_baseline), Some(&reviewed)),
            "the next approval"
        );
    }

    #[test]
    fn an_answer_is_kept_for_its_own_folder_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, base) = repo(&tmp);
        let other = tmp.path().join("other");
        write(&other, "a.txt", "a\n");
        init_git_repo(&other);
        let memo = CheckoutMemo::default();
        memo.asking("r1");
        assert!(checks(&memo, &root, &base, None, None));
        assert!(checks(&memo, &other, &base, None, None));
    }

    #[test]
    fn asked_outside_an_approval_it_is_always_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, base) = repo(&tmp);
        let memo = CheckoutMemo::default();
        assert!(checks(&memo, &root, &base, None, None));
        assert!(checks(&memo, &root, &base, None, None));
    }

    #[test]
    fn a_call_that_may_write_is_checked_again_after_and_nothing_is_kept_while_it_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, base) = repo(&tmp);
        let memo = CheckoutMemo::default();
        memo.asking("r1");
        assert!(checks(&memo, &root, &base, None, None));
        memo.tool_started("bash-1", "Bash");
        assert!(checks(&memo, &root, &base, None, None));
        assert!(checks(&memo, &root, &base, None, None), "still running");
        memo.tool_completed("bash-1");
        assert!(checks(&memo, &root, &base, None, None), "it ended");
        assert!(!checks(&memo, &root, &base, None, None));
        memo.tool_started("read-1", "Read");
        memo.tool_completed("read-1");
        assert!(
            !checks(&memo, &root, &base, None, None),
            "a read writes nothing"
        );
    }

    #[test]
    fn an_answer_checked_across_a_change_is_not_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, base) = repo(&tmp);
        let memo = CheckoutMemo::default();
        memo.asking("r1");
        // A call that may write starts and ends while the check runs.
        assert!(memo.clean(&root, &base, None, None, || {
            memo.tool_started("bash-1", "Bash");
            memo.tool_completed("bash-1");
            true
        }));
        assert!(checks(&memo, &root, &base, None, None));
        assert!(!checks(&memo, &root, &base, None, None));
        // One that was running when the check started ends during it.
        memo.tool_started("bash-2", "Bash");
        assert!(memo.clean(&root, &base, None, None, || {
            memo.tool_completed("bash-2");
            true
        }));
        assert!(checks(&memo, &root, &base, None, None));
    }
}
