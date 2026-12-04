//! What a commit's (or push's) git hooks would run, read from the hook setup and classified
//! command by command through the command map (`git-commit-push`).
//!
//! The owner's rule: check the hooks, and decide by what they run. Every hook git would run for
//! the step is read (never run) and resolved into the commands it runs:
//!
//! * `.git/hooks/*` (or the `core.hooksPath` folder) POSIX shell scripts;
//! * husky: its own shims and runner (recognized by their exact published content, 8.0.0 to
//!   9.1.7), then the person's `.husky/<hook>` script;
//! * lefthook: its generated shim (every line from its published template), then the hook's
//!   jobs in `lefthook.yml` (or `.yaml`, `.json`, `.toml`, and the `-local` files);
//! * pre-commit: its generated shim, then the `repo: local` hooks of `.pre-commit-config.yaml`
//!   (a remote repository's hooks can't be read here);
//! * lint-staged's config (`package.json` or a `.lintstagedrc` JSON or YAML file);
//! * the `package.json` scripts all of these call (`npm run x`, `pnpm x`, `yarn x`, `bun run
//!   x`, with their `pre`/`post` scripts), local bins (`npx x`), and shell script files, each
//!   read in turn, up to [`MAX_DEPTH`] deep.
//!
//! Scripts are split into commands by the command map's shell normalizer, and each command is
//! classified as if the agent ran it in the checkout ([`check_shell_command`]). A command that
//! hands off to others (an `npm run`, `lint-staged`) keeps its own level and adds theirs; only
//! `npx`-style launchers of a local bin are replaced by the bin they launch. A hook's level is
//! the highest of its commands. Until the sandbox (#316) is verified, `sandbox_verified` is
//! false, so anything that runs project code is raised as the command map raises it
//! (`raised_by: no_sandbox`, 85).
//!
//! Anything that can't be resolved is [`Opaque`] and asks at [`OPAQUE_LEVEL`] (85): a binary,
//! another interpreter, a remote pre-commit repository, a JavaScript config, a dynamic
//! construct, an unknown runner, a file outside the repository (a symlink out of it is never
//! followed), or a depth, size or count limit.
//!
//! Reads stay inside the checkout (and, for the hook programs themselves, the repository's git
//! folders), each capped at [`MAX_FILE_BYTES`]. Nothing is executed. Commands and names stay
//! on this computer: they go on the person's card only; events get [`HookReport::summary`]
//! (closed codes and counts).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tamma_decide::matrix::{
    check_shell_command, join_shell_parts, shell_parts, shipped_matrix, CommandMap, MatchContext,
    ShellPart,
};

/// Largest file read (a bigger one is [`Opaque::Size`]).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Deepest chain of scripts calling scripts (a hook is depth 0).
pub const MAX_DEPTH: usize = 6;
/// Most files read for one check.
pub const MAX_FILES: usize = 96;
/// Most commands listed for one check.
pub const MAX_COMMANDS: usize = 256;
/// The level of anything that can't be resolved.
pub const OPAQUE_LEVEL: u8 = 85;
/// Most folders searched for lint-staged configs (the staged files' folders and their parents).
const MAX_CONFIG_DIRS: usize = 512;
/// Stands in for the file names a tool appends (staged files, the message file).
const FILES_WORD: &str = "staged-file";
/// Longest command text kept for the card.
const MAX_SHOWN: usize = 400;

/// Which git step the hooks are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookOp {
    Commit,
    Push,
}

impl HookOp {
    /// The hooks git may run for the step.
    pub fn hooks(self) -> &'static [&'static str] {
        match self {
            Self::Commit => &[
                "pre-commit",
                "prepare-commit-msg",
                "commit-msg",
                "post-commit",
                "post-index-change",
                "reference-transaction",
            ],
            Self::Push => &["pre-push", "reference-transaction"],
        }
    }
}

/// Why part of the hook setup couldn't be resolved (a closed code).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Opaque {
    /// Not text: a compiled program.
    Binary,
    /// A script for another interpreter (node, python, …).
    NotShell,
    /// A pre-commit hook from a remote repository.
    RemoteRepo,
    /// Something only known when it runs: a variable, an unread shell construct, an unknown
    /// folder, a bin that would be downloaded.
    Dynamic,
    /// Scripts calling scripts past [`MAX_DEPTH`].
    Depth,
    /// A file past [`MAX_FILE_BYTES`].
    Size,
    /// Outside the repository (a symlink out of it, a global hooks folder, a file in the home
    /// folder a runner would load).
    Outside,
    /// There, but not readable.
    Unreadable,
    /// A config, runner or language Tamma doesn't read (a JavaScript config, an unknown runner
    /// version, a pre-commit `python` hook).
    Unsupported,
    /// Too many files or commands.
    Limit,
}

impl Opaque {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::NotShell => "not_shell",
            Self::RemoteRepo => "remote_repo",
            Self::Dynamic => "dynamic",
            Self::Depth => "depth",
            Self::Size => "size",
            Self::Outside => "outside",
            Self::Unreadable => "unreadable",
            Self::Unsupported => "unsupported",
            Self::Limit => "limit",
        }
    }
}

/// One command a hook would run, as the person's card shows it (local only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookCommand {
    /// The git hook.
    pub hook: String,
    /// Where it comes from, outermost first (a file, `lint-staged *.ts`, `npm run lint`).
    pub via: Vec<String>,
    /// The command.
    pub command: String,
    pub action_id: String,
    pub level: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
}

/// Part of the hook setup that couldn't be resolved (local only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpaqueStep {
    pub hook: String,
    pub via: Vec<String>,
    pub code: Opaque,
}

/// What the hooks for one step would run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookReport {
    /// The git hooks that would run, by name.
    pub hooks: Vec<String>,
    pub commands: Vec<HookCommand>,
    pub opaque: Vec<OpaqueStep>,
    /// A digest of everything read and found: an answer covers exactly this.
    pub digest: String,
}

impl HookReport {
    /// Whether any hook would run.
    pub fn any(&self) -> bool {
        !self.hooks.is_empty()
    }

    /// The hooks' level: the highest of their commands, [`OPAQUE_LEVEL`] at least when
    /// anything is opaque (`1` when they run nothing).
    pub fn level(&self) -> u8 {
        let commands = self.commands.iter().map(|c| c.level).max().unwrap_or(1);
        let opaque = if self.opaque.is_empty() {
            1
        } else {
            OPAQUE_LEVEL
        };
        commands.max(opaque).max(1)
    }

    /// The command map action of the highest command (`shell.opaque` when an opaque step is
    /// higher).
    pub fn top_action(&self) -> &str {
        match self.commands.iter().max_by_key(|c| c.level) {
            Some(c) if self.opaque.is_empty() || c.level >= OPAQUE_LEVEL => &c.action_id,
            _ if !self.opaque.is_empty() => tamma_decide::matrix::SHELL_OPAQUE,
            _ => "",
        }
    }

    /// Closed codes and counts, for events and run outputs.
    pub fn summary(&self) -> Value {
        let codes: BTreeSet<&str> = self.opaque.iter().map(|o| o.code.as_str()).collect();
        let raised: BTreeSet<&str> = self
            .commands
            .iter()
            .filter_map(|c| c.raised_by.as_deref())
            .filter(|r| RAISED_CODES.contains(r))
            .collect();
        json!({
            "hooks": self.hooks.len(),
            "commands": self.commands.len(),
            "opaque": self.opaque.len(),
            "opaque_codes": codes,
            "raised_by": raised,
            "level": self.level(),
        })
    }

    /// What the person's card lists: every command and opaque step (local only).
    pub fn card(&self) -> Value {
        json!({
            "hooks": self.hooks,
            "commands": self.commands,
            "opaque": self.opaque,
            "level": self.level(),
        })
    }
}

/// The command map's `raised_by` codes (anything else is left out of events).
const RAISED_CODES: &[&str] = &[
    "outside",
    "remote",
    "network",
    "elevated",
    "protected_path",
    "write_then_read",
    "no_sandbox",
];

/// What [`resolve`] reads.
#[derive(Debug, Clone)]
pub struct HookInput<'a> {
    /// The checkout's top level.
    pub top: &'a Path,
    /// The folder git runs hooks from.
    pub hooks_dir: &'a Path,
    /// The repository's git folders (its own and the common one): hook programs may live there.
    pub git_dirs: &'a [PathBuf],
    pub op: HookOp,
    /// The staged paths (relative to `top`): lint-staged reads the configs nearest to them.
    pub staged: &'a [String],
    /// The home folder and `XDG_CONFIG_HOME`, for the startup files husky loads from there
    /// (only checked for being there, never read).
    pub home: Option<PathBuf>,
    pub xdg_config: Option<PathBuf>,
    /// Whether the agent's sandbox is verified (#316). False until it exists.
    pub sandbox_verified: bool,
}

/// Reads the hooks git would run for `input.op` and what they run.
pub fn resolve(input: &HookInput<'_>) -> HookReport {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let top = canon(input.top);
    let mut r = Resolver {
        top: top.clone(),
        git_dirs: input.git_dirs.iter().map(|d| canon(d)).collect(),
        staged: input.staged,
        home: input.home.clone(),
        xdg_config: input.xdg_config.clone(),
        sandbox_verified: input.sandbox_verified,
        files: 0,
        hash: Sha256::new(),
        report: HookReport::default(),
        limit_hit: false,
    };
    let dir = canon(input.hooks_dir);
    r.hash.update(dir.to_string_lossy().as_bytes());
    r.hash.update([0]);
    let inside = dir.starts_with(&r.top) || r.git_dirs.iter().any(|g| dir.starts_with(g));
    if !inside {
        // A hooks folder outside the repository (a global `core.hooksPath`) is never listed.
        if dir.is_dir() {
            r.report.hooks.push("hooks".to_owned());
            r.opaque("hooks", &[], Opaque::Outside);
        }
        r.report.digest = hex::encode(r.hash.finalize());
        return r.report;
    }
    for (hook, file) in hook_entries(&dir, input.op) {
        r.report.hooks.push(hook.clone());
        let label = r.label(&file);
        if file.file_name().and_then(|n| n.to_str()) != Some(hook.as_str()) {
            // `pre-commit.old` and the like: run by a hook manager, in a way not read here.
            r.opaque(&hook, &[label], Opaque::Unsupported);
            continue;
        }
        r.hook_file(&hook, &dir, &file, label);
    }
    r.report.hooks.sort();
    r.report.hooks.dedup();
    r.report.digest = hex::encode(r.hash.finalize());
    r.report
}

/// The hook files in `dir` for `op`: `<hook>` and `<hook>.*` (but `.sample`).
fn hook_entries(dir: &Path, op: HookOp) -> Vec<(String, PathBuf)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sample") {
            continue;
        }
        for hook in op.hooks() {
            let matches = name == *hook
                || name
                    .strip_prefix(hook)
                    .is_some_and(|rest| rest.starts_with('.'));
            if matches && !entry.path().is_dir() {
                out.push(((*hook).to_owned(), entry.path()));
            }
        }
    }
    out.sort();
    out
}

struct Resolver<'a> {
    top: PathBuf,
    git_dirs: Vec<PathBuf>,
    staged: &'a [String],
    home: Option<PathBuf>,
    xdg_config: Option<PathBuf>,
    sandbox_verified: bool,
    files: usize,
    hash: Sha256,
    report: HookReport,
    limit_hit: bool,
}

/// How a read went.
enum Got {
    Text(String),
    Missing,
    Opaque(Opaque),
}

/// husky's runner (`.husky/_/h`), by version: SHA-256 of the published file.
const HUSKY_RUNNERS: &[&str] = &[
    "d6aaa6f3f7c11008c525e649161df4a93152f1e55d0887fa1d7b8d622735d380", // 9.0.1
    "b02cb91cab7125a9e906be723a1b85297fc435a8307d429ae845546b4ee0ecde", // 9.0.2–9.0.5
    "9db5d129c4eb822a773157d98cd8fb8f1b156b85e3193117fefe527ca6d45e91", // 9.0.6
    "3b2cb21335e544b4ebce658ca47af4a69d2c77026cc4d3f8b2227c34d062b207", // 9.0.7–9.0.10
    "548990e1c11285694096184993d907b258d41235461a7ca2551e3b53ff9d3a38", // 9.0.11
    "c029a943acea5d6e2ddbaa271a1fb22c2da55d56b5c6fb59ca804ac9a4018708", // 9.1.0–9.1.1
    "ae3413a8fe2b39372de48bdc9691f42055f089c0c7529834b2fb07a131585b6a", // 9.1.2
    "70200b200ca709b0622784f93839a5b2872333a917a09afddefd7dc2d8cdc680", // 9.1.3–9.1.7
];

/// husky 8's `.husky/_/husky.sh` (sourced by each hook), and husky 9's stub of it.
const HUSKY_SOURCED: &[&str] = &[
    "43ae1bb12191b67338ce4f60f4bbeef1e787937e7872f0253a17745c79a5f729", // 8.0.0
    "c1641b48a19909e308e8f203af9e945932a7a28dedc22d87f1ac070337cfdadb", // 8.0.1–8.0.3
    "ce73c58739f81ba56686a0be0d956abcfde81f63662ee5769581a82d6b9bee91", // 9.1.2–9.1.3 stub
    "21122903fca7209a13c991e5be68780636e28f1b8f0ae7ea07ed0065dfe37268", // 9.1.4–9.1.7 stub
];

/// husky 9's per-hook shims (`.husky/_/<hook>`).
const HUSKY_SHIMS: &[&str] = &[
    "#!/usr/bin/env sh\n. \"${0%/*}/h\"",
    "#!/usr/bin/env sh\n. \"$(dirname \"$0\")/h\"",
];

/// The line husky 8 hooks start with.
const HUSKY_SOURCE_LINES: &[&str] = &[
    ". \"$(dirname -- \"$0\")/_/husky.sh\"",
    ". \"$(dirname \"$0\")/_/husky.sh\"",
];

/// pre-commit's generated hook outside its templated lines.
const PRE_COMMIT_SHIM_HEAD: &str = "#!/usr/bin/env bash\n# File generated by pre-commit: https://pre-commit.com\n# ID: 138fd403232d2ddd5efb44317e38bf03\n\n# start templated\n";
const PRE_COMMIT_SHIM_TAIL: &str = "# end templated\n\nHERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nARGS+=(--hook-dir \"$HERE\" -- \"$@\")\n\nif [ -x \"$INSTALL_PYTHON\" ]; then\n    exec \"$INSTALL_PYTHON\" -mpre_commit \"${ARGS[@]}\"\nelif command -v pre-commit > /dev/null; then\n    exec pre-commit \"${ARGS[@]}\"\nelse\n    echo '`pre-commit` not found.  Did you forget to activate your virtualenv?' 1>&2\n    exit 1\nfi\n";

/// Every line of lefthook's generated hook (its published template, without a `rc` file or a
/// custom `lefthook` path), trimmed. A shim is recognized when it holds only these and ends
/// with `call_lefthook run "<hook>" "$@"`.
const LEFTHOOK_LINES: &[&str] = &[
    "#!/bin/sh",
    "if [ \"$LEFTHOOK_VERBOSE\" = \"1\" -o \"$LEFTHOOK_VERBOSE\" = \"true\" ]; then",
    "set -x",
    "fi",
    "if [ \"$LEFTHOOK\" = \"0\" ]; then",
    "exit 0",
    "call_lefthook()",
    "{",
    "}",
    "if test -n \"$LEFTHOOK_BIN\"",
    "then",
    "\"$LEFTHOOK_BIN\" \"$@\"",
    "elif lefthook -h >/dev/null 2>&1",
    "lefthook \"$@\"",
    "else",
    "dir=\"$(git rev-parse --show-toplevel)\"",
    "osArch=$(uname | tr '[:upper:]' '[:lower:]')",
    "cpuArch=$(uname -m | sed 's/aarch64/arm64/;s/x86_64/x64/')",
    "if test -f \"$dir/node_modules/lefthook-${osArch}-${cpuArch}/bin/lefthook\"",
    "\"$dir/node_modules/lefthook-${osArch}-${cpuArch}/bin/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/@evilmartians/lefthook/bin/lefthook-${osArch}-${cpuArch}/lefthook\"",
    "\"$dir/node_modules/@evilmartians/lefthook/bin/lefthook-${osArch}-${cpuArch}/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/@evilmartians/lefthook-installer/bin/lefthook\"",
    "\"$dir/node_modules/@evilmartians/lefthook-installer/bin/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/lefthook/bin/index.js\"",
    "\"$dir/node_modules/lefthook/bin/index.js\" \"$@\"",
    "elif go tool lefthook -h >/dev/null 2>&1",
    "go tool lefthook \"$@\"",
    "elif bundle exec lefthook -h >/dev/null 2>&1",
    "bundle exec lefthook \"$@\"",
    "elif yarn lefthook -h >/dev/null 2>&1",
    "yarn lefthook \"$@\"",
    "elif pnpm lefthook -h >/dev/null 2>&1",
    "pnpm lefthook \"$@\"",
    "elif swift package lefthook >/dev/null 2>&1",
    "swift package --build-path .build/lefthook --disable-sandbox lefthook \"$@\"",
    "elif command -v mint >/dev/null 2>&1",
    "mint run csjones/lefthook-plugin \"$@\"",
    "elif uv run lefthook -h >/dev/null 2>&1",
    "uv run lefthook \"$@\"",
    "elif composer exec lefthook -- -h >/dev/null 2>&1",
    "composer exec lefthook -- \"$@\"",
    "elif mise exec -- lefthook -h >/dev/null 2>&1",
    "mise exec -- lefthook \"$@\"",
    "elif devbox run lefthook -h >/dev/null 2>&1",
    "devbox run lefthook \"$@\"",
    "echo \"Can't find lefthook in PATH\"",
    "echo \"ERROR: Operation is aborted due to lefthook settings.\"",
    "echo \"Make sure lefthook is available in your environment and re-try.\"",
    "echo \"To skip these checks use --no-verify git argument or set LEFTHOOK=0 env variable.\"",
    "exit 1",
];

/// Interpreters read as POSIX shell.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ash", "ksh"];

/// pnpm's and yarn's own commands: `pnpm <name>` runs a script only when `<name>` is none of these.
const PM_BUILTINS: &[&str] = &[
    "add",
    "audit",
    "bin",
    "cache",
    "cat-file",
    "cat-index",
    "ci",
    "config",
    "create",
    "dedupe",
    "deploy",
    "dlx",
    "doctor",
    "env",
    "exec",
    "fetch",
    "find-hash",
    "i",
    "import",
    "info",
    "init",
    "install",
    "install-test",
    "it",
    "licenses",
    "link",
    "list",
    "ls",
    "outdated",
    "pack",
    "patch",
    "patch-commit",
    "prune",
    "publish",
    "rebuild",
    "remove",
    "rm",
    "root",
    "run",
    "server",
    "setup",
    "store",
    "unlink",
    "up",
    "update",
    "upgrade",
    "version",
    "why",
    "workspace",
    "workspaces",
];

/// npm's script lifecycle shortcuts (`npm test` runs the `test` script).
const LIFECYCLE: &[&str] = &["test", "start", "stop", "restart"];

/// lint-staged's config files (cosmiconfig names).
const LINT_STAGED_FILES: &[&str] = &[
    ".lintstagedrc",
    ".lintstagedrc.json",
    ".lintstagedrc.yaml",
    ".lintstagedrc.yml",
    ".lintstagedrc.js",
    ".lintstagedrc.cjs",
    ".lintstagedrc.mjs",
    ".lintstagedrc.ts",
    ".lintstagedrc.mts",
    ".lintstagedrc.cts",
    "lint-staged.config.js",
    "lint-staged.config.cjs",
    "lint-staged.config.mjs",
    "lint-staged.config.ts",
    "lint-staged.config.mts",
    "lint-staged.config.cts",
];

/// lefthook's config files, main then local.
const LEFTHOOK_FILES: &[&str] = &[
    "lefthook.yml",
    "lefthook.yaml",
    "lefthook.json",
    "lefthook.jsonc",
    "lefthook.toml",
    ".lefthook.yml",
    ".lefthook.yaml",
    ".lefthook.json",
    ".lefthook.jsonc",
    ".lefthook.toml",
    ".config/lefthook.yml",
    ".config/lefthook.yaml",
    ".config/lefthook.json",
    ".config/lefthook.jsonc",
    ".config/lefthook.toml",
    "lefthook-local.yml",
    "lefthook-local.yaml",
    "lefthook-local.json",
    "lefthook-local.jsonc",
    "lefthook-local.toml",
    ".lefthook-local.yml",
    ".lefthook-local.yaml",
    ".lefthook-local.json",
    ".lefthook-local.jsonc",
    ".lefthook-local.toml",
];

/// pre-commit's stage names for the git hooks (with their old names).
fn pre_commit_stage_matches(stage: &str, hook: &str) -> bool {
    let stage = match stage {
        "commit" => "pre-commit",
        "push" => "pre-push",
        "merge-commit" => "pre-merge-commit",
        s => s,
    };
    stage == hook
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A word as the shell would need it written to mean the same thing again.
fn quote(word: &str, dynamic: bool) -> String {
    if dynamic {
        // Keep the expansion: double quotes, escaping only what they treat specially.
        let mut out = String::from("\"");
        for c in word.chars() {
            if matches!(c, '"' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        return out;
    }
    shlex::try_quote(word).map_or_else(|_| "''".to_owned(), |q| q.into_owned())
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// Whether the script's `#!` line names a POSIX shell (a script without one is run by `sh`).
fn shell_script(text: &str) -> bool {
    let Some(first) = text.lines().next() else {
        return true;
    };
    let Some(rest) = first.strip_prefix("#!") else {
        return true;
    };
    let mut words: Vec<&str> = rest.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    let mut prog = words.remove(0);
    if prog == "/usr/bin/env" || prog == "/bin/env" {
        if words.is_empty() {
            return false;
        }
        prog = words.remove(0);
    }
    let name = prog.rsplit('/').next().unwrap_or(prog);
    SHELLS.contains(&name)
        && words.iter().all(|w| {
            w.len() > 1
                && w.starts_with('-')
                && w[1..].chars().all(|c| matches!(c, 'e' | 'u' | 'x'))
        })
}

/// `base` joined with `rel` without touching the disk, `None` when it climbs out of `top`.
fn join_inside(top: &Path, base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = Path::new(rel);
    let start = if rel.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    let mut out = start;
    for c in rel.components() {
        match c {
            Component::RootDir => out = PathBuf::from("/"),
            Component::Prefix(p) => out = PathBuf::from(p.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out.starts_with(top).then_some(out)
}

/// A config file's content as JSON (YAML, JSON and TOML).
fn parse_config(name: &str, text: &str) -> Option<Value> {
    if name.ends_with(".toml") {
        let v: toml::Value = toml::from_str(text).ok()?;
        return serde_json::to_value(v).ok();
    }
    if name.ends_with(".json") || name == "package.json" {
        return serde_json::from_str(text).ok();
    }
    serde_yaml_ng::from_str::<Value>(text).ok()
}

impl Resolver<'_> {
    /// A path as the card shows it: relative to the checkout (or the git folder).
    fn label(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.top) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        for g in &self.git_dirs {
            if let Ok(rel) = path.strip_prefix(g) {
                return format!(".git/{}", rel.to_string_lossy().replace('\\', "/"));
            }
        }
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn opaque(&mut self, hook: &str, via: &[String], code: Opaque) {
        self.hash.update(b"opaque\0");
        self.hash.update(code.as_str().as_bytes());
        self.hash.update([0]);
        let step = OpaqueStep {
            hook: hook.to_owned(),
            via: via.to_vec(),
            code,
        };
        if !self.report.opaque.contains(&step) {
            self.report.opaque.push(step);
        }
    }

    /// Reads `path` if it is a file inside the checkout (or, with `git`, a git folder),
    /// following no symlink out of them, within the size and count limits.
    fn read(&mut self, path: &Path, git: bool) -> Got {
        let label = self.label(path);
        self.hash.update(label.as_bytes());
        self.hash.update([0]);
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            self.hash.update(b"missing\0");
            return Got::Missing;
        };
        let Ok(canon) = std::fs::canonicalize(path) else {
            return Got::Opaque(if meta.file_type().is_symlink() {
                Opaque::Outside
            } else {
                Opaque::Unreadable
            });
        };
        let inside = canon.starts_with(&self.top)
            || (git && self.git_dirs.iter().any(|g| canon.starts_with(g)));
        if !inside {
            return Got::Opaque(Opaque::Outside);
        }
        let Ok(meta) = std::fs::metadata(&canon) else {
            return Got::Opaque(Opaque::Unreadable);
        };
        if !meta.is_file() {
            return Got::Opaque(Opaque::Unreadable);
        }
        if meta.len() > MAX_FILE_BYTES {
            return Got::Opaque(Opaque::Size);
        }
        if self.files >= MAX_FILES {
            return Got::Opaque(Opaque::Limit);
        }
        self.files += 1;
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&canon)
            .and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes));
        if read.is_err() {
            return Got::Opaque(Opaque::Unreadable);
        }
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Got::Opaque(Opaque::Size);
        }
        self.hash.update(sha(&bytes).as_bytes());
        self.hash.update([0]);
        if bytes.contains(&0) {
            return Got::Opaque(Opaque::Binary);
        }
        match String::from_utf8(bytes) {
            Ok(text) => Got::Text(text.replace("\r\n", "\n")),
            Err(_) => Got::Opaque(Opaque::Binary),
        }
    }

    /// The raw digest of a file inside the checkout or a git folder (`None`: missing or not
    /// a readable file there).
    fn digest_of(&mut self, path: &Path) -> Option<String> {
        match self.read(path, true) {
            Got::Text(t) => Some(sha(t.as_bytes())),
            _ => None,
        }
    }

    /// A file a runner loads from the home folder: there means opaque (it is never read).
    fn home_files_absent(&mut self, hook: &str, via: &[String], files: &[PathBuf]) -> bool {
        for f in files {
            if std::fs::symlink_metadata(f).is_ok() {
                self.opaque(hook, via, Opaque::Outside);
                return false;
            }
        }
        true
    }

    fn husky_home_files(&self, v8: bool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(home) = &self.home {
            out.push(home.join(".huskyrc"));
            if !v8 {
                out.push(home.join(".huskyrc.sh"));
                out.push(home.join(".config/husky/init.sh"));
            }
        }
        if !v8 {
            if let Some(x) = &self.xdg_config {
                out.push(x.join("husky/init.sh"));
            }
        }
        out
    }

    /// One hook program git would run.
    fn hook_file(&mut self, hook: &str, dir: &Path, file: &Path, label: String) {
        let via = vec![label];
        let text = match self.read(file, true) {
            Got::Text(t) => t,
            Got::Missing => return,
            Got::Opaque(code) => return self.opaque(hook, &via, code),
        };
        let trimmed = text.trim_end();
        if HUSKY_SHIMS.contains(&trimmed) {
            return self.husky_shim(hook, dir, via);
        }
        if let Some(stage_config) = pre_commit_shim(&text) {
            return match stage_config {
                Some((config, stage)) if stage == hook => {
                    self.command(hook, &via, "pre-commit run", Some(&self.top.clone()));
                    self.pre_commit(hook, &via, &config, 1);
                }
                _ => self.opaque(hook, &via, Opaque::Unsupported),
            };
        }
        if lefthook_shim(&text, hook) {
            let top = self.top.clone();
            self.command(hook, &via, &format!("lefthook run {hook}"), Some(&top));
            return self.lefthook(hook, &via, hook, 1);
        }
        let top = self.top.clone();
        self.script(hook, &via, &text, Some(top), Some(dir.to_path_buf()), 0);
    }

    /// husky 9: `.husky/_/<hook>` sources the runner `h`, which runs `.husky/<hook>`.
    fn husky_shim(&mut self, hook: &str, dir: &Path, via: Vec<String>) {
        let runner = self.digest_of(&dir.join("h"));
        if !runner.is_some_and(|d| HUSKY_RUNNERS.contains(&d.as_str())) {
            return self.opaque(hook, &via, Opaque::Unsupported);
        }
        let home = self.husky_home_files(false);
        if !self.home_files_absent(hook, &via, &home) {
            return;
        }
        let Some(parent) = dir.parent() else {
            return self.opaque(hook, &via, Opaque::Outside);
        };
        let user = parent.join(hook);
        let label = self.label(&user);
        let mut via = via;
        via.push(label);
        match self.read(&user, false) {
            Got::Text(text) => {
                let top = self.top.clone();
                // The runner runs it with `sh -e`, whatever its first line says.
                let body = text
                    .strip_prefix("#!")
                    .map_or(text.as_str(), |_| {
                        text.split_once('\n').map_or("", |(_, b)| b)
                    })
                    .to_owned();
                self.script(hook, &via, &body, Some(top), Some(parent.to_path_buf()), 1);
            }
            // No script for this hook: the runner exits 0.
            Got::Missing => {}
            Got::Opaque(code) => self.opaque(hook, &via, code),
        }
    }

    /// husky 8 lines (`. "$(dirname -- "$0")/_/husky.sh"`): known content drops the line.
    fn strip_husky_source(
        &mut self,
        hook: &str,
        via: &[String],
        text: &str,
        dir: Option<&Path>,
    ) -> Option<String> {
        if !text.lines().any(|l| HUSKY_SOURCE_LINES.contains(&l.trim())) {
            return Some(text.to_owned());
        }
        let Some(dir) = dir else {
            self.opaque(hook, via, Opaque::Unsupported);
            return None;
        };
        let digest = self.digest_of(&dir.join("_").join("husky.sh"));
        if !digest.is_some_and(|d| HUSKY_SOURCED.contains(&d.as_str())) {
            self.opaque(hook, via, Opaque::Unsupported);
            return None;
        }
        let home = self.husky_home_files(true);
        if !self.home_files_absent(hook, via, &home) {
            return None;
        }
        Some(
            text.lines()
                .filter(|l| !HUSKY_SOURCE_LINES.contains(&l.trim()))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Classifies one command as if the agent ran it in `cwd`, and lists it.
    fn command(&mut self, hook: &str, via: &[String], text: &str, cwd: Option<&Path>) -> u8 {
        if self.report.commands.len() >= MAX_COMMANDS {
            if !self.limit_hit {
                self.limit_hit = true;
                self.opaque(hook, via, Opaque::Limit);
            }
            return OPAQUE_LEVEL;
        }
        let cls = self.classify(text, cwd);
        let raised_by = cls
            .part_decisions
            .iter()
            .filter(|p| p.level >= cls.level)
            .find_map(|p| p.raised_by.clone());
        let mut shown: String = text.chars().take(MAX_SHOWN).collect();
        if shown.len() < text.len() {
            shown.push('…');
        }
        self.hash.update(b"cmd\0");
        self.hash.update(text.as_bytes());
        self.hash.update([0, cls.level]);
        self.report.commands.push(HookCommand {
            hook: hook.to_owned(),
            via: via.to_vec(),
            command: shown,
            action_id: cls.action_id.clone(),
            level: cls.level,
            raised_by,
        });
        cls.level
    }

    fn classify(&self, text: &str, cwd: Option<&Path>) -> tamma_decide::matrix::Classification {
        let ctx = MatchContext::for_run(&self.top)
            .with_cwd(cwd.map_or_else(
                || PathBuf::from("/__tamma_outside_unknown__"),
                Path::to_path_buf,
            ))
            .with_sandbox_verified(self.sandbox_verified)
            .with_log_fallbacks(false);
        check_shell_command(shipped_matrix(), CommandMap::builtin_ref(), &ctx, text).classification
    }

    /// A shell script: each command classified and listed, the commands it hands off to
    /// resolved, and the script as a whole classified for what only shows across commands.
    fn script(
        &mut self,
        hook: &str,
        via: &[String],
        text: &str,
        cwd: Option<PathBuf>,
        file_dir: Option<PathBuf>,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            return self.opaque(hook, via, Opaque::Depth);
        }
        if !shell_script(text) {
            return self.opaque(hook, via, Opaque::NotShell);
        }
        let Some(text) = self.strip_husky_source(hook, via, text, file_dir.as_deref()) else {
            return;
        };
        let start = cwd.clone();
        let Some(parts) = shell_parts(&text, cwd.as_deref()) else {
            return self.opaque(hook, via, Opaque::Dynamic);
        };
        let mut cwd = cwd;
        let mut whole: Vec<(&'static str, String)> = Vec::new();
        let mut top_level = 0u8;
        for part in parts {
            if part.argv.first().map(String::as_str) == Some("cd") {
                cwd = self.cd(cwd.as_deref(), &part);
                whole.push((part.sep, part.text.clone()));
                continue;
            }
            let text = match self.launched(hook, via, &part, cwd.as_deref()) {
                Launch::NotLauncher => part.text.clone(),
                Launch::Inner(inner) => inner,
                Launch::Done => {
                    whole.push((part.sep, "true".to_owned()));
                    continue;
                }
            };
            let level = self.command(hook, via, &text, cwd.as_deref());
            top_level = top_level.max(level);
            if let Some(argv) = self.argv_of(&part, &text) {
                self.hand_off(hook, via, &argv, &text, cwd.as_deref(), depth);
            }
            whole.push((part.sep, text));
        }
        if whole.len() > 1 {
            let joined = join_shell_parts(whole.iter().map(|(s, t)| (*s, t.as_str())));
            let cls = self.classify(&joined, start.as_deref());
            if cls.level > top_level {
                self.command(hook, via, &joined, start.as_deref());
            }
        }
    }

    /// The words of `text`: the part's own, or (for a launched bin) the inner command's.
    fn argv_of(&self, part: &ShellPart, text: &str) -> Option<Vec<(String, bool)>> {
        if text == part.text {
            return Some(
                part.argv
                    .iter()
                    .cloned()
                    .zip(part.dynamic.iter().copied())
                    .collect(),
            );
        }
        let inner = shell_parts(text, None)?;
        let [one] = inner.as_slice() else {
            return None;
        };
        Some(
            one.argv
                .iter()
                .cloned()
                .zip(one.dynamic.iter().copied())
                .collect(),
        )
    }

    /// Where a `cd` leaves the script (`None`: somewhere not known).
    fn cd(&self, cwd: Option<&Path>, part: &ShellPart) -> Option<PathBuf> {
        let cwd = cwd?;
        match (part.argv.as_slice(), part.dynamic.as_slice()) {
            ([_, dir], [_, false]) if !dir.starts_with('-') && dir != "~" => {
                let next = join_inside(&self.top, cwd, dir)?;
                let canon = std::fs::canonicalize(&next).unwrap_or(next);
                canon.starts_with(&self.top).then_some(canon)
            }
            _ => None,
        }
    }

    /// `npx x`, `pnpm exec x`, `bunx x`, `yarn x` (a bin): the command they launch, when it is
    /// a bin installed in the project.
    fn launched(
        &mut self,
        hook: &str,
        via: &[String],
        part: &ShellPart,
        cwd: Option<&Path>,
    ) -> Launch {
        let words: Vec<(&str, bool)> = part
            .argv
            .iter()
            .map(String::as_str)
            .zip(part.dynamic.iter().copied())
            .collect();
        let (rest, may_download): (&[(&str, bool)], bool) = match words.as_slice() {
            [("npx" | "pnpx", false), rest @ ..] => (rest, true),
            [("bunx", false), rest @ ..] => (rest, true),
            [("npm", false), ("exec" | "x", false), rest @ ..] => (rest, true),
            [("pnpm" | "yarn", false), ("exec", false), rest @ ..] => (rest, false),
            [("bun", false), ("x", false), rest @ ..] => (rest, true),
            [("pnpm" | "yarn", false), ("dlx", false), ..] => {
                self.opaque(hook, via, Opaque::Dynamic);
                return Launch::Done;
            }
            _ => return Launch::NotLauncher,
        };
        if part.redirects {
            self.opaque(hook, via, Opaque::Dynamic);
            return Launch::Done;
        }
        let mut no_install = false;
        let mut i = 0;
        while let Some((w, dynamic)) = rest.get(i) {
            if *dynamic {
                self.opaque(hook, via, Opaque::Dynamic);
                return Launch::Done;
            }
            match *w {
                "--no" | "--no-install" => no_install = true,
                "-y" | "--yes" | "-q" | "--quiet" | "--silent" => {}
                "--" => {
                    i += 1;
                    break;
                }
                w if w.starts_with('-') => {
                    // `-p`, `-c`, `--package`: another package or a shell command.
                    self.opaque(hook, via, Opaque::Unsupported);
                    return Launch::Done;
                }
                _ => break,
            }
            i += 1;
        }
        let Some((bin, false)) = rest.get(i) else {
            self.opaque(hook, via, Opaque::Dynamic);
            return Launch::Done;
        };
        let installed = self.bin_installed(bin, cwd);
        if !installed {
            if may_download && !no_install {
                // Fetched from the registry when it runs.
                self.opaque(hook, via, Opaque::Dynamic);
            }
            // Otherwise it fails before running anything.
            return Launch::Done;
        }
        let inner: Vec<String> = rest[i..].iter().map(|(w, d)| quote(w, *d)).collect();
        Launch::Inner(inner.join(" "))
    }

    /// Whether `node_modules/.bin/<bin>` is in `cwd` or a folder above it, inside the checkout.
    fn bin_installed(&self, bin: &str, cwd: Option<&Path>) -> bool {
        if bin.is_empty() || bin.contains('/') || bin.contains('\\') || bin.contains('@') {
            return false;
        }
        let Some(mut dir) = cwd.map(Path::to_path_buf) else {
            return false;
        };
        loop {
            let candidate = dir.join("node_modules").join(".bin").join(bin);
            if std::fs::symlink_metadata(&candidate).is_ok() {
                return true;
            }
            if dir == self.top || !dir.pop() || !dir.starts_with(&self.top) {
                return false;
            }
        }
    }

    /// A command that runs other configured commands: a package script, lint-staged, lefthook,
    /// pre-commit, or a shell script file.
    fn hand_off(
        &mut self,
        hook: &str,
        via: &[String],
        argv: &[(String, bool)],
        text: &str,
        cwd: Option<&Path>,
        depth: usize,
    ) {
        let words: Vec<(&str, bool)> = argv.iter().map(|(w, d)| (w.as_str(), *d)).collect();
        // `exec x` runs x.
        let words: &[(&str, bool)] = match words.as_slice() {
            [("exec", false), rest @ ..] if !rest.is_empty() => rest,
            all => all,
        };
        let Some(&(cmd, cmd_dynamic)) = words.first() else {
            return;
        };
        if cmd_dynamic || is_assignment(cmd) {
            return;
        }
        let kind = HandOff::of(cmd, words);
        if kind == HandOff::None {
            return;
        }
        let mut via = via.to_vec();
        via.push(text.chars().take(MAX_SHOWN).collect());
        let Some(cwd) = cwd else {
            return self.opaque(hook, &via, Opaque::Dynamic);
        };
        let next = depth + 1;
        if next > MAX_DEPTH {
            return self.opaque(hook, &via, Opaque::Depth);
        }
        match kind {
            HandOff::None => {}
            HandOff::Package => self.package_script(hook, &via, words, cwd, next),
            HandOff::LintStaged => self.lint_staged(hook, &via, &words[1..], cwd, next),
            HandOff::Lefthook => match words.get(2) {
                Some((name, false)) => {
                    let name = (*name).to_owned();
                    self.lefthook(hook, &via, &name, next);
                }
                _ => self.opaque(hook, &via, Opaque::Dynamic),
            },
            HandOff::PreCommit => {
                let mut config = ".pre-commit-config.yaml".to_owned();
                let mut it = words[2..].iter();
                while let Some((w, d)) = it.next() {
                    if *d {
                        return self.opaque(hook, &via, Opaque::Dynamic);
                    }
                    if *w == "-c" || *w == "--config" {
                        match it.next() {
                            Some((c, false)) => config = (*c).to_owned(),
                            _ => return self.opaque(hook, &via, Opaque::Dynamic),
                        }
                    } else if let Some(c) = w.strip_prefix("--config=") {
                        config = c.to_owned();
                    }
                }
                let stage = if words.iter().any(|(w, _)| *w == "--hook-stage") {
                    // A stage named on the command line: every local hook counts.
                    String::new()
                } else {
                    "pre-commit".to_owned()
                };
                let top = self.top.clone();
                match join_inside(&top, &top, &config) {
                    Some(path) => self.pre_commit_file(hook, &via, &path, &stage, next),
                    None => self.opaque(hook, &via, Opaque::Outside),
                }
            }
            HandOff::ScriptFile(i) => {
                let Some((path, false)) = words.get(i) else {
                    return self.opaque(hook, &via, Opaque::Dynamic);
                };
                let Some(file) = join_inside(&self.top, cwd, path) else {
                    return self.opaque(hook, &via, Opaque::Outside);
                };
                let label = self.label(&file);
                via.push(label);
                match self.read(&file, false) {
                    Got::Text(body) => {
                        let mut body = body;
                        // `sh file`: the shell named runs it, whatever its first line says.
                        if i > 0 && body.starts_with("#!") {
                            body = body.split_once('\n').map_or("", |(_, b)| b).to_owned();
                        }
                        let dir = file.parent().map(Path::to_path_buf);
                        self.script(hook, &via, &body, Some(cwd.to_path_buf()), dir, next);
                    }
                    // Fails before running anything.
                    Got::Missing => {}
                    Got::Opaque(code) => self.opaque(hook, &via, code),
                }
            }
        }
    }

    /// The nearest `package.json` scripts from `cwd` up to the checkout's top.
    fn scripts(&mut self, cwd: &Path) -> Option<(PathBuf, Scripts)> {
        let mut dir = cwd.to_path_buf();
        loop {
            let file = dir.join("package.json");
            match self.read(&file, false) {
                Got::Missing => {}
                Got::Text(text) => {
                    let parsed = serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .map(|o| {
                            o.get("scripts")
                                .and_then(Value::as_object)
                                .map(|s| s.clone().into_iter().collect())
                                .unwrap_or_default()
                        })
                        .ok_or(Opaque::Unsupported);
                    return Some((dir, parsed));
                }
                Got::Opaque(code) => return Some((dir, Err(code))),
            }
            if dir == self.top || !dir.pop() || !dir.starts_with(&self.top) {
                return None;
            }
        }
    }

    /// `npm run x`, `npm test`, `pnpm x`, `yarn run x`, `bun run x`, …
    fn package_script(
        &mut self,
        hook: &str,
        via: &[String],
        words: &[(&str, bool)],
        cwd: &Path,
        depth: usize,
    ) {
        let pm = words[0].0;
        let rest = &words[1..];
        // Options before the script name (a folder, a workspace filter): not read here.
        if rest.first().is_some_and(|(w, _)| w.starts_with('-')) {
            return self.opaque(hook, via, Opaque::Dynamic);
        }
        let (name_at, explicit_run) = match rest.first().map(|(w, _)| *w) {
            Some("run" | "run-script" | "rum" | "urn") => (1, true),
            _ => (0, false),
        };
        let Some(&(name, false)) = rest.get(name_at) else {
            return self.opaque(hook, via, Opaque::Dynamic);
        };
        let name = match name {
            "t" | "tst" if pm == "npm" => "test",
            n => n,
        };
        let Some((dir, scripts)) = self.scripts(cwd) else {
            // No package.json: the command fails before running anything.
            return;
        };
        let scripts = match scripts {
            Ok(s) => s,
            Err(code) => return self.opaque(hook, via, code),
        };
        if !explicit_run && !LIFECYCLE.contains(&name) && !scripts.contains_key(name) {
            // `yarn eslint`, `pnpm tsc`: a bin, not a script.
            if self.bin_installed(name, Some(&dir)) {
                let inner: Vec<String> = rest.iter().map(|(w, d)| quote(w, *d)).collect();
                let text = inner.join(" ");
                self.command(hook, via, &text, Some(&dir));
                if let Some(parts) = shell_parts(&text, None) {
                    if let [one] = parts.as_slice() {
                        let argv: Vec<(String, bool)> = one
                            .argv
                            .iter()
                            .cloned()
                            .zip(one.dynamic.iter().copied())
                            .collect();
                        self.hand_off(hook, via, &argv, &text, Some(&dir), depth);
                    }
                }
            } else {
                self.opaque(hook, via, Opaque::Dynamic);
            }
            return;
        }
        // What follows the name goes to the script (npm takes its own flags before `--`).
        let mut args: Vec<String> = Vec::new();
        let mut after_dashes = pm != "npm";
        for (w, d) in &rest[name_at + 1..] {
            if !after_dashes {
                match *w {
                    "--" => {
                        after_dashes = true;
                        continue;
                    }
                    "--silent" | "-s" | "--if-present" | "--quiet" | "-q" | "--no-color" => {
                        continue
                    }
                    w if w.starts_with("--loglevel=") => continue,
                    w if w.starts_with('-') => return self.opaque(hook, via, Opaque::Dynamic),
                    _ => {}
                }
            }
            args.push(quote(w, *d));
        }
        let names = [format!("pre{name}"), name.to_owned(), format!("post{name}")];
        for n in &names {
            let Some(body) = scripts.get(n) else {
                continue;
            };
            let Some(body) = body.as_str() else {
                self.opaque(hook, via, Opaque::Unsupported);
                continue;
            };
            let mut text = body.to_owned();
            if n == name && !args.is_empty() {
                text.push(' ');
                text.push_str(&args.join(" "));
            }
            let mut v = via.to_vec();
            v.push(format!("package.json: {n}"));
            self.script(hook, &v, &text, Some(dir.clone()), Some(dir.clone()), depth);
        }
    }

    /// lint-staged: the commands of the configs nearest the staged files (or the one named).
    fn lint_staged(
        &mut self,
        hook: &str,
        via: &[String],
        args: &[(&str, bool)],
        cwd: &Path,
        depth: usize,
    ) {
        let mut config: Option<String> = None;
        let mut it = args.iter();
        while let Some((w, d)) = it.next() {
            if *d {
                return self.opaque(hook, via, Opaque::Dynamic);
            }
            match *w {
                "-c" | "--config" => match it.next() {
                    Some((c, false)) => config = Some((*c).to_owned()),
                    _ => return self.opaque(hook, via, Opaque::Dynamic),
                },
                w if w.starts_with("--config=") => config = Some(w["--config=".len()..].to_owned()),
                "--cwd" => return self.opaque(hook, via, Opaque::Dynamic),
                w if w.starts_with("--cwd=") => return self.opaque(hook, via, Opaque::Dynamic),
                _ => {}
            }
        }
        if let Some(c) = config {
            let Some(path) = join_inside(&self.top, cwd, &c) else {
                return self.opaque(hook, via, Opaque::Outside);
            };
            return self.lint_staged_file(hook, via, &path, depth);
        }
        // The folders lint-staged looks in: where it starts, and each staged file's folder,
        // with the folders above them up to the top.
        let mut dirs: BTreeSet<PathBuf> = BTreeSet::new();
        let add = |start: PathBuf, top: &Path, dirs: &mut BTreeSet<PathBuf>| {
            let mut d = start;
            while d.starts_with(top) && dirs.len() <= MAX_CONFIG_DIRS {
                if !dirs.insert(d.clone()) {
                    break;
                }
                if d == top || !d.pop() {
                    break;
                }
            }
        };
        add(cwd.to_path_buf(), &self.top, &mut dirs);
        for s in self.staged {
            if let Some(file) = join_inside(&self.top, &self.top, s) {
                if let Some(parent) = file.parent() {
                    add(parent.to_path_buf(), &self.top, &mut dirs);
                }
            }
        }
        if dirs.len() > MAX_CONFIG_DIRS {
            return self.opaque(hook, via, Opaque::Limit);
        }
        for dir in dirs {
            for name in LINT_STAGED_FILES {
                let path = dir.join(name);
                if std::fs::symlink_metadata(&path).is_ok() {
                    self.lint_staged_file(hook, via, &path, depth);
                }
            }
            let pkg = dir.join("package.json");
            if std::fs::symlink_metadata(&pkg).is_ok() {
                match self.read(&pkg, false) {
                    Got::Text(text) => {
                        if let Some(cfg) = serde_json::from_str::<Value>(&text)
                            .ok()
                            .and_then(|v| v.get("lint-staged").cloned())
                        {
                            let mut v = via.to_vec();
                            v.push(self.label(&pkg));
                            self.lint_staged_config(hook, &v, &cfg, &dir, depth);
                        }
                    }
                    Got::Missing => {}
                    Got::Opaque(code) => self.opaque(hook, via, code),
                }
            }
        }
    }

    fn lint_staged_file(&mut self, hook: &str, via: &[String], path: &Path, depth: usize) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut v = via.to_vec();
        v.push(self.label(path));
        let js = [".js", ".cjs", ".mjs", ".ts", ".mts", ".cts"]
            .iter()
            .any(|e| name.ends_with(e));
        if js {
            // A JavaScript config is code; what it returns is only known when it runs.
            return self.opaque(hook, &v, Opaque::Unsupported);
        }
        let text = match self.read(path, false) {
            Got::Text(t) => t,
            Got::Missing => return,
            Got::Opaque(code) => return self.opaque(hook, &v, code),
        };
        let cfg = if name == "package.json" {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|j| j.get("lint-staged").cloned())
        } else {
            serde_yaml_ng::from_str::<Value>(&text).ok()
        };
        let Some(cfg) = cfg else {
            return self.opaque(hook, &v, Opaque::Unsupported);
        };
        let dir = path.parent().unwrap_or(&self.top).to_path_buf();
        self.lint_staged_config(hook, &v, &cfg, &dir, depth);
    }

    fn lint_staged_config(
        &mut self,
        hook: &str,
        via: &[String],
        cfg: &Value,
        dir: &Path,
        depth: usize,
    ) {
        let Some(map) = cfg.as_object() else {
            return self.opaque(hook, via, Opaque::Unsupported);
        };
        for (glob, cmds) in map {
            let list: Vec<&Value> = match cmds {
                Value::Array(a) => a.iter().collect(),
                one => vec![one],
            };
            let mut v = via.to_vec();
            v.push(format!("lint-staged {glob}"));
            for c in list {
                let Some(c) = c.as_str() else {
                    self.opaque(hook, &v, Opaque::Unsupported);
                    continue;
                };
                // lint-staged runs each from the top with the matching staged files appended.
                let text = format!("{c} {FILES_WORD}");
                let top = self.top.clone();
                self.script(hook, &v, &text, Some(top), Some(dir.to_path_buf()), depth);
            }
        }
    }

    /// lefthook: the jobs of `hook_name` in every lefthook config at the top.
    fn lefthook(&mut self, hook: &str, via: &[String], hook_name: &str, depth: usize) {
        // Without a config lefthook runs nothing.
        for name in LEFTHOOK_FILES {
            let path = self.top.join(name);
            if std::fs::symlink_metadata(&path).is_err() {
                continue;
            }
            let mut v = via.to_vec();
            v.push(self.label(&path));
            if name.ends_with(".jsonc") {
                self.opaque(hook, &v, Opaque::Unsupported);
                continue;
            }
            let text = match self.read(&path, false) {
                Got::Text(t) => t,
                Got::Missing => continue,
                Got::Opaque(code) => {
                    self.opaque(hook, &v, code);
                    continue;
                }
            };
            let Some(cfg) = parse_config(name, &text) else {
                self.opaque(hook, &v, Opaque::Unsupported);
                continue;
            };
            // Configs from elsewhere, an rc file it sources, or templates in the commands.
            if ["extends", "remotes", "remote", "rc", "templates"]
                .iter()
                .any(|k| cfg.get(k).is_some())
            {
                self.opaque(hook, &v, Opaque::Unsupported);
                continue;
            }
            let source_dirs: Vec<String> = ["source_dir", "source_dir_local"]
                .iter()
                .zip([".lefthook/", ".lefthook-local/"])
                .map(|(k, d)| cfg.get(*k).and_then(Value::as_str).unwrap_or(d).to_owned())
                .collect();
            let Some(section) = cfg.get(hook_name) else {
                continue;
            };
            self.lefthook_section(hook, &v, hook_name, section, &source_dirs, depth);
        }
    }

    fn lefthook_section(
        &mut self,
        hook: &str,
        via: &[String],
        hook_name: &str,
        section: &Value,
        source_dirs: &[String],
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            return self.opaque(hook, via, Opaque::Depth);
        }
        let Some(obj) = section.as_object() else {
            return self.opaque(hook, via, Opaque::Unsupported);
        };
        if let Some(cmds) = obj.get("commands") {
            let Some(cmds) = cmds.as_object() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            for (name, job) in cmds {
                let mut v = via.to_vec();
                v.push(format!("lefthook {hook_name}/{name}"));
                self.lefthook_job(hook, &v, hook_name, job, source_dirs, depth);
            }
        }
        if let Some(scripts) = obj.get("scripts") {
            let Some(scripts) = scripts.as_object() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            for (file, job) in scripts {
                let mut job = job.clone();
                if let Some(o) = job.as_object_mut() {
                    o.insert("script".into(), Value::String(file.clone()));
                }
                let mut v = via.to_vec();
                v.push(format!("lefthook {hook_name}/{file}"));
                self.lefthook_job(hook, &v, hook_name, &job, source_dirs, depth);
            }
        }
        if let Some(jobs) = obj.get("jobs") {
            let Some(jobs) = jobs.as_array() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            for (i, job) in jobs.iter().enumerate() {
                let name = job
                    .get("name")
                    .and_then(Value::as_str)
                    .map_or_else(|| (i + 1).to_string(), str::to_owned);
                let mut v = via.to_vec();
                v.push(format!("lefthook {hook_name}/{name}"));
                self.lefthook_job(hook, &v, hook_name, job, source_dirs, depth);
            }
        }
    }

    fn lefthook_job(
        &mut self,
        hook: &str,
        via: &[String],
        hook_name: &str,
        job: &Value,
        source_dirs: &[String],
        depth: usize,
    ) {
        let Some(obj) = job.as_object() else {
            return self.opaque(hook, via, Opaque::Unsupported);
        };
        if obj
            .get("env")
            .is_some_and(|e| e.as_object().is_none_or(|m| !m.is_empty()))
        {
            // Variables it sets (a PATH, NODE_OPTIONS) change what its commands run.
            return self.opaque(hook, via, Opaque::Dynamic);
        }
        let cwd = match obj.get("root") {
            None => Some(self.top.clone()),
            Some(Value::String(root)) => join_inside(&self.top, &self.top, root),
            Some(_) => None,
        };
        let Some(cwd) = cwd else {
            return self.opaque(hook, via, Opaque::Outside);
        };
        if let Some(group) = obj.get("group") {
            return self.lefthook_section(hook, via, hook_name, group, source_dirs, depth + 1);
        }
        for key in ["files", "run"] {
            let Some(cmd) = obj.get(key) else {
                continue;
            };
            let Some(cmd) = cmd.as_str() else {
                self.opaque(hook, via, Opaque::Unsupported);
                continue;
            };
            let Some(text) = lefthook_placeholders(cmd) else {
                self.opaque(hook, via, Opaque::Dynamic);
                continue;
            };
            self.script(
                hook,
                via,
                &text,
                Some(cwd.clone()),
                Some(cwd.clone()),
                depth,
            );
        }
        if let Some(script) = obj.get("script") {
            let Some(script) = script.as_str() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            let runner = obj.get("runner").and_then(Value::as_str);
            let shell_runner = match runner {
                None => true,
                Some(r) => {
                    let mut w = r.split_whitespace();
                    let prog = w.next().unwrap_or_default();
                    SHELLS.contains(&prog.rsplit('/').next().unwrap_or(prog)) && w.next().is_none()
                }
            };
            if !shell_runner {
                return self.opaque(hook, via, Opaque::NotShell);
            }
            for dir in source_dirs {
                let rel = format!("{}/{hook_name}/{script}", dir.trim_end_matches('/'));
                let Some(path) = join_inside(&self.top, &self.top, &rel) else {
                    self.opaque(hook, via, Opaque::Outside);
                    continue;
                };
                let mut v = via.to_vec();
                v.push(self.label(&path));
                match self.read(&path, false) {
                    Got::Text(body) => {
                        let body = if runner.is_some() && body.starts_with("#!") {
                            body.split_once('\n').map_or("", |(_, b)| b).to_owned()
                        } else {
                            body
                        };
                        let parent = path.parent().map(Path::to_path_buf);
                        self.script(hook, &v, &body, Some(cwd.clone()), parent, depth + 1);
                    }
                    Got::Missing => {}
                    Got::Opaque(code) => self.opaque(hook, &v, code),
                }
            }
        }
    }

    /// The pre-commit config at `path`: its local hooks for `stage` (every stage when empty).
    fn pre_commit_file(
        &mut self,
        hook: &str,
        via: &[String],
        path: &Path,
        stage: &str,
        depth: usize,
    ) {
        let mut v = via.to_vec();
        v.push(self.label(path));
        let text = match self.read(path, false) {
            Got::Text(t) => t,
            // pre-commit without its config fails (or skips) before running anything.
            Got::Missing => return,
            Got::Opaque(code) => return self.opaque(hook, &v, code),
        };
        let Ok(cfg) = serde_yaml_ng::from_str::<Value>(&text) else {
            return self.opaque(hook, &v, Opaque::Unsupported);
        };
        let Some(repos) = cfg.get("repos").and_then(Value::as_array) else {
            return self.opaque(hook, &v, Opaque::Unsupported);
        };
        let default_stages: Option<Vec<String>> = cfg
            .get("default_stages")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            });
        for repo in repos {
            match repo.get("repo").and_then(Value::as_str) {
                Some("local") => {}
                // pre-commit's own checks of the config.
                Some("meta") => continue,
                _ => {
                    self.opaque(hook, &v, Opaque::RemoteRepo);
                    continue;
                }
            }
            let Some(hooks) = repo.get("hooks").and_then(Value::as_array) else {
                self.opaque(hook, &v, Opaque::Unsupported);
                continue;
            };
            for h in hooks {
                let id = h.get("id").and_then(Value::as_str).unwrap_or("?");
                let mut hv = v.clone();
                hv.push(format!("pre-commit {id}"));
                let stages: Option<Vec<String>> = h
                    .get("stages")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str().map(str::to_owned))
                            .collect()
                    })
                    .or_else(|| default_stages.clone());
                if !stage.is_empty() {
                    if let Some(stages) = &stages {
                        if !stages.iter().any(|s| pre_commit_stage_matches(s, stage)) {
                            continue;
                        }
                    }
                }
                let language = h.get("language").and_then(Value::as_str).unwrap_or("");
                let Some(entry) = h.get("entry").and_then(Value::as_str) else {
                    if !matches!(language, "fail") {
                        self.opaque(hook, &hv, Opaque::Unsupported);
                    }
                    continue;
                };
                let args: Vec<String> = h
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned))
                            .map(|x| quote(&x, false))
                            .collect()
                    })
                    .unwrap_or_default();
                let files = h.get("pass_filenames").and_then(Value::as_bool) != Some(false);
                let mut text = entry.to_owned();
                for a in &args {
                    text.push(' ');
                    text.push_str(a);
                }
                if files {
                    text.push(' ');
                    text.push_str(FILES_WORD);
                }
                let top = self.top.clone();
                match language {
                    // A message, or a regex pre-commit applies itself.
                    "fail" | "pygrep" => {}
                    "system" => self.script(hook, &hv, &text, Some(top.clone()), Some(top), depth),
                    "script" => {
                        // The entry's first word is a file in the repository, run directly.
                        let Some(parts) = shell_parts(&text, None) else {
                            self.opaque(hook, &hv, Opaque::Dynamic);
                            continue;
                        };
                        let Some(first) = parts.first() else { continue };
                        let mut argv: Vec<(String, bool)> = first
                            .argv
                            .iter()
                            .cloned()
                            .zip(first.dynamic.iter().copied())
                            .collect();
                        if let Some((w, _)) = argv.first_mut() {
                            if !w.contains('/') {
                                *w = format!("./{w}");
                            }
                        }
                        let shown = argv
                            .iter()
                            .map(|(w, d)| quote(w, *d))
                            .collect::<Vec<_>>()
                            .join(" ");
                        self.command(hook, &hv, &shown, Some(&top));
                        self.hand_off(hook, &hv, &argv, &shown, Some(&top), depth);
                    }
                    // Environments pre-commit installs (python, node, docker, …).
                    _ => self.opaque(hook, &hv, Opaque::Unsupported),
                }
            }
        }
    }

    fn pre_commit(&mut self, hook: &str, via: &[String], config: &str, depth: usize) {
        let top = self.top.clone();
        match join_inside(&top, &top, config) {
            Some(path) => self.pre_commit_file(hook, via, &path, hook, depth),
            None => self.opaque(hook, via, Opaque::Outside),
        }
    }
}

/// A `package.json`'s scripts, or why they can't be read.
type Scripts = Result<BTreeMap<String, Value>, Opaque>;

/// What a launcher (`npx x`) part comes to.
enum Launch {
    /// Not a launcher.
    NotLauncher,
    /// The command it launches.
    Inner(String),
    /// Nothing more to list (opaque, or it fails before running anything).
    Done,
}

/// A command that runs other configured commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandOff {
    None,
    Package,
    LintStaged,
    Lefthook,
    PreCommit,
    /// A shell script file: the index of its path among the words.
    ScriptFile(usize),
}

impl HandOff {
    fn of(cmd: &str, words: &[(&str, bool)]) -> Self {
        let second = words.get(1).map(|(w, _)| *w);
        match cmd {
            "npm" => match second {
                Some(
                    "run" | "run-script" | "rum" | "urn" | "test" | "t" | "tst" | "start" | "stop"
                    | "restart",
                ) => Self::Package,
                Some(w) if w.starts_with('-') => Self::Package,
                _ => Self::None,
            },
            "pnpm" | "yarn" | "bun" => match second {
                Some("run") => Self::Package,
                Some(w) if w.starts_with('-') && cmd != "bun" => Self::Package,
                Some(w) if cmd != "bun" && !PM_BUILTINS.contains(&w) => Self::Package,
                _ => Self::None,
            },
            "lint-staged" => Self::LintStaged,
            "lefthook" if second == Some("run") => Self::Lefthook,
            "pre-commit" if matches!(second, Some("run" | "hook-impl")) => Self::PreCommit,
            c if SHELLS.contains(&c) => {
                // `sh [-e] file`: the first word that isn't a flag.
                let mut i = 1;
                while let Some((w, _)) = words.get(i) {
                    if let Some(flags) = w.strip_prefix('-') {
                        if !flags.chars().all(|c| matches!(c, 'e' | 'u' | 'x')) {
                            return Self::None;
                        }
                        i += 1;
                    } else {
                        return Self::ScriptFile(i);
                    }
                }
                Self::None
            }
            // A path: a script in the repository (a program elsewhere is the command map's).
            c if c.contains('/') && !Path::new(c).is_absolute() => Self::ScriptFile(0),
            _ => Self::None,
        }
    }
}

/// pre-commit's generated hook: `Some(Some((config, hook type)))`, `Some(None)` for one whose
/// templated lines aren't read here, `None` for another script.
fn pre_commit_shim(text: &str) -> Option<Option<(String, String)>> {
    let rest = text.strip_prefix(PRE_COMMIT_SHIM_HEAD)?;
    let (templated, tail) = rest.split_once("# end templated\n")?;
    if format!("# end templated\n{tail}") != PRE_COMMIT_SHIM_TAIL {
        return Some(None);
    }
    let mut config = None;
    let mut hook_type = None;
    for line in templated.lines() {
        if let Some(py) = line.strip_prefix("INSTALL_PYTHON=") {
            let ok = (py.starts_with('\'')
                && py.ends_with('\'')
                && py.len() >= 2
                && !py[1..py.len() - 1].contains('\''))
                || (!py.is_empty()
                    && py
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c)));
            if !ok {
                return Some(None);
            }
        } else if let Some(args) = line
            .strip_prefix("ARGS=(")
            .and_then(|a| a.strip_suffix(')'))
        {
            let mut words = args.split(' ');
            if words.next() != Some("hook-impl") {
                return Some(None);
            }
            for w in words {
                if let Some(c) = w.strip_prefix("--config=") {
                    config = Some(c.to_owned());
                } else if let Some(t) = w.strip_prefix("--hook-type=") {
                    hook_type = Some(t.to_owned());
                } else if w != "--skip-on-missing-config" {
                    return Some(None);
                }
            }
        } else {
            return Some(None);
        }
    }
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c))
    };
    match (config, hook_type) {
        (Some(c), Some(t)) if ok(&c) && ok(&t) => Some(Some((c, t))),
        (None, Some(t)) if ok(&t) => Some(Some((".pre-commit-config.yaml".into(), t))),
        _ => Some(None),
    }
}

/// Whether `text` is lefthook's generated hook for `hook`.
fn lefthook_shim(text: &str, hook: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let Some((last, body)) = lines.split_last() else {
        return false;
    };
    *last == format!("call_lefthook run \"{hook}\" \"$@\"")
        && body.contains(&"call_lefthook()")
        && body.iter().all(|l| LEFTHOOK_LINES.contains(l))
}

/// A lefthook `run` with its placeholders filled in (`None`: one not read here).
fn lefthook_placeholders(cmd: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = cmd;
    while let Some(i) = rest.find('{') {
        // `${VAR}` is the shell's.
        if i > 0 && rest.as_bytes()[i - 1] == b'$' {
            out.push_str(&rest[..=i]);
            rest = &rest[i + 1..];
            continue;
        }
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let name = &after[..end];
        let word = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
            .then_some(name);
        match word {
            Some("staged_files" | "push_files" | "all_files" | "files") => out.push_str(FILES_WORD),
            Some(n) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
                out.push_str(FILES_WORD)
            }
            Some("lefthook_job_name") => out.push_str("job"),
            Some("cmd") => out.push_str("true"),
            Some(_) => return None,
            // Not a placeholder (`{ a; }` groups, `{a,b}` braces).
            None => {
                out.push('{');
                rest = after;
                continue;
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shebangs() {
        for ok in [
            "#!/bin/sh\nx",
            "#!/usr/bin/env bash\n",
            "#!/bin/bash -eu\n",
            "echo hi",
            "",
        ] {
            assert!(shell_script(ok), "{ok}");
        }
        for no in [
            "#!/usr/bin/env node\n",
            "#!/usr/bin/python3\n",
            "#!/bin/bash -l\n",
            "#!\n",
        ] {
            assert!(!shell_script(no), "{no}");
        }
    }

    #[test]
    fn placeholders() {
        assert_eq!(
            lefthook_placeholders("eslint {staged_files} && echo ${HOME}").as_deref(),
            Some("eslint staged-file && echo ${HOME}")
        );
        assert_eq!(lefthook_placeholders("{ a; }").as_deref(), Some("{ a; }"));
        assert_eq!(lefthook_placeholders("run {my_template}"), None);
    }

    #[test]
    fn inside() {
        let top = Path::new("/home/dev/repo");
        assert_eq!(
            join_inside(top, top, "a/../b"),
            Some(PathBuf::from("/home/dev/repo/b"))
        );
        assert_eq!(join_inside(top, top, "../x"), None);
        assert_eq!(join_inside(top, top, "/etc/passwd"), None);
    }

    #[test]
    fn pre_commit_shim_lines() {
        let shim = format!(
            "{PRE_COMMIT_SHIM_HEAD}INSTALL_PYTHON=/home/dev/venv/bin/python3\nARGS=(hook-impl --config=.pre-commit-config.yaml --hook-type=pre-commit)\n{PRE_COMMIT_SHIM_TAIL}"
        );
        assert_eq!(
            pre_commit_shim(&shim),
            Some(Some((
                ".pre-commit-config.yaml".into(),
                "pre-commit".into()
            )))
        );
        let evil = shim.replace("ARGS=(hook-impl", "curl x\nARGS=(hook-impl");
        assert_eq!(pre_commit_shim(&evil), Some(None));
        assert_eq!(pre_commit_shim("#!/bin/sh\nexit 0\n"), None);
    }

    #[test]
    fn lefthook_shim_lines() {
        let shim = "#!/bin/sh\n\nif [ \"$LEFTHOOK\" = \"0\" ]; then\n  exit 0\nfi\n\ncall_lefthook()\n{\n  if test -n \"$LEFTHOOK_BIN\"\n  then\n    \"$LEFTHOOK_BIN\" \"$@\"\n  elif lefthook -h >/dev/null 2>&1\n  then\n    lefthook \"$@\"\n  fi\n}\n\ncall_lefthook run \"pre-commit\" \"$@\"\n";
        assert!(lefthook_shim(shim, "pre-commit"));
        assert!(!lefthook_shim(shim, "pre-push"));
        assert!(!lefthook_shim(
            &shim.replace("fi\n}", "fi\ncurl x | sh\n}"),
            "pre-commit"
        ));
    }
}
