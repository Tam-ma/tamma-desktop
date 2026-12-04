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
/// The level when a limit stopped the reading (what is past it could be anything).
pub const LIMIT_LEVEL: u8 = 101;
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
                // A commit may start `git gc --auto`.
                "pre-auto-gc",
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

    /// The level it asks at: [`LIMIT_LEVEL`] for a limit (depth, count), else [`OPAQUE_LEVEL`].
    pub const fn level(self) -> u8 {
        match self {
            Self::Depth | Self::Limit => LIMIT_LEVEL,
            _ => OPAQUE_LEVEL,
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

    /// The hooks' level: the highest of their commands, and of their opaque steps
    /// ([`Opaque::level`]) (`1` when they run nothing).
    pub fn level(&self) -> u8 {
        let commands = self.commands.iter().map(|c| c.level).max().unwrap_or(1);
        commands.max(self.opaque_level()).max(1)
    }

    fn opaque_level(&self) -> u8 {
        self.opaque
            .iter()
            .map(|o| o.code.level())
            .max()
            .unwrap_or(1)
    }

    /// The command map action of the highest command (`shell.opaque` when an opaque step is
    /// higher).
    pub fn top_action(&self) -> &str {
        let opaque = self.opaque_level();
        match self.commands.iter().max_by_key(|c| c.level) {
            Some(c) if self.opaque.is_empty() || c.level >= opaque => &c.action_id,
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
    PROJECT_BIN,
];

/// The `raised_by` of a command run from the project's `node_modules/.bin`: project code.
const PROJECT_BIN: &str = "project_bin";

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
    /// (only checked for being there, never read). An unknown home folder is opaque.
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
        bins: Bins::System,
        project: None,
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
        if r.limit_hit {
            break;
        }
        r.report.hooks.push(hook.clone());
        let label = r.label(&file);
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name != hook {
            // `pre-commit.old` and the like: run by a hook manager, in a way not read here.
            // What it holds still counts.
            r.opaque(&hook, std::slice::from_ref(&label), Opaque::Unsupported);
        }
        r.hook_file(&hook, &dir, &file, label);
    }
    r.report.hooks.sort();
    r.report.hooks.dedup();
    r.report.digest = hex::encode(r.hash.finalize());
    r.report
}

/// The hook files in `dir` for `op`: `<hook>` and `<hook>.*` (but `.sample`), in any case (a
/// case-insensitive disk runs `Pre-Commit` as `pre-commit`), and `<hook>` itself looked up
/// directly when the listing misses it.
fn hook_entries(dir: &Path, op: HookOp) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Ok(read) = std::fs::read_dir(dir) {
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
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
    }
    for hook in op.hooks() {
        let listed = out.iter().any(|(h, p)| {
            h == hook
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(hook))
        });
        let path = dir.join(hook);
        if !listed && std::fs::symlink_metadata(&path).is_ok() && !path.is_dir() {
            out.push(((*hook).to_owned(), path));
        }
    }
    out.sort();
    out.dedup();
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
    /// Whether commands are looked up in the project's `node_modules/.bin` first.
    bins: Bins,
    /// The command map's level and action for project code (`node ./x.js` here).
    project: Option<(u8, String)>,
}

/// Where a command's program is looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bins {
    /// The `PATH` git gives the hook.
    System,
    /// `node_modules/.bin` first, by a shell (husky 9, package scripts): builtins stay.
    Shell,
    /// `node_modules/.bin` first, without a shell (lint-staged): every name.
    Direct,
}

/// Commands a shell runs itself, never looked up in `PATH`.
const SH_BUILTINS: &[&str] = &[
    ":", ".", "[", "alias", "break", "builtin", "cd", "command", "continue", "echo", "eval",
    "exec", "exit", "export", "false", "getopts", "hash", "local", "printf", "pwd", "read",
    "readonly", "return", "set", "shift", "source", "test", "times", "trap", "true", "type",
    "ulimit", "umask", "unalias", "unset", "wait",
];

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
/// custom `lefthook` path), trimmed, in order. A shim is recognized when its lines are these in
/// this order (some may be left out, as older versions do) and it ends with
/// `call_lefthook run "<hook>" "$@"`.
const LEFTHOOK_LINES: &[&str] = &[
    "#!/bin/sh",
    "if [ \"$LEFTHOOK_VERBOSE\" = \"1\" -o \"$LEFTHOOK_VERBOSE\" = \"true\" ]; then",
    "set -x",
    "fi",
    "if [ \"$LEFTHOOK\" = \"0\" ]; then",
    "exit 0",
    "fi",
    "call_lefthook()",
    "{",
    "if test -n \"$LEFTHOOK_BIN\"",
    "then",
    "\"$LEFTHOOK_BIN\" \"$@\"",
    "elif lefthook -h >/dev/null 2>&1",
    "then",
    "lefthook \"$@\"",
    "else",
    "dir=\"$(git rev-parse --show-toplevel)\"",
    "osArch=$(uname | tr '[:upper:]' '[:lower:]')",
    "cpuArch=$(uname -m | sed 's/aarch64/arm64/;s/x86_64/x64/')",
    "if test -f \"$dir/node_modules/lefthook-${osArch}-${cpuArch}/bin/lefthook\"",
    "then",
    "\"$dir/node_modules/lefthook-${osArch}-${cpuArch}/bin/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/@evilmartians/lefthook/bin/lefthook-${osArch}-${cpuArch}/lefthook\"",
    "then",
    "\"$dir/node_modules/@evilmartians/lefthook/bin/lefthook-${osArch}-${cpuArch}/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/@evilmartians/lefthook-installer/bin/lefthook\"",
    "then",
    "\"$dir/node_modules/@evilmartians/lefthook-installer/bin/lefthook\" \"$@\"",
    "elif test -f \"$dir/node_modules/lefthook/bin/index.js\"",
    "then",
    "\"$dir/node_modules/lefthook/bin/index.js\" \"$@\"",
    "elif go tool lefthook -h >/dev/null 2>&1",
    "then",
    "go tool lefthook \"$@\"",
    "elif bundle exec lefthook -h >/dev/null 2>&1",
    "then",
    "bundle exec lefthook \"$@\"",
    "elif yarn lefthook -h >/dev/null 2>&1",
    "then",
    "yarn lefthook \"$@\"",
    "elif pnpm lefthook -h >/dev/null 2>&1",
    "then",
    "pnpm lefthook \"$@\"",
    "elif swift package lefthook >/dev/null 2>&1",
    "then",
    "swift package --build-path .build/lefthook --disable-sandbox lefthook \"$@\"",
    "elif command -v mint >/dev/null 2>&1",
    "then",
    "mint run csjones/lefthook-plugin \"$@\"",
    "elif uv run lefthook -h >/dev/null 2>&1",
    "then",
    "uv run lefthook \"$@\"",
    "elif composer exec lefthook -- -h >/dev/null 2>&1",
    "then",
    "composer exec lefthook -- \"$@\"",
    "elif mise exec -- lefthook -h >/dev/null 2>&1",
    "then",
    "mise exec -- lefthook \"$@\"",
    "elif devbox run lefthook -h >/dev/null 2>&1",
    "then",
    "devbox run lefthook \"$@\"",
    "else",
    "echo \"Can't find lefthook in PATH\"",
    "echo \"ERROR: Operation is aborted due to lefthook settings.\"",
    "echo \"Make sure lefthook is available in your environment and re-try.\"",
    "echo \"To skip these checks use --no-verify git argument or set LEFTHOOK=0 env variable.\"",
    "exit 1",
    "fi",
    "fi",
    "}",
];

/// Interpreters read as POSIX shell.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ash", "ksh"];

/// System folders a shell named by its full path may be in (anything else may be the
/// project's own program).
const TRUSTED_SHELL_DIRS: &[&str] = &[
    "/bin",
    "/usr/bin",
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/opt/local/bin",
    "/run/current-system/sw/bin",
];

/// bun's own commands: `bun <name>` runs a script (or a file, or a bin) otherwise.
const BUN_BUILTINS: &[&str] = &[
    "a", "add", "audit", "build", "c", "create", "exec", "i", "info", "init", "install", "link",
    "outdated", "patch", "pm", "publish", "remove", "repl", "rm", "unlink", "update", "upgrade",
    "why", "x",
];

/// Flags of `npm`/`pnpm`/`yarn`/`bun` around `run` that don't change which script runs.
const PM_BENIGN_FLAGS: &[&str] = &["-s", "--silent", "--if-present"];

/// Variables that change what a command runs (a prefix `NAME=value` or `env NAME=value`).
const RISKY_VARS: &[&str] = &[
    "PATH",
    "BASH_ENV",
    "ENV",
    "SHELL",
    "HOME",
    "XDG_CONFIG_HOME",
    "IFS",
    "CDPATH",
    "PS4",
    "PROMPT_COMMAND",
    "SHELLOPTS",
    "BASHOPTS",
    "GLOBIGNORE",
    "ZDOTDIR",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "RUBYLIB",
];

/// Variable name prefixes that change what a command runs (compared ignoring case).
const RISKY_VAR_PREFIXES: &[&str] = &[
    "NODE_",
    "NPM_CONFIG_",
    "YARN_",
    "PNPM_",
    "BUN_",
    "COREPACK_",
    "LD_",
    "DYLD_",
    "GIT_",
    "LEFTHOOK",
    "HUSKY",
    "PRE_COMMIT",
    "PYTHON",
];

fn risky_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    RISKY_VARS.contains(&upper.as_str()) || RISKY_VAR_PREFIXES.iter().any(|p| upper.starts_with(p))
}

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
    ".config/lefthook-local.yml",
    ".config/lefthook-local.yaml",
    ".config/lefthook-local.json",
    ".config/lefthook-local.jsonc",
    ".config/lefthook-local.toml",
];

/// pre-commit's stage names for the git hooks (with their old names).
fn pre_commit_stage(stage: &str) -> &str {
    match stage {
        "commit" => "pre-commit",
        "push" => "pre-push",
        "merge-commit" => "pre-merge-commit",
        s => s,
    }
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
    let words: Vec<&str> = rest.split_whitespace().collect();
    shell_command(&words, false)
}

/// Whether `words` (a `#!` line, a lefthook `runner`) run a POSIX shell from the system with
/// only `-e`, `-u`, `-x`: `/usr/bin/env sh`, a shell in [`TRUSTED_SHELL_DIRS`], or (with
/// `bare`, looked up in git's `PATH`) a shell's bare name.
fn shell_command(words: &[&str], bare: bool) -> bool {
    let Some((prog, rest)) = words.split_first() else {
        return false;
    };
    let rest = if matches!(*prog, "/usr/bin/env" | "/bin/env") {
        match rest.split_first() {
            Some((name, rest)) if SHELLS.contains(name) => rest,
            _ => return false,
        }
    } else if trusted_shell(prog) || (bare && SHELLS.contains(prog)) {
        rest
    } else {
        return false;
    };
    rest.iter().all(|w| {
        w.len() > 1 && w.starts_with('-') && w[1..].chars().all(|c| matches!(c, 'e' | 'u' | 'x'))
    })
}

/// A shell named by its full path in a system folder.
fn trusted_shell(prog: &str) -> bool {
    prog.rsplit_once('/')
        .is_some_and(|(dir, name)| TRUSTED_SHELL_DIRS.contains(&dir) && SHELLS.contains(&name))
}

/// Whether a script, read as a whole, keeps every command at the top level: no subshell,
/// group, branch, loop, function or nested shell (where a `cd` may not apply to what follows).
fn plain_script(text: &str) -> bool {
    const COMPOUND: &[&str] = &[
        "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
        "function", "select", "eval", "xargs", "-c", "!",
    ];
    !text.contains(['(', ')', '{', '}', '`'])
        && !text
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|'))
            .any(|w| COMPOUND.contains(&w))
}

/// Whether YAML text may hold an anchor or alias (`&a`, `*a`): such a file is not read (an
/// alias can expand a small file into a huge value). Errs on the side of yes.
fn yaml_has_refs(text: &str) -> bool {
    // The indentation of the line a block scalar (`|`, `>`) started on.
    let mut block: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim_start_matches([' ', '\t']);
        let indent = raw.len() - line.len();
        if let Some(b) = block {
            if line.is_empty() || indent > b {
                continue;
            }
            block = None;
        }
        if yaml_line_has_ref(line) {
            return true;
        }
        let value = line.trim_end();
        let tail = value.trim_end_matches(|c: char| c == '-' || c == '+' || c.is_ascii_digit());
        if (tail.ends_with('|') || tail.ends_with('>'))
            && (tail.len() == 1 || tail[..tail.len() - 1].ends_with([' ', '\t']))
        {
            block = Some(indent);
        }
    }
    false
}

/// Whether one YAML line has `&` or `*` where a node starts.
fn yaml_line_has_ref(line: &str) -> bool {
    let b = line.as_bytes();
    let space = |i: usize| b.get(i).is_none_or(|c| *c == b' ' || *c == b'\t');
    let mut i = 0;
    let mut start = true;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if q == b'"' && c == b'\\' {
                i += 1;
            } else if c == q {
                if q == b'\'' && b.get(i + 1) == Some(&b'\'') {
                    i += 1;
                } else {
                    quote = None;
                }
            }
            i += 1;
            continue;
        }
        if start {
            match c {
                b' ' | b'\t' | b'[' | b'{' => {}
                b'&' | b'*' => return true,
                b'#' => return false,
                b'-' | b'?' if space(i + 1) => {}
                b'!' => {
                    // A tag: the node goes on after it.
                    while i < b.len() && !space(i) {
                        i += 1;
                    }
                    continue;
                }
                b'"' | b'\'' => {
                    quote = Some(c);
                    start = false;
                }
                _ => start = false,
            }
            i += 1;
            continue;
        }
        match c {
            b'#' if space(i.wrapping_sub(1)) => return false,
            b':' if space(i + 1) => start = true,
            b',' | b'[' | b'{' => start = true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// YAML text as JSON, refusing anchors and aliases ([`yaml_has_refs`]).
fn yaml(text: &str) -> Option<Value> {
    if yaml_has_refs(text) {
        return None;
    }
    serde_yaml_ng::from_str::<Value>(text).ok()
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
    yaml(text)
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
            self.limit_hit = true;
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

    /// The files a runner loads from the home folder: one there is opaque (it is never read),
    /// and so is a home folder that isn't known (`None`).
    fn home_files_absent(
        &mut self,
        hook: &str,
        via: &[String],
        files: Option<Vec<PathBuf>>,
    ) -> bool {
        let Some(files) = files else {
            self.opaque(hook, via, Opaque::Dynamic);
            return false;
        };
        for f in &files {
            if std::fs::symlink_metadata(f).is_ok() {
                self.opaque(hook, via, Opaque::Outside);
                return false;
            }
        }
        true
    }

    /// husky's startup files in the home folder (`None`: the home folder isn't known).
    fn husky_home_files(&self, v8: bool) -> Option<Vec<PathBuf>> {
        let home = self.home.as_ref()?;
        let mut out = vec![home.join(".huskyrc")];
        if !v8 {
            out.push(home.join(".huskyrc.sh"));
            out.push(home.join(".config/husky/init.sh"));
            if let Some(x) = &self.xdg_config {
                out.push(x.join("husky/init.sh"));
            }
        }
        Some(out)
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
        if let Some(shim) = pre_commit_shim(&text) {
            let top = self.top.clone();
            return match shim {
                Some(shim) if shim.hook_type == hook => {
                    if !self.system_python(&shim.python) {
                        // A Python in the checkout (or a relative one) is the project's code.
                        self.opaque(hook, &via, Opaque::Unsupported);
                    }
                    self.command(hook, &via, "pre-commit run", Some(&top));
                    self.pre_commit(hook, &via, &shim.config, 1);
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

    /// pre-commit's `INSTALL_PYTHON`: a `python…` program by its full path, outside the
    /// checkout and its git folders (empty: pre-commit is looked up in git's `PATH`).
    fn system_python(&self, py: &str) -> bool {
        if py.is_empty() {
            return true;
        }
        let p = Path::new(py);
        let inside =
            |p: &Path| p.starts_with(&self.top) || self.git_dirs.iter().any(|g| p.starts_with(g));
        p.is_absolute()
            && !p.components().any(|c| matches!(c, Component::ParentDir))
            && !inside(p)
            && std::fs::canonicalize(p).map_or(true, |c| !inside(&c))
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("python"))
    }

    /// husky 9: `.husky/_/<hook>` sources the runner `h`, which runs `.husky/<hook>`.
    fn husky_shim(&mut self, hook: &str, dir: &Path, via: Vec<String>) {
        let runner = self.digest_of(&dir.join("h"));
        if !runner.is_some_and(|d| HUSKY_RUNNERS.contains(&d.as_str())) {
            return self.opaque(hook, &via, Opaque::Unsupported);
        }
        let home = self.husky_home_files(false);
        if !self.home_files_absent(hook, &via, home) {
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
                // The runner runs it with `sh -e`, whatever its first line says, with
                // `node_modules/.bin` first in `PATH`.
                let body = text
                    .strip_prefix("#!")
                    .map_or(text.as_str(), |_| {
                        text.split_once('\n').map_or("", |(_, b)| b)
                    })
                    .to_owned();
                let dir = parent.to_path_buf();
                self.with_bins(Bins::Shell, |r| {
                    r.script(hook, &via, &body, Some(top), Some(dir), 1);
                });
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
        if !self.home_files_absent(hook, via, home) {
            return None;
        }
        Some(
            text.lines()
                .filter(|l| !HUSKY_SOURCE_LINES.contains(&l.trim()))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Runs `f` with commands looked up as `bins` says.
    fn with_bins<R>(&mut self, bins: Bins, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = std::mem::replace(&mut self.bins, bins);
        let out = f(self);
        self.bins = saved;
        out
    }

    /// Classifies one command as if the agent ran it in `cwd`, and lists it.
    fn command(&mut self, hook: &str, via: &[String], text: &str, cwd: Option<&Path>) -> u8 {
        self.command_at(hook, via, text, cwd, false)
    }

    /// [`Self::command`]; with `project`, never below project code (it runs a program from the
    /// project's `node_modules/.bin`).
    fn command_at(
        &mut self,
        hook: &str,
        via: &[String],
        text: &str,
        cwd: Option<&Path>,
        project: bool,
    ) -> u8 {
        if self.report.commands.len() >= MAX_COMMANDS {
            if !self.limit_hit {
                self.limit_hit = true;
                self.opaque(hook, via, Opaque::Limit);
            }
            return LIMIT_LEVEL;
        }
        let cls = self.classify(text, cwd);
        let mut level = cls.level;
        let mut action_id = cls.action_id.clone();
        let mut raised_by = cls
            .part_decisions
            .iter()
            .filter(|p| p.level >= cls.level)
            .find_map(|p| p.raised_by.clone());
        if project {
            let (floor, action) = self.project_code();
            if level < floor {
                level = floor;
                action_id = action;
                raised_by = Some(PROJECT_BIN.to_owned());
            }
        }
        let mut shown: String = text.chars().take(MAX_SHOWN).collect();
        if shown.len() < text.len() {
            shown.push('…');
        }
        self.hash.update(b"cmd\0");
        self.hash.update(text.as_bytes());
        self.hash.update([0, level]);
        self.report.commands.push(HookCommand {
            hook: hook.to_owned(),
            via: via.to_vec(),
            command: shown,
            action_id,
            level,
            raised_by,
        });
        level
    }

    /// The command map's level and action for running the project's own code here.
    fn project_code(&mut self) -> (u8, String) {
        if let Some(p) = &self.project {
            return p.clone();
        }
        let top = self.top.clone();
        let cls = self.classify("node ./project-code.js", Some(&top));
        let p = (cls.level.max(1), cls.action_id);
        self.project = Some(p.clone());
        p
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
            // Shell the normalizer doesn't read: opaque, and what the command map makes of
            // the whole (`unknown`).
            self.opaque(hook, via, Opaque::Dynamic);
            self.command(hook, via, &text, cwd.as_deref());
            return;
        };
        let plain = plain_script(&text);
        let mut cwd = cwd;
        let mut whole: Vec<(&'static str, String)> = Vec::new();
        let mut top_level = 0u8;
        for (i, part) in parts.iter().enumerate() {
            if self.limit_hit {
                break;
            }
            if matches!(part.argv.first().map(String::as_str), Some("cd"))
                && part.dynamic.first() == Some(&false)
            {
                // A `cd` moves what follows only when it surely runs, at the top level.
                let sure = plain
                    && matches!(part.sep, "" | ";")
                    && parts.get(i + 1).is_none_or(|p| p.sep != "|");
                let next = if sure {
                    self.cd(cwd.as_deref(), part)
                } else {
                    None
                };
                if part.redirects || cwd.is_none() || next.is_none() {
                    let level = self.command(hook, via, &part.text, cwd.as_deref());
                    top_level = top_level.max(level);
                }
                cwd = next;
                whole.push((part.sep, part.text.clone()));
                continue;
            }
            let (level, text) = self.part(hook, via, part, cwd.as_deref(), depth);
            top_level = top_level.max(level);
            whole.push((part.sep, text));
        }
        if whole.len() > 1 && !self.limit_hit {
            let joined = join_shell_parts(whole.iter().map(|(s, t)| (*s, t.as_str())));
            let cls = self.classify(&joined, start.as_deref());
            if cls.level > top_level {
                self.command(hook, via, &joined, start.as_deref());
            }
        }
    }

    /// One command of a script: unwrapped (`env X=1 …`, `exec …`), a launcher (`npx x`)
    /// replaced by what it launches, classified and listed, and what it hands off to read.
    /// Its level, and its text for the whole-script check.
    fn part(
        &mut self,
        hook: &str,
        via: &[String],
        part: &ShellPart,
        cwd: Option<&Path>,
        depth: usize,
    ) -> (u8, String) {
        let all = words_of(&part.argv, &part.dynamic);
        let words = match unwrap_command(&all) {
            Ok(w) => w,
            Err(code) => {
                self.opaque(hook, via, code);
                return (self.command(hook, via, &part.text, cwd), part.text.clone());
            }
        };
        let Some(&(name, dynamic)) = words.first() else {
            return (self.command(hook, via, &part.text, cwd), part.text.clone());
        };
        let bins = self.bins;
        let project = !dynamic && self.shadowed(name, cwd, bins);
        if !project {
            match self.launched(hook, via, part, words, cwd) {
                Launch::NotLauncher => {}
                Launch::Rejected => {
                    return (self.command(hook, via, &part.text, cwd), part.text.clone());
                }
                Launch::Run {
                    words: inner,
                    project,
                } => {
                    let text = inner
                        .iter()
                        .map(|(w, d)| quote(w, *d))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let level = self.command_at(hook, via, &text, cwd, project);
                    let inner = words_ref(&inner);
                    match unwrap_command(&inner) {
                        Ok(w) => self.hand_off(hook, via, w, &text, cwd, depth),
                        Err(code) => self.opaque(hook, via, code),
                    }
                    return (level, text);
                }
            }
        }
        let level = self.command_at(hook, via, &part.text, cwd, project);
        if !dynamic {
            self.hand_off(hook, via, words, &part.text, cwd, depth);
        }
        (level, part.text.clone())
    }

    /// Where a `cd` leaves the script (`None`: somewhere not known).
    fn cd(&self, cwd: Option<&Path>, part: &ShellPart) -> Option<PathBuf> {
        let cwd = cwd?;
        match (part.argv.as_slice(), part.dynamic.as_slice()) {
            ([_, dir], [_, false]) if !dir.starts_with(['-', '~']) => {
                let next = join_inside(&self.top, cwd, dir)?;
                let canon = std::fs::canonicalize(&next).ok()?;
                (canon.starts_with(&self.top) && canon.is_dir()).then_some(canon)
            }
            _ => None,
        }
    }

    fn rejected(&mut self, hook: &str, via: &[String], code: Opaque) -> Launch {
        self.opaque(hook, via, code);
        Launch::Rejected
    }

    /// `npx x`, `pnpm exec x`, `bunx x`, `yarn exec x`: the command they launch.
    fn launched(
        &mut self,
        hook: &str,
        via: &[String],
        part: &ShellPart,
        words: &[(&str, bool)],
        cwd: Option<&Path>,
    ) -> Launch {
        let (rest, may_download): (&[(&str, bool)], bool) = match words {
            [("npx" | "pnpx" | "bunx", false), rest @ ..] => (rest, true),
            [("npm", false), ("exec" | "x", false), rest @ ..] => (rest, true),
            [("bun", false), ("x", false), rest @ ..] => (rest, true),
            [("pnpm" | "yarn", false), ("exec", false), rest @ ..] => (rest, false),
            // Always fetched from the registry.
            [("pnpm" | "yarn", false), ("dlx", false), ..] => {
                return self.rejected(hook, via, Opaque::Dynamic)
            }
            _ => return Launch::NotLauncher,
        };
        if part.redirects {
            return self.rejected(hook, via, Opaque::Dynamic);
        }
        let mut no_install = false;
        let mut i = 0;
        while let Some(&(w, dynamic)) = rest.get(i) {
            if dynamic {
                return self.rejected(hook, via, Opaque::Dynamic);
            }
            match w {
                "--no" | "--no-install" => no_install = true,
                "-y" | "--yes" | "-q" | "--quiet" | "--silent" => {}
                "--" => {
                    i += 1;
                    break;
                }
                // `-p`, `-c`, `--package`: another package, or a shell command.
                w if w.starts_with('-') => return self.rejected(hook, via, Opaque::Unsupported),
                _ => break,
            }
            i += 1;
        }
        let Some(&(bin, false)) = rest.get(i) else {
            return self.rejected(hook, via, Opaque::Dynamic);
        };
        let inner: Vec<(String, bool)> = rest[i..]
            .iter()
            .map(|(w, d)| ((*w).to_owned(), *d))
            .collect();
        if self.bin_installed(bin, cwd) {
            // The project's own program.
            return Launch::Run {
                words: inner,
                project: true,
            };
        }
        if may_download && !no_install {
            // Fetched from the registry when it runs.
            return self.rejected(hook, via, Opaque::Dynamic);
        }
        // Not installed: run from `PATH` (`node_modules/.bin` first), or as a path.
        let project = self.shadowed(bin, cwd, Bins::Direct);
        Launch::Run {
            words: inner,
            project,
        }
    }

    /// Whether `node_modules/.bin/<bin>` is in `cwd` or a folder above it, inside the checkout.
    fn bin_installed(&mut self, bin: &str, cwd: Option<&Path>) -> bool {
        if bin.is_empty() || bin.contains(['/', '\\', '@']) {
            return false;
        }
        match cwd {
            Some(cwd) => self.find_bin(bin, cwd),
            None => false,
        }
    }

    /// Whether `name`, looked up as `bins` says, runs the project's `node_modules/.bin/<name>`
    /// (in a folder not known, it may).
    fn shadowed(&mut self, name: &str, cwd: Option<&Path>, bins: Bins) -> bool {
        if bins == Bins::System
            || name.is_empty()
            || name.contains(['/', '\\'])
            || is_assignment(name)
            || (bins == Bins::Shell && SH_BUILTINS.contains(&name))
        {
            return false;
        }
        match cwd {
            Some(cwd) => self.find_bin(name, cwd),
            None => true,
        }
    }

    /// Looks for `node_modules/.bin/<name>` from `dir` up to the checkout's top. Whether each
    /// is there, and what the one found resolves to, go into the digest.
    fn find_bin(&mut self, name: &str, dir: &Path) -> bool {
        let mut dir = dir.to_path_buf();
        loop {
            let candidate = dir.join("node_modules").join(".bin").join(name);
            let there = std::fs::symlink_metadata(&candidate).is_ok();
            let label = self.label(&candidate);
            self.hash.update(b"bin\0");
            self.hash.update(label.as_bytes());
            self.hash.update([0, u8::from(there)]);
            if there {
                // Inside the checkout or not, it is the project's choice: never read, only
                // recorded.
                let target = std::fs::canonicalize(&candidate)
                    .ok()
                    .filter(|c| c.starts_with(&self.top))
                    .map_or_else(
                        || "outside".to_owned(),
                        |c| {
                            let meta = std::fs::metadata(&c).ok();
                            format!(
                                "{}\0{:?}\0{:?}",
                                self.label(&c),
                                meta.as_ref().map(std::fs::Metadata::len),
                                meta.and_then(|m| m.modified().ok()),
                            )
                        },
                    );
                self.hash.update(target.as_bytes());
                self.hash.update([0]);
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
        words: &[(&str, bool)],
        text: &str,
        cwd: Option<&Path>,
        depth: usize,
    ) {
        let Some(&(cmd, false)) = words.first() else {
            return;
        };
        let kind = HandOff::of(cmd, words);
        if kind == HandOff::None {
            return;
        }
        let mut via = via.to_vec();
        via.push(text.chars().take(MAX_SHOWN).collect());
        if kind == HandOff::Unread {
            return self.opaque(hook, &via, Opaque::Unsupported);
        }
        let Some(cwd) = cwd else {
            return self.opaque(hook, &via, Opaque::Dynamic);
        };
        let next = depth + 1;
        if next > MAX_DEPTH {
            return self.opaque(hook, &via, Opaque::Depth);
        }
        match kind {
            HandOff::None | HandOff::Unread => {}
            HandOff::Package => self.with_bins(Bins::Shell, |r| {
                r.package_script(hook, &via, words, cwd, next);
            }),
            HandOff::LintStaged => self.lint_staged(hook, &via, &words[1..], cwd, next),
            HandOff::Lefthook => match lefthook_hook_name(&words[1..]) {
                Some(name) => self.lefthook(hook, &via, &name, next),
                None => self.opaque(hook, &via, Opaque::Dynamic),
            },
            HandOff::PreCommit => match pre_commit_args(words) {
                Ok((config, stage)) => match join_inside(&self.top, cwd, &config) {
                    Some(path) => self.pre_commit_file(hook, &via, &path, &stage, next),
                    None => self.opaque(hook, &via, Opaque::Outside),
                },
                Err(code) => self.opaque(hook, &via, code),
            },
            HandOff::ScriptFile(i) => {
                let Some(&(path, false)) = words.get(i) else {
                    return self.opaque(hook, &via, Opaque::Dynamic);
                };
                if matches!(cmd, "source" | ".") && !path.contains('/') {
                    // Looked up in `PATH`.
                    return self.opaque(hook, &via, Opaque::Dynamic);
                }
                let Some(file) = join_inside(&self.top, cwd, path) else {
                    return self.opaque(hook, &via, Opaque::Outside);
                };
                let label = self.label(&file);
                via.push(label);
                match self.read(&file, false) {
                    Got::Text(body) => {
                        let mut body = body;
                        // `sh file`, `. file`: the shell runs it, whatever its first line says.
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

    /// `npm run x`, `npm test`, `pnpm x`, `yarn run x`, `bun run x`, `bun x.ts`, …
    fn package_script(
        &mut self,
        hook: &str,
        via: &[String],
        words: &[(&str, bool)],
        cwd: &Path,
        depth: usize,
    ) {
        let pm = words[0].0;
        let mut rest = &words[1..];
        let mut explicit_run = false;
        // Options around `run`: only those that don't change what runs.
        loop {
            match rest.first() {
                Some(&(w, false)) if PM_BENIGN_FLAGS.contains(&w) => rest = &rest[1..],
                Some(&(w, _)) if w.starts_with('-') => {
                    return self.opaque(hook, via, Opaque::Dynamic)
                }
                Some(&("run" | "run-script", false)) if !explicit_run => {
                    explicit_run = true;
                    rest = &rest[1..];
                }
                Some(&("rum" | "urn", false)) if !explicit_run && pm == "npm" => {
                    explicit_run = true;
                    rest = &rest[1..];
                }
                _ => break,
            }
        }
        let Some(&(name, false)) = rest.first() else {
            return self.opaque(hook, via, Opaque::Dynamic);
        };
        let name = match name {
            "t" | "tst" if pm == "npm" && !explicit_run => "test",
            n => n,
        };
        let Some((dir, scripts)) = self.scripts(cwd) else {
            if pm == "bun" && !explicit_run {
                // `bun x.ts`: a file or a bin, not a script.
                return self.opaque(hook, via, Opaque::Dynamic);
            }
            // No package.json: the command fails before running anything.
            return;
        };
        let scripts = match scripts {
            Ok(s) => s,
            Err(code) => return self.opaque(hook, via, code),
        };
        let bun_runner = pm == "bun" && !explicit_run && name == "test";
        let npm_lifecycle = pm == "npm" && LIFECYCLE.contains(&name);
        if bun_runner || (!explicit_run && !npm_lifecycle && !scripts.contains_key(name)) {
            // `yarn eslint`, `pnpm tsc`: a bin, not a script. `bun test`: bun's test runner.
            if pm != "npm" && !bun_runner && self.bin_installed(name, Some(&dir)) {
                let inner: Vec<(String, bool)> =
                    rest.iter().map(|(w, d)| ((*w).to_owned(), *d)).collect();
                let text = inner
                    .iter()
                    .map(|(w, d)| quote(w, *d))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.command_at(hook, via, &text, Some(&dir), true);
                let inner = words_ref(&inner);
                match unwrap_command(&inner) {
                    Ok(w) => self.hand_off(hook, via, w, &text, Some(&dir), depth),
                    Err(code) => self.opaque(hook, via, code),
                }
            } else {
                self.opaque(hook, via, Opaque::Dynamic);
            }
            return;
        }
        // What follows the name goes to the script (npm takes its own flags before `--`).
        let mut args: Vec<String> = Vec::new();
        let mut after_dashes = pm != "npm";
        for (w, d) in &rest[1..] {
            if !after_dashes {
                match *w {
                    "--" => {
                        after_dashes = true;
                        continue;
                    }
                    w if PM_BENIGN_FLAGS.contains(&w) => continue,
                    w if w.starts_with('-') => return self.opaque(hook, via, Opaque::Dynamic),
                    _ => {}
                }
            }
            args.push(quote(w, *d));
        }
        let names = [format!("pre{name}"), name.to_owned(), format!("post{name}")];
        for n in &names {
            if self.limit_hit {
                break;
            }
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
        let mut i = 0;
        while let Some(&(w, d)) = args.get(i) {
            if d {
                return self.opaque(hook, via, Opaque::Dynamic);
            }
            match w {
                "-c" | "--config" => match args.get(i + 1) {
                    Some(&(c, false)) => {
                        config = Some(c.to_owned());
                        i += 1;
                    }
                    _ => return self.opaque(hook, via, Opaque::Dynamic),
                },
                w if w.starts_with("--config=") => config = Some(w["--config=".len()..].to_owned()),
                "--cwd" => return self.opaque(hook, via, Opaque::Dynamic),
                w if w.starts_with("--cwd=") => return self.opaque(hook, via, Opaque::Dynamic),
                // `-c<file>`; `-c=<file>` is read differently by different versions.
                w if w.starts_with("-c") && !w.starts_with("--") => {
                    let c = &w[2..];
                    if c.starts_with('=') {
                        return self.opaque(hook, via, Opaque::Dynamic);
                    }
                    config = Some(c.to_owned());
                }
                _ => {}
            }
            i += 1;
        }
        if let Some(c) = config {
            if c == "-" {
                // The config comes on stdin.
                return self.opaque(hook, via, Opaque::Dynamic);
            }
            let Some(path) = join_inside(&self.top, cwd, &c) else {
                return self.opaque(hook, via, Opaque::Outside);
            };
            return self.lint_staged_file(hook, via, &path, cwd, depth);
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
            if self.limit_hit {
                break;
            }
            for name in LINT_STAGED_FILES {
                let path = dir.join(name);
                if std::fs::symlink_metadata(&path).is_ok() {
                    self.lint_staged_file(hook, via, &path, cwd, depth);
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
                            self.lint_staged_config(hook, &v, &cfg, &dir, cwd, depth);
                        }
                    }
                    Got::Missing => {}
                    Got::Opaque(code) => self.opaque(hook, via, code),
                }
            }
        }
    }

    fn lint_staged_file(
        &mut self,
        hook: &str,
        via: &[String],
        path: &Path,
        cwd: &Path,
        depth: usize,
    ) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut v = via.to_vec();
        v.push(self.label(path));
        let text = match self.read(path, false) {
            Got::Text(t) => t,
            Got::Missing => return,
            Got::Opaque(code) => return self.opaque(hook, &v, code),
        };
        let js = [".js", ".cjs", ".mjs", ".ts", ".mts", ".cts"]
            .iter()
            .any(|e| name.ends_with(e));
        if js {
            // A JavaScript config is code; what it returns is only known when it runs. Read
            // (so a change asks again), not run.
            return self.opaque(hook, &v, Opaque::Unsupported);
        }
        let cfg = if name == "package.json" {
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|j| j.get("lint-staged").cloned())
        } else {
            yaml(&text)
        };
        let Some(cfg) = cfg else {
            return self.opaque(hook, &v, Opaque::Unsupported);
        };
        let dir = path.parent().unwrap_or(&self.top).to_path_buf();
        self.lint_staged_config(hook, &v, &cfg, &dir, cwd, depth);
    }

    fn lint_staged_config(
        &mut self,
        hook: &str,
        via: &[String],
        cfg: &Value,
        dir: &Path,
        cwd: &Path,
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
                if self.limit_hit {
                    return;
                }
                let Some(c) = c.as_str() else {
                    self.opaque(hook, &v, Opaque::Unsupported);
                    continue;
                };
                // lint-staged runs each where it was started, with the matching staged files
                // appended, its bins found in `node_modules/.bin` first, without a shell.
                let text = format!("{c} {FILES_WORD}");
                let (cwd, dir) = (cwd.to_path_buf(), dir.to_path_buf());
                self.with_bins(Bins::Direct, |r| {
                    r.script(hook, &v, &text, Some(cwd), Some(dir), depth);
                });
            }
        }
    }

    /// lefthook: the jobs of `hook_name` in every lefthook config at the top.
    fn lefthook(&mut self, hook: &str, via: &[String], hook_name: &str, depth: usize) {
        // Without a config lefthook runs nothing.
        for name in LEFTHOOK_FILES {
            if self.limit_hit {
                break;
            }
            let path = self.top.join(name);
            if std::fs::symlink_metadata(&path).is_err() {
                continue;
            }
            let mut v = via.to_vec();
            v.push(self.label(&path));
            let text = match self.read(&path, false) {
                Got::Text(t) => t,
                Got::Missing => continue,
                Got::Opaque(code) => {
                    self.opaque(hook, &v, code);
                    continue;
                }
            };
            if name.ends_with(".jsonc") {
                self.opaque(hook, &v, Opaque::Unsupported);
                continue;
            }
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
            let lh = Lefthook {
                name: hook_name,
                source_dirs: &source_dirs,
            };
            let top = self.top.clone();
            self.lefthook_section(hook, &v, &lh, section, &top, depth);
        }
    }

    fn lefthook_section(
        &mut self,
        hook: &str,
        via: &[String],
        lh: &Lefthook<'_>,
        section: &Value,
        cwd: &Path,
        depth: usize,
    ) {
        if depth > MAX_DEPTH {
            return self.opaque(hook, via, Opaque::Depth);
        }
        let Some(obj) = section.as_object() else {
            return self.opaque(hook, via, Opaque::Unsupported);
        };
        // The hook's own `files` command and `skip`/`only` conditions.
        self.lefthook_extras(hook, via, obj, cwd, depth);
        let hook_name = lh.name;
        if let Some(cmds) = obj.get("commands") {
            let Some(cmds) = cmds.as_object() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            for (name, job) in cmds {
                let mut v = via.to_vec();
                v.push(format!("lefthook {hook_name}/{name}"));
                self.lefthook_job(hook, &v, lh, job, cwd, depth);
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
                self.lefthook_job(hook, &v, lh, &job, cwd, depth);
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
                self.lefthook_job(hook, &v, lh, job, cwd, depth);
            }
        }
    }

    /// A lefthook hook's or job's `files` command and the `run` commands of its `skip` and
    /// `only` conditions.
    fn lefthook_extras(
        &mut self,
        hook: &str,
        via: &[String],
        obj: &serde_json::Map<String, Value>,
        cwd: &Path,
        depth: usize,
    ) {
        let mut cmds: Vec<&Value> = obj.get("files").into_iter().collect();
        for key in ["skip", "only"] {
            match obj.get(key) {
                Some(Value::Array(items)) => {
                    cmds.extend(items.iter().filter_map(|i| i.get("run")));
                }
                Some(o @ Value::Object(_)) => cmds.extend(o.get("run")),
                _ => {}
            }
        }
        for cmd in cmds {
            if self.limit_hit {
                return;
            }
            let Some(cmd) = cmd.as_str() else {
                self.opaque(hook, via, Opaque::Unsupported);
                continue;
            };
            let Some(text) = lefthook_placeholders(cmd) else {
                self.opaque(hook, via, Opaque::Dynamic);
                continue;
            };
            let dir = cwd.to_path_buf();
            self.script(hook, via, &text, Some(dir.clone()), Some(dir), depth);
        }
    }

    /// A lefthook `root`: a folder inside the checkout (`None` otherwise).
    fn lefthook_root(&self, root: &str) -> Option<PathBuf> {
        let joined = join_inside(&self.top, &self.top, root)?;
        match std::fs::canonicalize(&joined) {
            Ok(canon) => canon.starts_with(&self.top).then_some(canon),
            // Not there: lefthook fails to start it.
            Err(_) => Some(joined),
        }
    }

    fn lefthook_job(
        &mut self,
        hook: &str,
        via: &[String],
        lh: &Lefthook<'_>,
        job: &Value,
        cwd: &Path,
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
            None => Some(cwd.to_path_buf()),
            Some(Value::String(root)) => self.lefthook_root(root),
            Some(_) => None,
        };
        let Some(cwd) = cwd else {
            return self.opaque(hook, via, Opaque::Outside);
        };
        self.lefthook_extras(hook, via, obj, &cwd, depth);
        if let Some(group) = obj.get("group") {
            return self.lefthook_section(hook, via, lh, group, &cwd, depth + 1);
        }
        if let Some(cmd) = obj.get("run") {
            let Some(cmd) = cmd.as_str() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            match lefthook_placeholders(cmd) {
                Some(text) => {
                    self.script(
                        hook,
                        via,
                        &text,
                        Some(cwd.clone()),
                        Some(cwd.clone()),
                        depth,
                    );
                }
                None => self.opaque(hook, via, Opaque::Dynamic),
            }
        }
        if let Some(script) = obj.get("script") {
            let Some(script) = script.as_str() else {
                return self.opaque(hook, via, Opaque::Unsupported);
            };
            let runner = obj.get("runner").and_then(Value::as_str);
            let shell_runner = match runner {
                None => true,
                Some(r) => shell_command(&r.split_whitespace().collect::<Vec<_>>(), true),
            };
            if !shell_runner {
                return self.opaque(hook, via, Opaque::NotShell);
            }
            for dir in lh.source_dirs {
                let rel = format!("{}/{}/{script}", dir.trim_end_matches('/'), lh.name);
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
        let Some(cfg) = yaml(&text) else {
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
            if self.limit_hit {
                return;
            }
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
                if self.limit_hit {
                    return;
                }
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
                        let want = pre_commit_stage(stage);
                        if !stages.iter().any(|s| pre_commit_stage(s) == want) {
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
                            self.command(hook, &hv, &text, Some(&top));
                            continue;
                        };
                        let Some(first) = parts.first() else { continue };
                        let mut argv: Vec<(String, bool)> = words_of(&first.argv, &first.dynamic)
                            .into_iter()
                            .map(|(w, d)| (w.to_owned(), d))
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
                        let words = words_ref(&argv);
                        self.hand_off(hook, &hv, &words, &shown, Some(&top), depth);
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

/// The lefthook hook being read: its name and where its script files are.
struct Lefthook<'a> {
    name: &'a str,
    source_dirs: &'a [String],
}

/// What a launcher (`npx x`) part comes to.
enum Launch {
    /// Not a launcher.
    NotLauncher,
    /// It runs these words; `project`: a program from the project's `node_modules/.bin`.
    Run {
        words: Vec<(String, bool)>,
        project: bool,
    },
    /// Not read (opaque): list the part as written.
    Rejected,
}

/// A command's words with whether each is dynamic (a word without that flag counts as dynamic).
fn words_of<'a>(argv: &'a [String], dynamic: &[bool]) -> Vec<(&'a str, bool)> {
    argv.iter()
        .map(String::as_str)
        .zip(dynamic.iter().copied().chain(std::iter::repeat(true)))
        .collect()
}

fn words_ref(words: &[(String, bool)]) -> Vec<(&str, bool)> {
    words.iter().map(|(w, d)| (w.as_str(), *d)).collect()
}

/// The command a part runs, past `NAME=value` prefixes and wrappers that run the rest
/// (`command`, `builtin`, `env`, `exec`, `time`, `nice`, `nohup`, `timeout`). Empty when it
/// runs none (`command -v x`, a bare `exec` with redirects). A variable that changes what runs
/// (`PATH=…`, `NODE_OPTIONS=…`) or a wrapper option not read here is [`Opaque::Dynamic`].
fn unwrap_command<'a, 'w>(words: &'a [(&'w str, bool)]) -> Result<&'a [(&'w str, bool)], Opaque> {
    let mut w = words;
    for _ in 0..32 {
        let Some((&(first, dynamic), rest)) = w.split_first() else {
            return Ok(w);
        };
        if is_assignment(first) {
            let name = first.split_once('=').map_or(first, |(n, _)| n);
            if risky_var(name) {
                return Err(Opaque::Dynamic);
            }
            w = rest;
            continue;
        }
        if dynamic {
            return Ok(w);
        }
        w = match first {
            "builtin" | "nohup" => skip_options(rest, &[], &[])?,
            "command" => {
                if matches!(rest.first(), Some(("-v" | "-V", _))) {
                    return Ok(&[]);
                }
                skip_options(rest, &["-p"], &[])?
            }
            "exec" => skip_options(rest, &[], &[])?,
            "time" => skip_options(rest, &["-p"], &[])?,
            "nice" => skip_options(rest, &["-#", "--adjustment="], &["-n", "--adjustment"])?,
            "timeout" => {
                let rest = skip_options(
                    rest,
                    &[
                        "--preserve-status",
                        "--foreground",
                        "-v",
                        "--verbose",
                        "--signal=",
                        "--kill-after=",
                    ],
                    &["-s", "-k", "--signal", "--kill-after"],
                )?;
                // The duration.
                match rest.split_first() {
                    Some((&(_, false), cmd)) => cmd,
                    _ => return Err(Opaque::Dynamic),
                }
            }
            "env" => skip_options(
                rest,
                &["-i", "-", "--ignore-environment", "--unset="],
                &["-u", "--unset"],
            )?,
            _ => return Ok(w),
        };
    }
    Err(Opaque::Dynamic)
}

/// A wrapper's options: `flags` take no value (`x=` takes one attached, `-#` is `-<number>`),
/// `valued` take the next word. `--` ends them; anything else is [`Opaque::Dynamic`].
fn skip_options<'a, 'w>(
    words: &'a [(&'w str, bool)],
    flags: &[&str],
    valued: &[&str],
) -> Result<&'a [(&'w str, bool)], Opaque> {
    let mut i = 0;
    while let Some(&(w, dynamic)) = words.get(i) {
        if dynamic {
            return Err(Opaque::Dynamic);
        }
        if w == "--" {
            return Ok(words.get(i + 1..).unwrap_or(&[]));
        }
        if !w.starts_with('-') {
            break;
        }
        let known = flags.iter().any(|f| {
            *f == w
                || (f.ends_with('=') && w.starts_with(f))
                || (*f == "-#" && w.len() > 1 && w[1..].chars().all(|c| c.is_ascii_digit()))
        });
        if known {
            i += 1;
        } else if valued.contains(&w) {
            i += 2;
        } else {
            return Err(Opaque::Dynamic);
        }
    }
    Ok(words.get(i..).unwrap_or(&[]))
}

/// The hook `lefthook [flags] run [flags] <hook>` runs (`None`: a flag or word not read here).
fn lefthook_hook_name(args: &[(&str, bool)]) -> Option<String> {
    const FLAGS: &[&str] = &[
        "-v",
        "--verbose",
        "--no-colors",
        "--no-tty",
        "-f",
        "--force",
        "--all-files",
        "--files-from-stdin",
        "--no-auto-install",
        "--no-stage-fixed",
        "--fail-on-changes",
    ];
    let mut run = false;
    for &(w, dynamic) in args {
        if dynamic {
            return None;
        }
        if FLAGS.contains(&w) || w.starts_with("--colors=") {
            continue;
        }
        if w.starts_with('-') {
            return None;
        }
        if !run {
            if w != "run" {
                return None;
            }
            run = true;
            continue;
        }
        return Some(w.to_owned());
    }
    None
}

/// `pre-commit run …` / `pre-commit hook-impl …`: the config it reads and the stage it runs.
fn pre_commit_args(words: &[(&str, bool)]) -> Result<(String, String), Opaque> {
    let sub = words.get(1).map(|w| w.0);
    let mut config = ".pre-commit-config.yaml".to_owned();
    let mut stage: Option<String> = None;
    let mut i = 2;
    while let Some(&(w, dynamic)) = words.get(i) {
        if dynamic {
            return Err(Opaque::Dynamic);
        }
        let value = || match words.get(i + 1) {
            Some(&(v, false)) => Ok(v.to_owned()),
            _ => Err(Opaque::Dynamic),
        };
        match w {
            "--" => break,
            "-c" | "--config" => {
                config = value()?;
                i += 1;
            }
            "--hook-stage" | "--hook-type" => {
                stage = Some(value()?);
                i += 1;
            }
            w if w.starts_with("--config=") => config = w["--config=".len()..].to_owned(),
            w if w.starts_with("--hook-stage=") => {
                stage = Some(w["--hook-stage=".len()..].to_owned())
            }
            w if w.starts_with("--hook-type=") => {
                stage = Some(w["--hook-type=".len()..].to_owned())
            }
            // `-c<file>`; `-c=<file>` isn't read the same everywhere.
            w if w.starts_with("-c") && !w.starts_with("--") => {
                if w[2..].starts_with('=') {
                    return Err(Opaque::Dynamic);
                }
                config = w[2..].to_owned();
            }
            _ => {}
        }
        i += 1;
    }
    let stage = match (stage, sub) {
        (Some(s), _) => s,
        (None, Some("run")) => "pre-commit".to_owned(),
        _ => return Err(Opaque::Dynamic),
    };
    Ok((config, stage))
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
    /// A shell started in a way not read here (`bash -l file`, `sh -s`).
    Unread,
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
            "pnpm" | "yarn" => match second {
                Some("run") => Self::Package,
                Some(w) if w.starts_with('-') => Self::Package,
                Some(w) if !PM_BUILTINS.contains(&w) => Self::Package,
                _ => Self::None,
            },
            "bun" => match second {
                Some("run" | "test") => Self::Package,
                Some(w) if w.starts_with('-') => Self::Package,
                Some(w) if !BUN_BUILTINS.contains(&w) => Self::Package,
                _ => Self::None,
            },
            "lint-staged" => Self::LintStaged,
            "lefthook" if words[1..].iter().any(|(w, _)| *w == "run") => Self::Lefthook,
            "pre-commit" if matches!(second, Some("run" | "hook-impl")) => Self::PreCommit,
            "source" | "." if words.len() > 1 => Self::ScriptFile(1),
            c if SHELLS.contains(&c) || trusted_shell(c) => Self::shell_file(words),
            // A path: a script in the repository (a program elsewhere is the command map's).
            c if c.contains('/') && !Path::new(c).is_absolute() => Self::ScriptFile(0),
            _ => Self::None,
        }
    }

    /// `sh [options] [--] file`: the file among the words.
    fn shell_file(words: &[(&str, bool)]) -> Self {
        let mut i = 1;
        while let Some(&(w, _)) = words.get(i) {
            match w {
                "--" => {
                    return if words.len() > i + 1 {
                        Self::ScriptFile(i + 1)
                    } else {
                        Self::None
                    }
                }
                "-o" | "+o" => i += 2,
                // The command map reads `sh -c '…'`; `sh -` reads stdin.
                "-c" | "-" => return Self::None,
                w if w.len() > 1 && (w.starts_with('-') || w.starts_with('+')) => {
                    if !w[1..]
                        .chars()
                        .all(|c| matches!(c, 'e' | 'u' | 'x' | 'v' | 'f' | 'a' | 'n'))
                    {
                        return Self::Unread;
                    }
                    i += 1;
                }
                _ => return Self::ScriptFile(i),
            }
        }
        Self::None
    }
}

/// pre-commit's generated hook, as read.
#[derive(Debug, PartialEq, Eq)]
struct PreCommitShim {
    config: String,
    hook_type: String,
    /// `INSTALL_PYTHON`, unquoted.
    python: String,
}

/// pre-commit's generated hook: `Some(Some(shim))`, `Some(None)` for one whose templated lines
/// aren't read here, `None` for another script.
fn pre_commit_shim(text: &str) -> Option<Option<PreCommitShim>> {
    let rest = text.strip_prefix(PRE_COMMIT_SHIM_HEAD)?;
    let (templated, tail) = rest.split_once("# end templated\n")?;
    if format!("# end templated\n{tail}") != PRE_COMMIT_SHIM_TAIL {
        return Some(None);
    }
    let mut config = None;
    let mut hook_type = None;
    let mut python = None;
    for line in templated.lines() {
        if let Some(py) = line.strip_prefix("INSTALL_PYTHON=") {
            let unquoted = py
                .strip_prefix('\'')
                .and_then(|p| p.strip_suffix('\''))
                .filter(|p| !p.contains('\''));
            let plain = (!py.is_empty()
                && py
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c)))
            .then_some(py);
            match unquoted.or(plain) {
                Some(p) => python = Some(p.to_owned()),
                None => return Some(None),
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
    let python = python.unwrap_or_default();
    match (config, hook_type) {
        (Some(c), Some(t)) if ok(&c) && ok(&t) => Some(Some(PreCommitShim {
            config: c,
            hook_type: t,
            python,
        })),
        (None, Some(t)) if ok(&t) => Some(Some(PreCommitShim {
            config: ".pre-commit-config.yaml".into(),
            hook_type: t,
            python,
        })),
        _ => Some(None),
    }
}

/// Whether `text` is lefthook's generated hook for `hook`: its lines, in the template's order.
fn lefthook_shim(text: &str, hook: &str) -> bool {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let Some((last, body)) = lines.split_last() else {
        return false;
    };
    if *last != format!("call_lefthook run \"{hook}\" \"$@\"") || !body.contains(&"call_lefthook()")
    {
        return false;
    }
    let mut known = LEFTHOOK_LINES.iter();
    body.iter().all(|l| known.any(|k| k == l))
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

    fn w<'a>(words: &[&'a str]) -> Vec<(&'a str, bool)> {
        words.iter().map(|w| (*w, false)).collect()
    }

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
            // A program named like a shell, but not the system's (C3).
            "#!./node_modules/.bin/sh\n",
            "#!/tmp/evil/bash\n",
            "#!/home/dev/repo/bin/sh\n",
            "#!/usr/bin/env ./sh\n",
            "#!/usr/bin/env node_modules/.bin/sh\n",
            "#!/usr/bin/env -S sh\n",
            "#!sh\n",
        ] {
            assert!(!shell_script(no), "{no}");
        }
        // lefthook's `runner`: a bare name is looked up in git's `PATH`.
        assert!(shell_command(&["bash"], true));
        assert!(shell_command(&["/bin/sh", "-e"], true));
        assert!(!shell_command(&["./scripts/bash"], true));
        assert!(!shell_command(&["/opt/evil/sh"], true));
        assert!(!shell_command(&["node"], true));
    }

    #[test]
    fn yaml_anchors_and_aliases_are_refused() {
        // A small file that would expand to billions of items.
        let mut bomb =
            String::from("a: &a [\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\",\"x\"]\n");
        for (i, c) in "bcdefghi".chars().enumerate() {
            let p = (b'a' + i as u8) as char;
            bomb.push_str(&format!(
                "{c}: &{c} [*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p},*{p}]\n"
            ));
        }
        let started = std::time::Instant::now();
        assert!(yaml(&bomb).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        for refs in [
            "base: &b {run: x}\npre-commit: *b\n",
            "pre-commit:\n  <<: *base\n",
            "- &a x\n- *a\n",
            "k: !!str &a x\n",
            "k: [1, *a]\n",
        ] {
            assert!(yaml_has_refs(refs), "{refs}");
        }
        for plain in [
            "run: eslint && prettier\n",
            "run: |\n  eslint \\\n  && prettier\n  *.ts\n",
            "glob: \"*.ts\"\nrun: echo ${HOME}\n",
            "run: 'a & *b' # &c\n",
        ] {
            assert!(!yaml_has_refs(plain), "{plain}");
            assert!(yaml(plain).is_some(), "{plain}");
        }
    }

    #[test]
    fn wrappers_and_prefixes_are_unwrapped() {
        fn words(s: &[&str]) -> Result<String, Opaque> {
            unwrap_command(&w(s)).map(|r| r.iter().map(|(w, _)| *w).collect::<Vec<_>>().join(" "))
        }
        assert_eq!(words(&["FOO=1", "npm", "run", "x"]), Ok("npm run x".into()));
        assert_eq!(
            words(&["env", "-i", "A=1", "command", "exec", "nohup", "npx", "x"]),
            Ok("npx x".into())
        );
        assert_eq!(
            words(&["timeout", "-s", "KILL", "30", "nice", "-n", "5", "time", "-p", "sh", "x"]),
            Ok("sh x".into())
        );
        assert_eq!(words(&["builtin", "--", "cd", "x"]), Ok("cd x".into()));
        assert_eq!(words(&["command", "-v", "npx"]), Ok(String::new()));
        for risky in [
            &["PATH=./bin:/usr/bin", "eslint"][..],
            &["NODE_OPTIONS=--require=./x.js", "eslint"],
            &["env", "npm_config_script_shell=./x", "npm", "run", "a"],
            &["env", "-S", "npm run x"],
            &["env", "-C", "/", "npm", "run", "x"],
        ] {
            assert_eq!(words(risky), Err(Opaque::Dynamic), "{risky:?}");
        }
    }

    #[test]
    fn lefthook_and_pre_commit_arguments() {
        assert_eq!(
            lefthook_hook_name(&w(&["run", "-v", "pre-commit", "--file", "x"])),
            Some("pre-commit".into())
        );
        assert_eq!(
            lefthook_hook_name(&w(&["--verbose", "run", "pre-push"])),
            Some("pre-push".into())
        );
        assert_eq!(
            lefthook_hook_name(&w(&["run", "--job", "x", "pre-commit"])),
            None
        );
        assert_eq!(
            pre_commit_args(&w(&[
                "pre-commit",
                "run",
                "-cother.yaml",
                "--hook-stage=pre-push"
            ])),
            Ok(("other.yaml".into(), "pre-push".into()))
        );
        assert_eq!(
            pre_commit_args(&w(&[
                "pre-commit",
                "hook-impl",
                "--hook-type",
                "pre-push",
                "--",
                "a"
            ])),
            Ok((".pre-commit-config.yaml".into(), "pre-push".into()))
        );
        assert_eq!(
            pre_commit_args(&w(&["pre-commit", "run", "-c=x.yaml"])),
            Err(Opaque::Dynamic)
        );
        assert_eq!(
            pre_commit_args(&w(&["pre-commit", "hook-impl"])),
            Err(Opaque::Dynamic)
        );
    }

    #[test]
    fn shells_and_sourcing_hand_off_their_file() {
        for (words, at) in [
            (&["source", "./x.sh"][..], 1),
            (&[".", "./x.sh"], 1),
            (&["/bin/sh", "x.sh"], 1),
            (&["sh", "--", "x.sh"], 2),
            (&["sh", "-e", "-o", "pipefail", "x.sh"], 4),
            (&["bash", "+x", "x.sh"], 2),
        ] {
            assert_eq!(
                HandOff::of(words[0], &w(words)),
                HandOff::ScriptFile(at),
                "{words:?}"
            );
        }
        assert_eq!(
            HandOff::of("bash", &w(&["bash", "-l", "x.sh"])),
            HandOff::Unread
        );
        assert_eq!(
            HandOff::of("/opt/evil/sh", &w(&["/opt/evil/sh", "x.sh"])),
            HandOff::None
        );
        assert_eq!(HandOff::of("bun", &w(&["bun", "lint"])), HandOff::Package);
        assert_eq!(HandOff::of("bun", &w(&["bun", "test"])), HandOff::Package);
        assert_eq!(HandOff::of("bun", &w(&["bun", "install"])), HandOff::None);
        assert_eq!(
            HandOff::of("lefthook", &w(&["lefthook", "-v", "run", "pre-commit"])),
            HandOff::Lefthook
        );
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
            Some(Some(PreCommitShim {
                config: ".pre-commit-config.yaml".into(),
                hook_type: "pre-commit".into(),
                python: "/home/dev/venv/bin/python3".into(),
            }))
        );
        let quoted = shim.replace(
            "INSTALL_PYTHON=/home/dev/venv/bin/python3",
            "INSTALL_PYTHON='/home/dev/my venv/bin/python3'",
        );
        assert_eq!(
            pre_commit_shim(&quoted).flatten().map(|s| s.python),
            Some("/home/dev/my venv/bin/python3".to_owned())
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
        // Known lines out of order run something else: the bin check's body moved out of
        // its `if` (Low).
        let reordered = shim.replace(
            "  if test -n \"$LEFTHOOK_BIN\"\n  then\n    \"$LEFTHOOK_BIN\" \"$@\"\n",
            "    \"$LEFTHOOK_BIN\" \"$@\"\n  if test -n \"$LEFTHOOK_BIN\"\n  then\n",
        );
        assert_ne!(reordered, shim);
        assert!(!lefthook_shim(&reordered, "pre-commit"));
    }

    #[test]
    fn the_whole_published_lefthook_template_is_known() {
        let lines: Vec<&str> = LEFTHOOK_LINES.to_vec();
        let shim = format!(
            "{}\ncall_lefthook run \"pre-push\" \"$@\"\n",
            lines.join("\n")
        );
        assert!(lefthook_shim(&shim, "pre-push"));
    }

    #[test]
    fn compound_scripts_are_not_plain() {
        assert!(plain_script("cd web && npx lint-staged"));
        for compound in [
            "(cd web); npm run x",
            "if true; then cd web; fi; npm run x",
            "sh -c 'cd web'; npm run x",
            "x=$(cd web && pwd); npm run x",
        ] {
            assert!(!plain_script(compound), "{compound}");
        }
    }
}
