//! Server-signed explicit command map format, per-form validator, deterministic arity/kind
//! matcher, and secret-safe [`CommandShape`] shadow-log redaction.
//!
//! # Security invariants
//! - Production builds ship **zero** command-map lowering data and **zero** test/dev signing keys.
//! - [`CommandMap::empty`] fails closed: every shell command scores `85` (`shell.run`), while
//!   raise-only rules still escalate to `90`/`95`/`97`/`101`.
//! - Per-form validation drops unknown or unsafe forms individually (recording a [`DroppedForm`])
//!   rather than failing an entire signed map on an older Desktop release.
//! - Envelope verification uses [`crate::signed_envelope::verify_signed_envelope`] with strict
//!   Ed25519 verification (`verify_strict`), domain separation (`tamma.command-map.v1`),
//!   `kind = "command-map"`, strict `key_id`/`issued_at`, and monotonic rollback protection.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::matrix::{ActionMatrix, ActionVerb, ActionWhere};
use crate::signed_envelope::{
    verify_signed_envelope, EnvelopeError, EnvelopePolicy, TrustedKey, VerifiedEnvelope,
};

/// Domain separation string signed into every command-map Ed25519 envelope.
pub const COMMAND_MAP_DOMAIN: &str = "tamma.command-map.v1";

/// Envelope `kind` field required for command-map payloads.
pub const COMMAND_MAP_KIND: &str = "command-map";

/// Current command-map payload schema major version.
pub const COMMAND_MAP_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted size (in bytes) of the signed command-map envelope and decoded JSON payload.
pub const MAX_COMMAND_MAP_BYTES: usize = 512 * 1024;
/// The program a shape names for a program run by a path the rules cannot read (`./x.sh`,
/// `bin/tool`, `/tmp/ls`, a shell running a script file whose body was not read).
pub const UNTRUSTED_PATH: &str = "<untrusted_path>";

/// Maximum number of forms accepted in a single command map.
pub const MAX_COMMAND_MAP_FORMS: usize = 1_000;

/// Maximum length of an option name accepted by [`CommandShape`] shadow redaction
/// (`^--?[A-Za-z0-9][A-Za-z0-9-]{0,39}$`).
const MAX_SHAPE_OPTION_BODY_LEN: usize = 40;

/// Pinned production Ed25519 verifying keys (`CURRENT` + optional `NEXT` for key rotation).
///
/// Intentionally empty until the control-plane KMS mints the production command-map signing key;
/// Desktop fails closed (`CommandMap::empty()`) until a verified production-signed map arrives.
/// Test/fixture keys are strictly gated to `#[cfg(any(test, feature = "test-fixtures"))]` and
/// must NEVER appear here.
pub const PROD_COMMAND_MAP_KEYS: &[TrustedKey] = &[];

/// The reviewed built-in command map (see [`CommandMap::builtin`]).
pub const BUILTIN_COMMAND_MAP_TOML: &str = include_str!("command-map-v1.toml");

/// Errors that reject an entire command-map envelope or top-level payload.
///
/// Per-form schema or safety problems do NOT return an error here; they drop only the offending
/// form into [`CommandMap::dropped_forms`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CommandMapError {
    #[error(transparent)]
    Envelope(#[from] EnvelopeError),
    #[error("malformed command-map JSON payload: {0}")]
    MalformedPayload(String),
    #[error("unsupported command-map payload schema_version {got} (expected {COMMAND_MAP_SCHEMA_VERSION})")]
    UnsupportedPayloadSchema { got: u32 },
    #[error("command-map form count {actual} exceeds limit {MAX_COMMAND_MAP_FORMS}")]
    TooManyForms { actual: usize },
}

/// Option arity in an explicit command form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionArity {
    /// Takes no argument (`--stat`, `--oneline`, `-l`).
    Flag,
    /// Requires a value attached in the same token (`--format=<fmt>`, `-u<mode>`);
    /// never consumes the next argv token.
    AttachedOnly,
    /// Accepts either bare flag (`--stat`, `--pretty`, `--color`) or attached value
    /// (`--stat=80`, `--pretty=oneline`, `--color=always`); never consumes the next argv token.
    OptionalAttached,
    /// Takes a value in the next token or attached (`-n 5`, `-n5`, `--author foo`, `--author=foo`).
    SeparateOrAttached,
    /// Takes a value in the next token only (`test -n x`): `-nt` is never `-n` with `t`.
    SeparateOnly,
}

/// Policy for `--` end-of-options marker in a form.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoubleDashPolicy {
    Forbidden,
    #[default]
    Optional,
    Required,
}

/// Repetition count for one positional slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PositionalRepeat {
    Exact { count: u16 },
    Optional,
    ZeroOrMore,
    OneOrMore,
}

/// Typed argument validation kind for options and positionals.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArgKind {
    /// Resolves inside `run_root` (no `..`/symlink escape), not sensitive, not `.git` metadata.
    PathInProject,
    /// `PathInProject` or the run repository's own `.git/config` (for `git config -f`).
    GitConfigFileInProject,
    /// `PathInProject` + cannot target repo root or `.git` metadata (`.`, `./`, `.git`, `run_root`).
    PathInProjectNotRepoRoot,
    /// `PathInProject` + lexical H28 check rejecting any `..` climb above the git repo top-level.
    GitPathInRepo,
    /// `GitPathInRepo` + exists on disk + not an ambiguous hex SHA, `HEAD`-like rev, or git ref.
    ExistingWorktreePath,
    /// Non-negative ASCII integer (`0..`, up to 12 digits).
    Int,
    /// Strictly positive ASCII integer (`1..`).
    PositiveInt,
    /// Strictly bounded non-negative ASCII decimal (`^[0-9]{1,8}(\.[0-9]{1,8})?$`), e.g. `read -t`.
    NonNegDecimal,
    /// A `date` output format: `+` and then text. Any other `date` operand sets the clock.
    DateFormat,
    /// Exact literal token equality.
    Literal { value: String },
    /// Exact literal match against a small allowlisted set.
    LiteralOneOf { values: Vec<String> },
    /// Strictly `HEAD`, `@`, `HEAD~N`, `HEAD^...` (no `:`, `..`, `/`, `^{...}`).
    RevHeadRelative,
    /// `HEAD`, or one of the run's own commits as a full id (`MatchContext::run_commits`).
    RunCommit,
    /// Non-empty git rev/range without `:`, leading `-`, or lexical climb above repo top.
    RevNoColon,
    /// Safe local git branch name (`[A-Za-z0-9._/-]+`, no `..`, no leading `-`, not `HEAD`).
    BranchName,
    /// What `git switch` or `git checkout --detach` moves `HEAD` to: `-` (where it was before),
    /// or a branch name or commit id ([`ArgKind::BranchName`], with no part that starts with
    /// `.`, so never `.`). Judged by spelling alone: neither command reads the word as a path.
    CheckoutTarget,
    /// Configured git remote with safe effective URL (after repo/global/system/env `insteadOf`)
    /// and no shadowing local file/dir in cwd.
    RemoteName,
    /// `"stash"`, ASCII digits, or `stash@{<digits>}`.
    StashRef,
    /// Safe read-only git config key (`user.name`, `user.email`, safe `core.*`, `branch.*`, etc.).
    SafeGitConfigKey,
    /// Non-empty plain search pattern (never treated as a filesystem path).
    SafePattern,
    /// Non-empty plain text value (never treated as a filesystem path).
    NonEmptyText,
    /// Plain text a program only prints, the empty string included (`printf '%s\n' '' x`,
    /// `echo ''`); never treated as a filesystem path.
    Text,
    /// A `sed` script with no command that writes or reads a file or runs a command
    /// (`w`, `W`, `r`, `R`, `e`, and the `w`/`e` flags of `s`). See [`sed_script_is_safe`].
    SedScript,
    /// An `awk` program with no `system()`, `getline`, pipe or output redirection. See
    /// [`awk_program_is_safe`].
    AwkProgram,
    /// A `var=val` variable assignment for `awk -v`: a safe user variable name (never an awk
    /// built-in special variable or keyword) and a value with no control chars/expansions and,
    /// when path-like, inside the project and non-sensitive.
    AwkVarAssign,
    /// A `jq` or `yq` filter that reads only its input: no environment (`env`, `$ENV`,
    /// `strenv`, `envsubst`), no other file (`import`, `include`, `load`, `input_filename`).
    /// See [`jq_filter_is_safe`].
    JqFilter,
    /// A plain name with no `/` (a program or file-name template), never `.` or `..`.
    BareName,
    /// A registry package (`left-pad`, `@scope/name`, `wrangler@4`), never a URL, git, file,
    /// alias or folder spec. See [`npm_package_spec_ok`].
    NpmPackageSpec,
    /// `-` (standard input or output), `/dev/null`, or a `PathInProject`.
    PathOrStdio,
    /// `PathOrStdio` for AWK file operands: rejects POSIX AWK `name=value` variable assignment
    /// operands (requiring `./foo=bar` if a filename literally contains `=`).
    AwkFileOperand,
    /// Exactly the empty string (the BSD `sed -i ''` backup suffix).
    EmptyText,
    /// `REV:PATH` for `git show`: a head-relative or plain revision and a `GitPathInRepo`.
    RevColonPath,
    /// An `http://` URL on a loopback address (127.0.0.0/8, `::1`, `localhost`) whose port a
    /// process started by this run listens on.
    LoopbackUrlRunPort,
    /// Any canonical `http://` URL on a loopback address (127.x.x.x, `[::1]`, `localhost`) with
    /// no userinfo and no curl globbing; gated by `local.service` via `when`.
    LoopbackHttpUrl,
    /// An `http(s)://` URL on a public host name: no user info, and not a loopback, private,
    /// link-local or single-label host. See [`public_http_url`].
    PublicHttpUrl,
    /// Request data given inline (never `@file`, which would read a file).
    InlineData,
    /// `curl -w` / `--write-out` inline format string: never `@file` and never curl 8.3+
    /// `%output{filename}` which writes arbitrary files at read tier.
    CurlWriteOut,
    /// `curl --data-urlencode` inline payload: never `@file`, `name@file`, or `<file`.
    CurlUrlencodeData,
    /// A shell variable name a script may set without changing how later commands resolve:
    /// never `PATH`, `IFS`, `CDPATH`, `HOME`, `TMPDIR` or another name a program reads (see
    /// `normalize::assignment_is_local`).
    LocalVarName,
    /// `NAME=VALUE` with a name only the run's own code reads (see `env_name_is_inert`): what
    /// `export` may set without changing what a later program runs or reaches.
    InertEnvAssignment,
    /// A `test` operand that is never one of its operators: anything not starting with `-`
    /// (`test -n -ot f` would compare files).
    TestOperand,
    /// Strictly `<owner>/<repo>` for GitHub CLI (`gh -R`): exactly one `/`, no host prefix
    /// (`host/owner/repo`), no URL scheme, no `:` or `@`.
    GithubOwnerRepo,
    /// Strictly a positive issue/PR number or a plain branch name (no URL scheme, no `:` or
    /// `//`) for `gh pr view/checks/diff`.
    GithubPrRef,
}

/// Structural precondition guard evaluated when a form matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormGuard {
    /// Git repository discovered at `cwd` must match `run_root`'s repository.
    RequiresSameRepo,
    /// `.git/index` must scan clean (no tracked sensitive file; fail-closed on parse error/budget).
    RequiresCleanIndex,
    /// Bounded symlink walk on directory positionals (rejects if any symlink escapes `run_root`).
    RejectRecursiveSymlinkEscape,
    /// Bounded recursive sensitive-file walk on directory positionals (or `.` if omitted).
    RejectRecursiveSecretWalk,
    /// Narrower `rg` recursive secret walk: exempts dot-named secret files ONLY when hidden/no-ignore
    /// flags, `RIPGREP_CONFIG_PATH`, and `.rgignore`/`.ignore` are all absent.
    RejectRecursiveSecretWalkRgDotfiles,
    /// Form is valid only on the right-hand side of a pipeline (`| ...`) with no redirections.
    PipeRhsOnly,
    /// The command starts inside the run folder or its scratch folder. For programs that run
    /// code or tooling against the folder they start in (`node -e`, `python3 -`, `npm test`).
    RequiresCwdInRun,
    /// Git in the run's repository starts no program for this read: the caller found no
    /// external diff or text conversion program in its settings (or the command turns them off
    /// with `--no-ext-diff --no-textconv`), and no clean filter or fsmonitor hook.
    RequiresNoDiffProgram,
    /// The run folder is a linked worktree (its git dir differs from the common dir), so moving
    /// its HEAD never moves the person's own checkout.
    RequiresLinkedWorktree,
    /// The verified OS sandbox lets a signal reach only processes inside the same sandbox, so
    /// a `kill` can only stop what this command itself started ([`signals_confined`]).
    ///
    /// [`signals_confined`]: crate::matrix::matcher::signals_confined
    RequiresSignalConfined,
    /// The caller read every git setting the repository sees and none holds a credential
    /// ([`MatchContext::with_git_config_clean`]): `git config --list` may print them.
    ///
    /// [`MatchContext::with_git_config_clean`]: crate::matrix::MatchContext::with_git_config_clean
    RequiresGitConfigClean,
}

/// One option specification inside a [`CommandFormSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionDefSpec {
    pub names: Vec<String>,
    pub arity: OptionArity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_kind: Option<ArgKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adds_guards: Vec<FormGuard>,
    /// When `true` on a single-letter `SeparateOrAttached` option (e.g. `-n`), it may appear at
    /// the tail of a short-flag cluster (`-ln5` or `-ln 5`). Default `false`.
    #[serde(default)]
    pub cluster_tail: bool,
}

/// One positional slot inside [`PositionalsSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionalSlotSpec {
    pub kind: ArgKind,
    pub repeat: PositionalRepeat,
}

/// Positional specification for a form, split across `--` or unified via `any`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionalsSpec {
    #[serde(default)]
    pub pre_dd: Vec<PositionalSlotSpec>,
    #[serde(default)]
    pub post_dd: Vec<PositionalSlotSpec>,
    /// Shorthand when pre-`--` and post-`--` positionals share one combined sequence.
    #[serde(default)]
    pub any: Vec<PositionalSlotSpec>,
}

/// Example commands an entry must and must not match. Checked when the map loads (a failing
/// example drops the entry, failing closed) and, against the real matcher, in CI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormExamples {
    #[serde(default, rename = "match")]
    pub matches: Vec<String>,
    #[serde(default)]
    pub not_match: Vec<String>,
}

impl FormExamples {
    pub fn is_empty(&self) -> bool {
        self.matches.is_empty() && self.not_match.is_empty()
    }
}

/// Canonical JSON definition of one explicit allowed command form.
///
/// The program (`command`) is the app; the subcommand with its options is what the app does:
/// `verb[i]` at `where[i]`, which must equal the named action's own `verb` and `where`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandFormSpec {
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub subcommand: Vec<String>,
    pub action_id: String,
    /// What the entry does; must equal the action's `verb` (checked at load).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verb: Vec<ActionVerb>,
    /// Where each verb lands; must equal the action's `where` (checked at load).
    #[serde(default, rename = "where", skip_serializing_if = "Vec::is_empty")]
    pub where_: Vec<ActionWhere>,
    #[serde(default, skip_serializing_if = "FormExamples::is_empty")]
    pub examples: FormExamples,
    /// Optional per-form floor level (`1..=84`); may ONLY raise above the matrix action's level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_level: Option<u8>,
    #[serde(default)]
    pub allow_short_clusters: bool,
    /// When one of the form's guards fails, the form steps aside: the segment is rejected as if
    /// this form did not exist, so another form's rejection (and whatever reads the segment
    /// after the map) decides it. For a form added over a shape the map left unplaced.
    #[serde(default)]
    pub guards_step_aside: bool,
    /// Allows short numeric flags like `-5`, `-20` (and, when `allow_short_clusters` is true,
    /// allowed short `Flag` letters followed by digits such as `git reflog -s5`).
    #[serde(default)]
    pub short_numeric_flag: bool,
    /// perl's `-0[octal]`: the listed `-0` flag takes the octal digits right after it (`-0`,
    /// `-0777`, `-0pi`, `-00pi`) as its own value. No other digits pass (`-pi123` is rejected:
    /// after `-i` they are a backup suffix).
    #[serde(default)]
    pub octal_zero_flag: bool,
    /// Whether options may appear after positional arguments (default `true`, matching GNU/git/find).
    #[serde(default = "default_true")]
    pub options_after_positionals: bool,
    #[serde(default)]
    pub required_any_option: Vec<String>,
    #[serde(default)]
    pub required_all_options: Vec<String>,
    #[serde(default)]
    pub options: Vec<OptionDefSpec>,
    #[serde(default)]
    pub double_dash: DoubleDashPolicy,
    #[serde(default)]
    pub positionals: PositionalsSpec,
    #[serde(default)]
    pub guards: Vec<FormGuard>,
}

fn default_true() -> bool {
    true
}

/// Canonical JSON payload signed inside a command-map envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandMapSpec {
    pub schema_version: u32,
    /// Separable S1 flag: when `true`, allows a trailing `git commit` / verified `git push` run
    /// after `git add` / `git commit` without tripping the S1 write-then-read floor.
    /// Defaults to `false` (off until the git commit/push workflow decision lands).
    #[serde(default)]
    pub allow_s1_git_commit_push_chain: bool,
    /// Programs every use of which a form must name: one no form matches is ACTION.MISSING,
    /// as a program the map does not list, never a rejection of a form (`map.*`, 85). For a
    /// program that can also change things outside this computer (`wrangler deploy`,
    /// `xcodebuild archive`, `rails s -e production`), whose forms list only its local uses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exact_programs: Vec<String>,
    /// [`OutputFlagsSpec`]: per program, the flags before its subcommand that change only what
    /// it prints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_flags: Vec<OutputFlagsSpec>,
    /// [`LauncherSpec`]: the package managers' launchers, and when each may fetch a package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launchers: Vec<LauncherSpec>,
    /// The endings a launcher's program file may have on Windows (`npx.cmd`, `bunx.exe`),
    /// matched in any case: the launcher is the same program.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launcher_suffixes: Vec<String>,
    /// Folders dependencies are installed into (`node_modules`, `vendor/bundle`), matched as
    /// whole path segments anywhere in a path, in any case: a script in one is never read by
    /// its body.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_folders: Vec<String>,
    /// The folders, at a project's top, a package manager puts its dependencies' programs in
    /// (`node_modules/.bin`, `.venv/bin`), and the files that declare them. A program there is
    /// read as the program it is named for only when the project declares it
    /// ([`super::dep_bin`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependency_bins: Vec<DependencyBinSpec>,
    /// Environment names a project's own code reads for where it keeps its data or listens
    /// (`DATA_FILE`), and what their value must be. Set in front of a local run (`DATA_FILE=x
    /// npm start`), they leave it the local run it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_env: Vec<AppEnvSpec>,
    /// Programs run by a path that are the project's own wrapper of a listed tool, read by
    /// their own forms (`./gradlew`), never as a program file the rules cannot read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_wrappers: Vec<String>,
    #[serde(default)]
    pub forms: Vec<CommandFormSpec>,
}

/// The flags a build or package tool takes before its subcommand that change only what it
/// prints (`cargo -q test`, `npm --silent test`, `pnpm -s exec vitest run`). None of them
/// chooses what runs, where, or against which host (`docker -H`, `docker --context`, `pnpm
/// --dir` and `go -C` are never listed, and stay as written).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputFlagsSpec {
    pub program: String,
    /// Flags with no value.
    #[serde(default)]
    pub plain: Vec<String>,
    /// Flags with a value, one of a fixed list (`--color never` or `--color=never`).
    #[serde(default)]
    pub valued: Vec<ValuedFlagSpec>,
}

/// A flag and the values it may take ([`OutputFlagsSpec::valued`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValuedFlagSpec {
    pub name: String,
    pub values: Vec<String>,
}

/// The files that declare the programs of a [`DependencyBinSpec`] folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclaredBy {
    /// `package.json` names the package, a lockfile (`package-lock.json`, `pnpm-lock.yaml`,
    /// `yarn.lock`, `bun.lock`) holds it, and its installed `package.json` lists the program.
    Npm,
    /// `pyproject.toml` or a `requirements*.txt` names the package whose `RECORD` lists the
    /// program, and a lockfile (`uv.lock`, `poetry.lock`, `pdm.lock`), when the project has
    /// one, holds it.
    Python,
    /// `composer.json` names the package, `composer.lock` holds it, and its installed
    /// `composer.json` lists the program.
    Composer,
}

/// What the value of an [`AppEnvSpec`] name must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppEnvValue {
    /// A path an edit in the run could write: in the run folder or its temporary folder.
    PathInRun,
    /// This computer's loopback address, by name or number.
    LoopbackHost,
}

/// Environment names only a project's own code reads ([`CommandMapSpec::app_env`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppEnvSpec {
    pub names: Vec<String>,
    pub value: AppEnvValue,
}

/// A folder of dependencies' programs at a project's top ([`CommandMapSpec::dependency_bins`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyBinSpec {
    /// The folder, from the project's top, in `/` form (`node_modules/.bin`).
    pub folder: String,
    pub declared_by: DeclaredBy,
}

/// When a launcher may fetch a package from a registry and run it ([`LauncherSpec::fetch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherFetch {
    /// Never: it runs the project's own binary, or `PATH`'s (`pnpm exec`).
    Never,
    /// Unless one of its [`LauncherSpec::offline_flags`] is given (`npx --no`).
    UnlessOffline,
    /// Always may (`pnpm dlx`, `bunx`).
    Always,
}

/// A package manager's launcher: the program it runs comes after it and its own flags (`npx
/// --no vitest run`, `pnpm -s exec vitest run`). The matcher reads that program in its place
/// only when the launcher cannot fetch it; the router looks through every launcher to the
/// program it runs ([`CommandMap::launched`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LauncherSpec {
    pub program: String,
    /// The word after the program (and its [`OutputFlagsSpec`] flags) that makes it a launcher
    /// (`exec` of `pnpm exec`); none for a program that is only one (`npx`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subcommand: Option<String>,
    pub fetch: LauncherFetch,
    /// Its own flags that change nothing about what runs (`-q`, `--silent`).
    #[serde(default)]
    pub flags: Vec<String>,
    /// Flags that keep it from fetching anything (`--no`, `--offline`).
    #[serde(default)]
    pub offline_flags: Vec<String>,
    /// Flags that let it fetch without asking (`-y`, `--yes`).
    #[serde(default)]
    pub fetch_flags: Vec<String>,
    /// Whether an offline flag counts only with `--` ending the launcher's options (`npm exec
    /// --offline -- CMD`).
    #[serde(default)]
    pub offline_needs_double_dash: bool,
}

/// What the launcher at a word runs ([`CommandMap::launched`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launched {
    /// The word is not a launcher of the map's.
    NotLauncher,
    /// A launcher with a flag the map does not list (`npx -p pkg`, `npm exec -c`): what it
    /// runs cannot be told.
    Hidden,
    /// The program it runs starts at word `at` (which may be past the end), and whether the
    /// launcher may fetch it from a registry first.
    Runs { at: usize, fetches: bool },
}

/// Raw top-level payload used during per-form validation so a single unrecognized/unsafe form
/// (e.g., a newer map on an older Desktop) is dropped without rejecting the entire map.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommandMapPayload {
    schema_version: u32,
    #[serde(default)]
    allow_s1_git_commit_push_chain: bool,
    #[serde(default)]
    exact_programs: Vec<String>,
    #[serde(default)]
    output_flags: Vec<OutputFlagsSpec>,
    #[serde(default)]
    launchers: Vec<LauncherSpec>,
    #[serde(default)]
    launcher_suffixes: Vec<String>,
    #[serde(default)]
    dependency_folders: Vec<String>,
    #[serde(default)]
    dependency_bins: Vec<DependencyBinSpec>,
    #[serde(default)]
    app_env: Vec<AppEnvSpec>,
    #[serde(default)]
    project_wrappers: Vec<String>,
    #[serde(default)]
    forms: Vec<serde_json::Value>,
}

/// Diagnostic recorded when a single form in a signed map is dropped during validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedForm {
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone)]
struct CompiledOption {
    canonical_name: String,
    arity: OptionArity,
    value_kind: Option<ArgKind>,
    adds_guards: Vec<FormGuard>,
    cluster_tail: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct CompiledForm {
    pub id: String,
    pub command: String,
    pub subcommand: Vec<String>,
    pub action_id: String,
    pub read_only: bool,
    pub min_level: Option<u8>,
    pub allow_short_clusters: bool,
    pub guards_step_aside: bool,
    pub short_numeric_flag: bool,
    pub octal_zero_flag: bool,
    pub options_after_positionals: bool,
    pub required_any_option: Vec<String>,
    pub required_all_options: Vec<String>,
    /// Long options (`--foo`) and single-dash multi-char options (`-name`, `-maxdepth`).
    long_options: HashMap<String, CompiledOption>,
    /// Single-character short options (`-x` indexed by `'x'`).
    short_options: HashMap<char, CompiledOption>,
    pub double_dash: DoubleDashPolicy,
    pub positionals: PositionalsSpec,
    pub guards: Vec<FormGuard>,
}

/// Precompiled, immutable command map handed into shell classification.
#[derive(Debug, Clone)]
pub struct CommandMap {
    forms_by_command: HashMap<String, Vec<CompiledForm>>,
    form_count: usize,
    version: u64,
    schema_version: u32,
    key_id: Option<String>,
    issued_at: Option<String>,
    allow_s1_git_commit_push_chain: bool,
    /// [`CommandMapSpec::exact_programs`].
    exact_programs: HashSet<String>,
    /// [`CommandMapSpec::output_flags`].
    output_flags: Vec<OutputFlagsSpec>,
    /// [`CommandMapSpec::launchers`].
    launchers: Vec<LauncherSpec>,
    /// [`CommandMapSpec::launcher_suffixes`], in lower case.
    launcher_suffixes: Vec<String>,
    /// [`CommandMapSpec::dependency_folders`], each split into its lower-case segments.
    dependency_folders: Vec<Vec<String>>,
    /// [`CommandMapSpec::dependency_bins`].
    dependency_bins: Vec<DependencyBinSpec>,
    /// [`CommandMapSpec::app_env`].
    app_env: Vec<AppEnvSpec>,
    /// [`CommandMapSpec::project_wrappers`].
    project_wrappers: Vec<String>,
    dropped_forms: Vec<DroppedForm>,
}

/// Verified command map + envelope metadata returned by [`CommandMap::from_signed_envelope`].
#[derive(Debug, Clone)]
pub struct VerifiedCommandMap {
    pub map: CommandMap,
    pub envelope: VerifiedEnvelope,
}

/// Abstract rejection/outcome reason for a shell segment against the [`CommandMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapRejectionReason {
    Matched,
    MapEmpty,
    GrammarRejected,
    UnmappedCommand,
    UnmappedSubcommand,
    UnlistedOption,
    ArityMismatch,
    MissingRequiredOption,
    DoubleDashDisallowed,
    PositionalCountMismatch,
    PositionalKindFailed,
    GuardFailed,
    /// A guard of a `guards_step_aside` form failed: ranked below every other rejection.
    GuardSteppedAside,
    WhenFactFailed,
    S1WriteThenRead,
    /// The write-then-read floor stands only because the sandbox is not verified: every earlier
    /// change was the confirmed check with its redirects in the run, which inside the verified
    /// sandbox would not floor (docs/spec/SHELL-WRITE-THEN-READ.md).
    S1SandboxUnverified,
    StructuralDisqualifier,
    Raised,
}

/// A part's reason when its form matched but a `when` fact of its action did not hold: the
/// rules could not settle what the call does, so it asks the person (never the model, and
/// never a refusal as out of a step's bounds).
pub const WHEN_FACT_FAILED: &str = "map.when_fact_failed";

impl MapRejectionReason {
    /// The snake_case name this reason serializes to.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::MapEmpty => "map_empty",
            Self::GrammarRejected => "grammar_rejected",
            Self::UnmappedCommand => "unmapped_command",
            Self::UnmappedSubcommand => "unmapped_subcommand",
            Self::UnlistedOption => "unlisted_option",
            Self::ArityMismatch => "arity_mismatch",
            Self::MissingRequiredOption => "missing_required_option",
            Self::DoubleDashDisallowed => "double_dash_disallowed",
            Self::PositionalCountMismatch => "positional_count_mismatch",
            Self::PositionalKindFailed => "positional_kind_failed",
            Self::GuardFailed => "guard_failed",
            Self::GuardSteppedAside => "guard_stepped_aside",
            Self::WhenFactFailed => "when_fact_failed",
            Self::S1WriteThenRead => "s1_write_then_read",
            Self::S1SandboxUnverified => "s1_sandbox_unverified",
            Self::StructuralDisqualifier => "structural_disqualifier",
            Self::Raised => "raised",
        }
    }
}

/// Secret-safe abstract command shape recorded locally in shadow mode (and reusable by the
/// server-side test-loop suggestion pipeline if explicit opt-in upload is ever approved).
///
/// Contains **zero** cwd, **zero** project path, **zero** argument values, **zero** file paths,
/// **zero** env values, and **zero** URLs. Every option name matches
/// `^--?[A-Za-z0-9][A-Za-z0-9-]{0,39}$` (with single-dash multi-char tokens redacted to `<other>`
/// unless pure digits), else `<other>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandShape {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subcommand: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    pub positional_count: u16,
    #[serde(default)]
    pub arg_kinds: Vec<String>,
    pub rejection_reason: MapRejectionReason,
    pub action_id: String,
    pub level: u8,
}

/// Result of matching a single normalized segment against a [`CommandMap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FormMatchSuccess {
    pub form_id: String,
    pub action_id: String,
    pub min_level: Option<u8>,
}

/// Result of attempting to match a segment against the [`CommandMap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SegmentMapOutcome {
    Matched(FormMatchSuccess),
    Rejected(MapRejectionReason),
}

/// Host callbacks used by the generic matcher to validate typed arguments and form guards
/// without coupling [`CommandMap`] directly to filesystem or git internals.
pub(crate) trait FormValidationHost {
    fn validate_arg(&self, kind: &ArgKind, value: &str, read_only: bool) -> bool;
    fn check_guard(
        &self,
        guard: FormGuard,
        argv: &[String],
        positionals: &[&str],
        read_only: bool,
    ) -> bool;
    /// `read_only` is the form's: its operands were already checked against the folders the
    /// run may read.
    fn check_action_when(&self, action_id: &str, read_only: bool) -> bool;
}

/// Known subcommand-oriented CLIs whose first literal token may be recorded in [`CommandShape`]
/// when it matches `^[a-z0-9-]+$`.
const KNOWN_SUBCOMMAND_CLIS: &[&str] = &[
    "git",
    "cargo",
    "npm",
    "pnpm",
    "yarn",
    "gh",
    "docker",
    "podman",
    "kubectl",
    "terraform",
    "helm",
    "brew",
    "xcrun",
    "swift",
    "dotnet",
    "go",
    "pip",
    "pip3",
    "uv",
    "poetry",
];

fn is_valid_form_id(s: &str) -> bool {
    (1..=80).contains(&s.len())
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

fn is_valid_command_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.contains('/')
        && !s.contains('\\')
        && !s.contains('*')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b':'))
}

fn is_valid_subcommand_token(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn is_valid_option_spec_name(s: &str) -> bool {
    if let Some(body) = s.strip_prefix("--") {
        (1..=40).contains(&body.len())
            && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    } else if let Some(body) = s.strip_prefix('-') {
        if body.len() == 1 {
            let b = body.as_bytes()[0];
            b.is_ascii_alphanumeric() || b == b'.'
        } else {
            // Single-dash multi-char options such as `find`'s `-name`, `-maxdepth`, `-print0`.
            (2..=32).contains(&body.len())
                && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }
    } else {
        false
    }
}

/// Validates an option name against `^--?[A-Za-z0-9][A-Za-z0-9-]{0,39}$`.
pub fn is_safe_shape_option_name(s: &str) -> bool {
    let body = if let Some(b) = s.strip_prefix("--") {
        b
    } else if let Some(b) = s.strip_prefix('-') {
        b
    } else {
        return false;
    };
    let bytes = body.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SHAPE_OPTION_BODY_LEN {
        return false;
    }
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

/// Whether a name word (program, subcommand, long option) may be shown in a shape: never one
/// holding a credential, nor a long hex string (a key, a hash: a value, not a name).
fn shape_name_shown(word: &str) -> bool {
    let hex = word.len() >= 16 && word.bytes().all(|b| b.is_ascii_hexdigit());
    !hex && !tamma_core::redact::contains_known_token(word)
}

/// Redacts one raw option token for [`CommandShape`].
///
/// - Strips any `=...` value before checking `--name`.
/// - For single-dash tokens (`-x`), keeps exact single-char `-x` or pure numeric `-123`; any
///   longer single-dash token (`-pSuperSecret`, `-lahtr`) becomes `"<other>"` so attached values
///   can never leak secrets.
/// - Any option failing `^--?[A-Za-z0-9][A-Za-z0-9-]{0,39}$`, or whose name holds a credential
///   or is a long hex string, becomes `"<other>"`.
pub fn redact_option_for_shape(raw: &str) -> String {
    if raw.starts_with("--") {
        let name = raw.split_once('=').map_or(raw, |(k, _)| k);
        if is_safe_shape_option_name(name) && shape_name_shown(name) {
            name.to_owned()
        } else {
            "<other>".to_owned()
        }
    } else if let Some(body) = raw.strip_prefix('-') {
        if (body.len() == 1 && body.as_bytes()[0].is_ascii_alphanumeric())
            || (!body.is_empty() && body.len() <= 6 && body.bytes().all(|b| b.is_ascii_digit()))
        {
            raw.to_owned()
        } else {
            "<other>".to_owned()
        }
    } else {
        "<other>".to_owned()
    }
}

/// Builds a secret-safe [`CommandShape`] from a parsed segment's argv (or grammar-rejected state).
pub fn build_command_shape(
    argv: &[String],
    raw_argv0_full: &str,
    grammar_rejected: bool,
    untrusted_path: bool,
    rejection_reason: MapRejectionReason,
    action_id: &str,
    level: u8,
) -> CommandShape {
    if grammar_rejected {
        return CommandShape {
            command: "<grammar_rejected>".to_owned(),
            subcommand: None,
            options: Vec::new(),
            positional_count: 0,
            arg_kinds: Vec::new(),
            rejection_reason,
            action_id: action_id.to_owned(),
            level,
        };
    }

    let command = if untrusted_path || raw_argv0_full.contains('/') || raw_argv0_full.contains('\\')
    {
        if untrusted_path {
            UNTRUSTED_PATH.to_owned()
        } else {
            let base = raw_argv0_full.rsplit(['/', '\\']).next().unwrap_or("");
            if is_valid_command_name(base) && base.len() <= 40 && shape_name_shown(base) {
                base.to_owned()
            } else {
                "<other>".to_owned()
            }
        }
    } else if let Some(first) = argv.first() {
        if is_valid_command_name(first) && first.len() <= 40 && shape_name_shown(first) {
            first.clone()
        } else {
            "<other>".to_owned()
        }
    } else {
        "<empty>".to_owned()
    };

    let mut start_idx = 1usize;
    let subcommand = if KNOWN_SUBCOMMAND_CLIS.contains(&command.as_str()) {
        argv.get(1)
            .filter(|tok| is_valid_subcommand_token(tok) && shape_name_shown(tok))
            .map(|tok| {
                start_idx = 2;
                tok.clone()
            })
    } else {
        None
    };

    let mut opt_set: BTreeSet<String> = BTreeSet::new();
    let mut positional_count: u16 = 0;
    let mut arg_kinds: Vec<String> = Vec::new();
    let mut after_dd = false;

    for tok in argv.iter().skip(start_idx) {
        if !after_dd && tok == "--" {
            after_dd = true;
            if arg_kinds.len() < 32 {
                arg_kinds.push("double_dash".to_owned());
            }
            continue;
        }
        if !after_dd && tok.starts_with('-') && tok != "-" {
            opt_set.insert(redact_option_for_shape(tok));
            if arg_kinds.len() < 32 {
                arg_kinds.push("option".to_owned());
            }
        } else {
            positional_count = positional_count.saturating_add(1);
            if arg_kinds.len() < 32 {
                arg_kinds.push("positional".to_owned());
            }
        }
    }

    CommandShape {
        command,
        subcommand,
        options: opt_set.into_iter().collect(),
        positional_count,
        arg_kinds,
        rejection_reason,
        action_id: action_id.to_owned(),
        level,
    }
}

fn validate_arg_kind(kind: &ArgKind) -> Result<(), String> {
    match kind {
        ArgKind::Literal { value } if value.is_empty() => {
            Err("literal arg kind must not be empty".to_owned())
        }
        ArgKind::LiteralOneOf { values }
            if values.is_empty() || values.iter().any(String::is_empty) =>
        {
            Err("literal_one_of arg kind must contain non-empty values".to_owned())
        }
        _ => Ok(()),
    }
}

/// An environment name the line typed (upper case, digits and `_`) that no runtime, loader,
/// shell, package manager or common tool reads to pick what runs, where it reads or writes, or
/// where it connects ([`is_runtime_steering_env`]): only the run's own code reads it
/// (`NODE_TEST_CONTEXT`, `RUN_ID`, `DEBUG_RETRIES`).
pub(crate) fn env_name_is_inert(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
        // A leading `_` is a loader's or runtime's own (`_RLD_LIST`, `_JAVA_OPTIONS`).
        && !name.starts_with('_')
        && !super::normalize::names_a_setting(name)
        && !is_runtime_steering_env(name)
}

/// `NAME=VALUE` for `export`: an [`env_name_is_inert`] name. The value is data stored under it,
/// whatever it is.
pub(crate) fn inert_env_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(name, _)| env_name_is_inert(name))
}

/// Environment names a runtime, the dynamic loader, a shell, a package manager or a common tool
/// reads to pick code, files, folders, hosts or credentials, besides the shell reader's own list
/// ([`super::normalize::names_a_setting`]): never inert.
fn is_runtime_steering_env(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "LD_",
        "DYLD_",
        "NODE_",
        "NPM_",
        "PNPM_",
        "YARN_",
        "PYTHON",
        "PIP_",
        "PERL",
        "RUBY",
        "GEM_",
        "JAVA",
        "JDK_",
        "GIT_",
        "SSH_",
        "GPG",
        "GNUPG",
        "BASH_",
        "ZSH",
        "SHELL",
        "AWS_",
        "GOOGLE_",
        "AZURE_",
        "KUBE",
        "DOCKER_",
        "XDG_",
        "CARGO_",
        "RUSTC",
        "RUSTUP",
        "GO",
        "DENO_",
        "BUN_",
        "UV_",
        "COREPACK_",
        "LANG",
        "LC_",
        "TERM",
        "HOME",
        "TMP",
        "TEMP",
        "PATH",
        "GLIBC_",
        "MALLOC",
        "ELECTRON_",
        "BZIP",
    ];
    const PARTS: &[&str] = &[
        "PATH",
        "HOME",
        "DIR",
        "FILE",
        "ROOT",
        "PREFIX",
        "CONFIG",
        "CONF",
        "OPT",
        "FLAGS",
        "ARGS",
        "PROXY",
        "CERT",
        "CA_",
        "_CA",
        "TLS",
        "SSL",
        "KEY",
        "TOKEN",
        "SECRET",
        "PASS",
        "AUTH",
        "CRED",
        "HOST",
        "URL",
        "URI",
        "REGISTRY",
        "ENDPOINT",
        "SOCKET",
        "PORT",
        "CACHE",
        "DEST",
        "OUT",
        "LOG",
        "PRELOAD",
        "LIBRARY",
        "LOADER",
        "INSERT",
        "STARTUP",
        "PROFILE",
        "HISTORY",
        "EDITOR",
        "PAGER",
        "BROWSER",
        "COMMAND",
        "CMD",
        "EXEC",
        "SCRIPT",
        "INCLUDE",
        "MODULE",
        "PLUGIN",
        "HOOK",
        "REQUIRE",
        "COVERAGE",
        "REPORT",
        "INSPECT",
        "DEBUG_PORT",
        "USER",
        "ACCOUNT",
        "PROJECT",
        "REGION",
        "SHELL",
        "DATA",
        "REDIRECT",
        "SYMLINK",
        "_FD",
        "CHANNEL",
        "UNIQUE_ID",
    ];
    matches!(
        name,
        "ENV"
            | "IFS"
            | "PS4"
            | "CDPATH"
            | "PROMPT_COMMAND"
            | "CC"
            | "CXX"
            | "CPP"
            | "LD"
            | "AS"
            | "AR"
            | "NM"
            | "FC"
            | "MAKE"
            | "MAKEFLAGS"
            | "MFLAGS"
            | "VISUAL"
            | "TZDIR"
            | "LOCALDOMAIN"
            | "EXINIT"
            | "VIMINIT"
            | "GZIP"
            | "NETRC"
            | "R_ENVIRON"
    ) || PREFIXES.iter().any(|p| name.starts_with(p))
        || PARTS.iter().any(|p| name.contains(p))
}

/// Load-time host for example checks: no filesystem, no git, no context. Paths must be relative
/// and never climb; other kinds use their pure checks.
struct LexicalHost;

fn lexical_path_ok(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.starts_with('~')
        && !value.starts_with('-')
        && !value.split('/').any(|c| c == "..")
}

impl FormValidationHost for LexicalHost {
    fn validate_arg(&self, kind: &ArgKind, value: &str, _read_only: bool) -> bool {
        match kind {
            ArgKind::PathInProject
            | ArgKind::GitConfigFileInProject
            | ArgKind::PathInProjectNotRepoRoot
            | ArgKind::GitPathInRepo => lexical_path_ok(value),
            ArgKind::ExistingWorktreePath => !value.starts_with('+') && lexical_path_ok(value),
            ArgKind::PathOrStdio => value == "-" || value == "/dev/null" || lexical_path_ok(value),
            ArgKind::AwkFileOperand => {
                !is_awk_operand_assignment(value)
                    && !is_unanchored_awk_glob(value)
                    && (value == "-" || value == "/dev/null" || lexical_path_ok(value))
            }
            ArgKind::EmptyText => value.is_empty(),
            ArgKind::RevColonPath => value
                .split_once(':')
                .is_some_and(|(r, p)| !r.is_empty() && !r.starts_with('-') && lexical_path_ok(p)),
            ArgKind::Int => is_non_neg_int(value),
            ArgKind::PositiveInt => {
                is_non_neg_int(value) && value.parse::<u64>().is_ok_and(|n| n >= 1)
            }
            ArgKind::NonNegDecimal => is_non_neg_decimal(value),
            ArgKind::DateFormat => is_date_format(value),
            ArgKind::CheckoutTarget => is_checkout_target(value),
            ArgKind::Literal { value: v } => v == value,
            ArgKind::LiteralOneOf { values } => values.iter().any(|v| v == value),
            ArgKind::SedScript => sed_script_is_safe(value),
            ArgKind::AwkProgram => awk_program_is_safe(value),
            ArgKind::JqFilter => jq_filter_is_safe(value),
            ArgKind::AwkVarAssign => awk_var_assign_lexical_ok(value),
            ArgKind::BareName => bare_name_ok(value),
            ArgKind::NpmPackageSpec => npm_package_spec_ok(value),
            ArgKind::LoopbackUrlRunPort | ArgKind::LoopbackHttpUrl => {
                loopback_http_port(value).is_some()
            }
            ArgKind::PublicHttpUrl => public_http_url(value),
            ArgKind::InlineData => !value.starts_with('@'),
            ArgKind::CurlWriteOut => super::local_hosts::curl_write_out_is_safe(value),
            ArgKind::CurlUrlencodeData => super::local_hosts::curl_urlencode_data_is_safe(value),
            // The map's own examples, read for no shell: no variable is inherited.
            ArgKind::LocalVarName => {
                super::normalize::assignment_is_local(value, &super::InheritedEnv::empty_known())
            }
            ArgKind::InertEnvAssignment => inert_env_assignment(value),
            ArgKind::TestOperand => !value.starts_with('-'),
            ArgKind::GithubOwnerRepo => github_owner_repo_ok(value),
            ArgKind::GithubPrRef => github_pr_ref_ok(value),
            ArgKind::RunCommit => {
                value == "HEAD"
                    || (matches!(value.len(), 40 | 64)
                        && value.bytes().all(|b| b.is_ascii_hexdigit()))
            }
            ArgKind::SafePattern | ArgKind::Text => true,
            _ => !value.is_empty(),
        }
    }
    fn check_guard(
        &self,
        _guard: FormGuard,
        _argv: &[String],
        _positionals: &[&str],
        _read_only: bool,
    ) -> bool {
        true
    }
    fn check_action_when(&self, _action_id: &str, _read_only: bool) -> bool {
        true
    }
}

/// Checks an entry's `verb`/`where` against its action and its examples against the entry.
fn check_form_contract(
    spec_verb: &[ActionVerb],
    spec_where: &[ActionWhere],
    examples: &FormExamples,
    form: &CompiledForm,
    action: &crate::matrix::MatrixAction,
) -> Result<(), String> {
    if (!spec_verb.is_empty() || !spec_where.is_empty())
        && (spec_verb != action.verb.as_slice() || spec_where != action.where_.as_slice())
    {
        return Err(format!(
            "verb/where of `{}` do not match action `{}`",
            form.id, action.id
        ));
    }
    let lexical = LexicalHost;
    for ex in &examples.matches {
        let argv = shlex::split(ex).ok_or_else(|| format!("example `{ex}` does not parse"))?;
        if argv.first() != Some(&form.command)
            || match_compiled_form(form, &argv, &lexical).is_err()
        {
            return Err(format!("`{}` does not match its example `{ex}`", form.id));
        }
    }
    for ex in &examples.not_match {
        let argv = shlex::split(ex).ok_or_else(|| format!("example `{ex}` does not parse"))?;
        if argv.first() == Some(&form.command) && match_compiled_form(form, &argv, &lexical).is_ok()
        {
            return Err(format!(
                "`{}` matches its not_match example `{ex}`",
                form.id
            ));
        }
    }
    Ok(())
}

/// Strictly `<owner>/<repo>` for `gh -R`: exactly one `/`, never a host prefix
/// (`host/owner/repo`), never a URL, never `:` or `@`.
pub(crate) fn github_owner_repo_ok(value: &str) -> bool {
    let Some((owner, repo)) = value.split_once('/') else {
        return false;
    };
    if repo.contains('/') || value.contains([':', '@', '\\']) || value.contains("..") {
        return false;
    }
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && owner.as_bytes()[0].is_ascii_alphanumeric()
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let repo_ok = !repo.is_empty()
        && repo.len() <= 100
        && repo != "."
        && repo != ".."
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    owner_ok && repo_ok
}

/// Strictly a positive PR number or a plain branch name (never a URL, never `:` or `//`)
/// for `gh pr view/checks/diff`.
pub(crate) fn github_pr_ref_ok(value: &str) -> bool {
    if value.is_empty() || value.starts_with('-') || value.contains([':', '@', '\\']) {
        return false;
    }
    if value.contains("//") || value.contains("..") {
        return false;
    }
    if value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse::<u64>().is_ok_and(|n| n > 0);
    }
    value != "."
        && value != "HEAD"
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

/// A plain name: no `/`, not `.`/`..`, not an option.
/// A plain name (a script, target, package or binary): letters, digits and `. _ - : + @` only.
/// `=` (a make variable override), `$`, spaces, quotes, globs and paths are not names.
pub(crate) fn bare_name_ok(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:+@".contains(&b))
}

/// Whether an npm install argument names a package from the registry: an optional `@scope/`,
/// a lowercase name and an optional `@version` or tag. A URL, `git+…`, `github:`, `file:`,
/// `npm:` alias, tarball (`pkg.tgz`, `pkg@1.TAR`) or folder (`../pkg`, `./pkg`) is not one:
/// installing those reaches what the registry does not review, so they are never a run
/// folder's plain add.
pub(crate) fn npm_package_spec_ok(value: &str) -> bool {
    // npm reads a spec ending like a tarball (any case) as a local file, with or without a name.
    let lower = value.to_ascii_lowercase();
    if [".tgz", ".tar.gz", ".tar"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return false;
    }
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['.', '_', '-'])
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._~".contains(&b))
    };
    let (scope, rest) = match value.strip_prefix('@') {
        Some(scoped) => match scoped.split_once('/') {
            Some((scope, rest)) => (Some(scope), rest),
            None => return false,
        },
        None => (None, value),
    };
    let (name, version) = match rest.split_once('@') {
        Some((name, version)) => (name, Some(version)),
        None => (rest, None),
    };
    scope.is_none_or(part)
        && part(name)
        && version.is_none_or(|v| {
            !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~^<>=|*+".contains(&b))
        })
}

/// Whether a `sed` script only prints, deletes, substitutes and moves between lines: no command
/// that writes or reads a file or runs one (`w`, `W`, `r`, `R`, `e`, `F`, `z`-free GNU
/// extensions, and the `w`/`e` flags of `s`). Unknown syntax is refused.
pub(crate) fn sed_script_is_safe(script: &str) -> bool {
    let b: Vec<char> = script.chars().collect();
    let mut i = 0;
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && matches!(b[*i], ' ' | '\t' | '\n' | ';') {
            *i += 1;
        }
    };
    // Reads a delimited section starting just past the opening delimiter; returns the index past
    // the closing one.
    let read_delim = |mut i: usize, d: char| -> Option<usize> {
        while i < b.len() {
            if b[i] == '\\' {
                i += 2;
                continue;
            }
            if b[i] == '\n' {
                return None;
            }
            if b[i] == d {
                return Some(i + 1);
            }
            i += 1;
        }
        None
    };
    let read_addr = |i: &mut usize| -> Option<bool> {
        if *i >= b.len() {
            return Some(false);
        }
        match b[*i] {
            c if c.is_ascii_digit() => {
                while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == '~') {
                    *i += 1;
                }
                Some(true)
            }
            '$' => {
                *i += 1;
                Some(true)
            }
            '/' => {
                *i = read_delim(*i + 1, '/')?;
                while *i < b.len() && matches!(b[*i], 'I' | 'M') {
                    *i += 1;
                }
                Some(true)
            }
            '\\' => {
                let d = *b.get(*i + 1)?;
                if d.is_alphanumeric() || d == '\n' || d == '\\' {
                    return None;
                }
                *i = read_delim(*i + 2, d)?;
                Some(true)
            }
            _ => Some(false),
        }
    };
    let mut commands = 0;
    loop {
        skip_ws(&mut i);
        if i >= b.len() {
            break;
        }
        if b[i] == '#' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if b[i] == '}' {
            i += 1;
            continue;
        }
        let Some(had) = read_addr(&mut i) else {
            return false;
        };
        if had && i < b.len() && b[i] == ',' {
            i += 1;
            if i < b.len() && b[i] == '+' {
                i += 1;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            } else if read_addr(&mut i) != Some(true) {
                return false;
            }
        }
        while i < b.len() && matches!(b[i], ' ' | '\t') {
            i += 1;
        }
        if i < b.len() && b[i] == '!' {
            i += 1;
        }
        while i < b.len() && matches!(b[i], ' ' | '\t') {
            i += 1;
        }
        let Some(&c) = b.get(i) else {
            return false;
        };
        i += 1;
        commands += 1;
        match c {
            'p' | 'P' | 'd' | 'D' | '=' | 'l' | 'n' | 'N' | 'h' | 'H' | 'g' | 'G' | 'x' | 'q'
            | 'Q' | '{' => {
                if matches!(c, 'q' | 'Q') {
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            ':' | 'b' | 't' | 'T' => {
                while i < b.len() && !matches!(b[i], ';' | '\n' | '}') {
                    i += 1;
                }
            }
            'a' | 'i' | 'c' => {
                // Text to the end of the line (`a text`, `a\` + next line): output only.
                while i < b.len() && b[i] != '\n' {
                    if b[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            's' | 'y' => {
                let Some(&d) = b.get(i) else {
                    return false;
                };
                if d.is_alphanumeric() || d == '\\' || d == '\n' || d == ' ' {
                    return false;
                }
                let Some(mid) = read_delim(i + 1, d) else {
                    return false;
                };
                let Some(end) = read_delim(mid, d) else {
                    return false;
                };
                i = end;
                if c == 's' {
                    while i < b.len() && matches!(b[i], 'g' | 'p' | 'i' | 'I' | 'm' | 'M')
                        || i < b.len() && b[i].is_ascii_digit()
                    {
                        i += 1;
                    }
                }
            }
            _ => return false,
        }
        while i < b.len() && matches!(b[i], ' ' | '\t') {
            i += 1;
        }
        if i < b.len() && !matches!(b[i], ';' | '\n' | '}' | '#') {
            return false;
        }
    }
    commands > 0
}

/// Whether `name` is a plain user variable name in `awk`: an ASCII identifier that is neither a
/// keyword, a built-in/gawk special variable (`ARGV`, `ENVIRON`, `PROCINFO`, `SYMTAB`, `FS`, ...),
/// nor a built-in function name.
pub fn is_safe_awk_user_var(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty()
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    !matches!(
        name,
        // Special/built-in awk and gawk variables.
        "ARGC"
            | "ARGIND"
            | "ARGV"
            | "BINMODE"
            | "CONVFMT"
            | "ENVIRON"
            | "ERRNO"
            | "FIELDWIDTHS"
            | "FILENAME"
            | "FNR"
            | "FPAT"
            | "FS"
            | "FUNCTAB"
            | "IGNORECASE"
            | "LINT"
            | "NF"
            | "NR"
            | "OFMT"
            | "OFS"
            | "ORS"
            | "PREC"
            | "PROCINFO"
            | "RLENGTH"
            | "ROUNDMODE"
            | "RS"
            | "RSTART"
            | "RT"
            | "SUBSEP"
            | "SYMTAB"
            | "TEXTDOMAIN"
            // Keywords and statements.
            | "BEGIN"
            | "END"
            | "BEGINFILE"
            | "ENDFILE"
            | "break"
            | "case"
            | "continue"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "exit"
            | "for"
            | "func"
            | "function"
            | "getline"
            | "if"
            | "in"
            | "next"
            | "nextfile"
            | "print"
            | "printf"
            | "return"
            | "switch"
            | "while"
            // Built-in / gawk functions (including I/O, exec, mutating, and pure functions).
            | "and"
            | "asort"
            | "asorti"
            | "atan2"
            | "bindtextdomain"
            | "close"
            | "compl"
            | "cos"
            | "dcgettext"
            | "dcngettext"
            | "exp"
            | "fflush"
            | "gensub"
            | "gsub"
            | "index"
            | "int"
            | "isarray"
            | "length"
            | "log"
            | "lshift"
            | "match"
            | "mktime"
            | "or"
            | "patsplit"
            | "rand"
            | "rshift"
            | "sin"
            | "split"
            | "sprintf"
            | "sqrt"
            | "srand"
            | "strftime"
            | "strtonum"
            | "sub"
            | "substr"
            | "system"
            | "systime"
            | "tolower"
            | "toupper"
            | "typeof"
            | "xor"
    )
}

/// Checks the `var=val` syntax for `awk -v`: `var` must be a safe user variable (see
/// [`is_safe_awk_user_var`]) and `val` must contain no control characters (`\0`, `\n`, `\r`).
/// Returns `Some((name, val))` when valid.
pub fn awk_var_assign_name_ok(value: &str) -> Option<(&str, &str)> {
    let (name, val) = value.split_once('=')?;
    if !is_safe_awk_user_var(name) || val.contains(['\0', '\n', '\r']) {
        return None;
    }
    Some((name, val))
}

/// Strictly bounded non-negative ASCII integer (`^[0-9]{1,12}$`).
pub fn is_non_neg_int(value: &str) -> bool {
    !value.is_empty() && value.len() <= 12 && value.bytes().all(|b| b.is_ascii_digit())
}

/// A safe local branch name: `[A-Za-z0-9._/-]+`, not `HEAD`, no `..`, no leading `-`.
pub fn is_branch_name(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value != "HEAD"
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
}

/// What `git switch` or `git checkout --detach` moves to, by its spelling: `-` (where `HEAD` was
/// before), or a branch name or commit id no part of which starts with `.` (git refuses such a
/// branch name). Neither command reads the word as a path, so nothing on disk is consulted.
pub fn is_checkout_target(value: &str) -> bool {
    value == "-"
        || is_branch_name(value)
            && value
                .split('/')
                .all(|p| !p.is_empty() && !p.starts_with('.'))
}

/// A `date` output format (`+%s`, `+%Y-%m-%d %H:%M`): `+` then printable text with no control
/// character. Without the `+` the word is a time to set the clock to.
pub fn is_date_format(value: &str) -> bool {
    value
        .strip_prefix('+')
        .is_some_and(|f| !f.chars().any(char::is_control))
}

/// Strictly bounded non-negative ASCII decimal literal (`^[0-9]{1,8}(\.[0-9]{1,8})?$`).
/// Used for `read -t` so zsh's `matheval` cannot evaluate arbitrary expressions or mutate state.
pub fn is_non_neg_decimal(value: &str) -> bool {
    match value.split_once('.') {
        Some((int_part, frac_part)) => {
            (1..=8).contains(&int_part.len())
                && (1..=8).contains(&frac_part.len())
                && int_part.bytes().all(|b| b.is_ascii_digit())
                && frac_part.bytes().all(|b| b.is_ascii_digit())
        }
        None => (1..=8).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn is_awk_ident(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// True when an AWK file operand has the POSIX AWK `name=value` or GNU AWK namespace-qualified
/// `ns::name=value` variable assignment shape. POSIX/GNU AWK interprets such operands as variable
/// assignments rather than filenames; a filename containing `=` must be written with a path prefix
/// such as `./foo=bar`.
pub fn is_awk_operand_assignment(value: &str) -> bool {
    let Some((lhs, _)) = value.split_once('=') else {
        return false;
    };
    !lhs.is_empty() && lhs.split("::").all(is_awk_ident)
}

/// True when an AWK file operand contains glob metacharacters (`*`, `?`, `[`) in its first path
/// segment (before any `/`), so it is not anchored by `/`, `./`, `../`, or a literal directory
/// prefix such as `test/*.js`. Unanchored globs like `*`, `foo*`, or `F*/bar` can expand in the
/// working directory to `FS=x` or `FS=dir/file`, which AWK executes as a variable assignment.
pub fn is_unanchored_awk_glob(value: &str) -> bool {
    let first_segment = value.split('/').next().unwrap_or(value);
    first_segment.contains(['*', '?', '['])
}

/// Load-time lexical check for `ArgKind::AwkVarAssign` (`examples` in `command-map-v1.toml`).
fn awk_var_assign_lexical_ok(value: &str) -> bool {
    let Some((_, val)) = awk_var_assign_name_ok(value) else {
        return false;
    };
    if val.contains(['$', '`']) {
        return false;
    }
    if val.contains('/') || val.contains('\\') || val.contains("..") || val.starts_with('~') {
        return lexical_path_ok(val);
    }
    true
}

/// One token of a read-only awk program (see [`awk_program_is_safe`]).
#[derive(Debug, Clone, PartialEq)]
enum AwkTok {
    /// `$0`, `$3`, `$NF`.
    Field,
    /// `NR`, `NF`, `FNR`, `FILENAME`, a number or a string literal.
    Value,
    /// A safe user scalar variable (see [`is_safe_awk_user_var`]).
    Var,
    /// `length`: POSIX awk allows bare `length` (meaning `length($0)`) as well as `length(...)`.
    Length,
    /// A pure, side-effect-free built-in function that requires parentheses (`substr`, `index`,
    /// `tolower`, `toupper`, `int`).
    PureFn,
    /// `/re/`.
    Regex,
    /// `print` or `printf`.
    Print,
    /// `BEGIN` or `END`.
    Special,
    /// `if`.
    If,
    /// `next`.
    Next,
    /// `==`, `!=`, `<`, `<=`, `>`, `>=`.
    Compare,
    /// `=` (statement-only scalar variable assignment).
    Assign,
    /// `+=` or `-=` (statement-only scalar update).
    CompoundAssign,
    /// `++` or `--` (statement-only scalar increment/decrement).
    IncDec,
    /// `~` or `!~`.
    Match,
    And,
    Or,
    Not,
    Comma,
    Semi,
    Open,
    Close,
    LParen,
    RParen,
    /// `[` and `]` around the subscript of a user array element (`seen[$0]`).
    LBracket,
    RBracket,
}

/// The tokens of a read-only awk program, or `None` when any character or identifier falls outside it.
fn awk_tokens(prog: &str) -> Option<Vec<AwkTok>> {
    let b: Vec<char> = prog.chars().collect();
    let mut out: Vec<AwkTok> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        // A regex opens only where an operand or a pattern starts.
        let operand_starts = !matches!(
            out.last(),
            Some(
                AwkTok::Field
                    | AwkTok::Value
                    | AwkTok::Var
                    | AwkTok::Length
                    | AwkTok::Regex
                    | AwkTok::RParen
                    | AwkTok::RBracket
                    | AwkTok::IncDec
            )
        );
        let tok = match c {
            ' ' | '\t' => {
                i += 1;
                continue;
            }
            '"' => {
                // Plain text, `\t` and `\n` only.
                i += 1;
                loop {
                    match b.get(i)? {
                        '"' => break,
                        '\\' if matches!(b.get(i + 1), Some('t' | 'n')) => i += 2,
                        '\\' | '\n' | '\r' => return None,
                        _ => i += 1,
                    }
                }
                AwkTok::Value
            }
            '/' if operand_starts => {
                // No bracket expression and no escape: every awk ends the regex at the first
                // `/` (#320, fourth review H3). `"`, `#` and line breaks are refused too.
                i += 1;
                loop {
                    match b.get(i)? {
                        '/' => break,
                        '[' | ']' | '\\' | '"' | '#' | '\n' | '\r' => return None,
                        _ => i += 1,
                    }
                }
                AwkTok::Regex
            }
            '$' => {
                let rest: String = b[i + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .collect();
                if !(rest == "NF" || (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())))
                {
                    return None;
                }
                i += rest.len();
                AwkTok::Field
            }
            '=' if next == Some('=') => {
                i += 1;
                AwkTok::Compare
            }
            '=' => AwkTok::Assign,
            '+' if next == Some('+') => {
                i += 1;
                AwkTok::IncDec
            }
            '-' if next == Some('-') => {
                i += 1;
                AwkTok::IncDec
            }
            '+' | '-' if next == Some('=') => {
                i += 1;
                AwkTok::CompoundAssign
            }
            '!' if next == Some('=') => {
                i += 1;
                AwkTok::Compare
            }
            '!' if next == Some('~') => {
                i += 1;
                AwkTok::Match
            }
            '>' if next == Some('>') => {
                // Append redirection `>>` is always refused.
                return None;
            }
            '<' | '>' => {
                if next == Some('=') {
                    i += 1;
                }
                AwkTok::Compare
            }
            '~' => AwkTok::Match,
            '!' => AwkTok::Not,
            '&' if next == Some('&') => {
                i += 1;
                AwkTok::And
            }
            '|' if next == Some('|') => {
                i += 1;
                AwkTok::Or
            }
            ',' => AwkTok::Comma,
            ';' => AwkTok::Semi,
            '{' => AwkTok::Open,
            '}' => AwkTok::Close,
            '(' => AwkTok::LParen,
            ')' => AwkTok::RParen,
            // Only after a safe user variable: an element of the script's own array. The
            // tokens before it can only be such a variable for the parser to take it.
            '[' if out.last() == Some(&AwkTok::Var) => AwkTok::LBracket,
            ']' => AwkTok::RBracket,
            _ if c.is_ascii_digit() => {
                while b
                    .get(i + 1)
                    .is_some_and(|c| c.is_ascii_digit() || *c == '.')
                {
                    i += 1;
                }
                AwkTok::Value
            }
            _ if c.is_ascii_alphabetic() || c == '_' => {
                let word: String = b[i..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                    .collect();
                i += word.len() - 1;
                match word.as_str() {
                    "NR" | "NF" | "FNR" | "FILENAME" => AwkTok::Value,
                    "length" => AwkTok::Length,
                    "substr" | "index" | "tolower" | "toupper" | "int" => AwkTok::PureFn,
                    "print" | "printf" => AwkTok::Print,
                    "BEGIN" | "END" => AwkTok::Special,
                    "if" => AwkTok::If,
                    "next" => AwkTok::Next,
                    w if is_safe_awk_user_var(w) => AwkTok::Var,
                    // Any other name: `system`, `getline`, `ARGV`, `ENVIRON`, `PROCINFO`, etc.
                    _ => return None,
                }
            }
            _ => return None,
        };
        out.push(tok);
        i += 1;
    }
    Some(out)
}

/// Maximum nesting depth allowed across AWK pure-function calls, parenthesized expressions,
/// and unary `!` operators (prevents stack overflow on deeply nested adversarial inputs).
const MAX_AWK_EXPR_DEPTH: usize = 32;

/// A recursive-descent reading of the read-only awk grammar over [`awk_tokens`].
struct AwkParser {
    toks: Vec<AwkTok>,
    at: usize,
    depth: usize,
}

impl AwkParser {
    fn nested(&mut self, f: impl FnOnce(&mut Self) -> bool) -> bool {
        if self.depth >= MAX_AWK_EXPR_DEPTH {
            return false;
        }
        self.depth += 1;
        let ok = f(self);
        self.depth -= 1;
        ok
    }

    fn peek(&self) -> Option<&AwkTok> {
        self.toks.get(self.at)
    }

    fn eat(&mut self, t: &AwkTok) -> bool {
        if self.peek() == Some(t) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    /// A safe user variable, or an element of a safe user array: `seen[$0]`, `c[$1, $2]`. The
    /// subscript is pure operands (fields, values, variables, pure functions) separated by
    /// commas, so it reads nothing and changes nothing. The names awk gives meaning to
    /// (`ARGV`, `ENVIRON`, `PROCINFO`, `SYMTAB`, …) never tokenize as a variable.
    fn lvalue(&mut self) -> bool {
        if !self.eat(&AwkTok::Var) {
            return false;
        }
        if !self.eat(&AwkTok::LBracket) {
            return true;
        }
        self.nested(|p| loop {
            if !p.operand() {
                return false;
            }
            if p.eat(&AwkTok::Comma) {
                continue;
            }
            return p.eat(&AwkTok::RBracket);
        })
    }

    fn operand(&mut self) -> bool {
        if self.eat(&AwkTok::Field) || self.eat(&AwkTok::Value) {
            return true;
        }
        if self.peek() == Some(&AwkTok::Var) {
            return self.lvalue();
        }
        if self.eat(&AwkTok::Length) {
            if !self.eat(&AwkTok::LParen) {
                return true;
            }
            if self.eat(&AwkTok::RParen) {
                return true;
            }
            return self.nested(|p| p.operand()) && self.eat(&AwkTok::RParen);
        }
        if self.eat(&AwkTok::PureFn) {
            if !self.eat(&AwkTok::LParen) {
                return false;
            }
            if self.eat(&AwkTok::RParen) {
                return true;
            }
            return self.nested(|p| loop {
                if !p.operand() {
                    return false;
                }
                if p.eat(&AwkTok::Comma) {
                    continue;
                }
                return p.eat(&AwkTok::RParen);
            });
        }
        false
    }

    /// `operand [cmp operand]`, `operand ~ /re/`, `/re/`, `!term`, `(expr)`.
    fn term(&mut self) -> bool {
        if self.eat(&AwkTok::Not) {
            return self.nested(|p| p.term());
        }
        if self.eat(&AwkTok::LParen) {
            return self.nested(|p| p.expr()) && self.eat(&AwkTok::RParen);
        }
        if self.eat(&AwkTok::Regex) {
            return true;
        }
        if self.peek() == Some(&AwkTok::Var) {
            if !self.lvalue() {
                return false;
            }
            // `!seen[$0]++`: a post-increment of the script's own variable or element.
            self.eat(&AwkTok::IncDec);
        } else if !self.operand() {
            return false;
        }
        if self.eat(&AwkTok::Compare) {
            return self.operand();
        }
        if self.eat(&AwkTok::Match) {
            return self.eat(&AwkTok::Regex);
        }
        true
    }

    fn expr(&mut self) -> bool {
        if !self.term() {
            return false;
        }
        while self.eat(&AwkTok::And) || self.eat(&AwkTok::Or) {
            if !self.term() {
                return false;
            }
        }
        true
    }

    /// One side-effect-free statement: `print`/`printf` of operands (never `>`, `>>`, `|`),
    /// safe scalar state assignment (`f=1`, `c+=1`, `c++`), or `next`.
    fn simple_stmt(&mut self) -> bool {
        if self.eat(&AwkTok::Print) {
            while self.operand() {
                self.eat(&AwkTok::Comma);
            }
            return true;
        }
        if self.eat(&AwkTok::Next) {
            return true;
        }
        if self.peek() == Some(&AwkTok::Var) {
            if !self.lvalue() {
                return false;
            }
            if self.eat(&AwkTok::Assign) || self.eat(&AwkTok::CompoundAssign) {
                return self.operand();
            }
            if self.eat(&AwkTok::IncDec) {
                return true;
            }
            return false;
        }
        false
    }

    /// `{ print a, b; f=1; if (f) print $0 }`: only safe print, pure scalar variable updates,
    /// `next`, and single-level `if (expr) simple_stmt`, leaving no place for redirections, pipes,
    /// `getline`, or `system()`.
    fn action(&mut self) -> bool {
        if !self.eat(&AwkTok::Open) {
            return false;
        }
        loop {
            while self.eat(&AwkTok::Semi) {}
            if self.eat(&AwkTok::Close) {
                return true;
            }
            if self.eat(&AwkTok::If) {
                if !(self.eat(&AwkTok::LParen)
                    && self.expr()
                    && self.eat(&AwkTok::RParen)
                    && self.simple_stmt())
                {
                    return false;
                }
            } else if !self.simple_stmt() {
                return false;
            }
            if !matches!(self.peek(), Some(AwkTok::Semi | AwkTok::Close)) {
                return false;
            }
        }
    }

    fn program(&mut self) -> bool {
        let mut rules = 0;
        loop {
            while self.eat(&AwkTok::Semi) {}
            if self.peek().is_none() {
                return rules > 0;
            }
            if self.eat(&AwkTok::Special) || self.peek() == Some(&AwkTok::Open) {
                if !self.action() {
                    return false;
                }
            } else {
                if !self.expr() {
                    return false;
                }
                if self.eat(&AwkTok::Comma) && !self.expr() {
                    return false;
                }
                if self.peek() == Some(&AwkTok::Open) && !self.action() {
                    return false;
                }
            }
            rules += 1;
        }
    }
}

/// Whether a `jq` or `yq` filter reads only its input: none of its words names the
/// environment (`env`, `$ENV`, `strenv`, `envsubst`, `$__prog_args`), another file (`import`,
/// `include`, `load`/`load_str`/`load_xml`/`load_props`/`load_base64`, `input_filename`,
/// `$__loc__`), or a module path. A word is a run of letters, digits, `_` and `$`, wherever it
/// sits, strings included: a filter that only mentions such a word in a string asks too. A
/// filter that is only `e` or `eval` is `yq`'s subcommand, never a filter: the words after it
/// are read by the `yq e` forms.
pub fn jq_filter_is_safe(filter: &str) -> bool {
    const REFUSED: &[&str] = &[
        "env",
        "$ENV",
        "strenv",
        "envsubst",
        "$__prog_args",
        "import",
        "include",
        "load",
        "load_str",
        "load_xml",
        "load_props",
        "load_base64",
        "input_filename",
        "$__loc__",
        "modulemeta",
        "get_search_list",
    ];
    !filter.trim().is_empty()
        && !filter.starts_with('-')
        && !matches!(filter.trim(), "e" | "eval")
        && filter
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .all(|word| !REFUSED.contains(&word))
}

/// Whether an `awk` program is strictly read-only: patterns (`NR<=2`, `length($0)>100`,
/// `$3 == "x"`, `/re/`, `f`, `!`, `&&`, `||`, a range `p1, p2`) with optional actions that only
/// `print`/`printf` operands (fields, `NR`/`NF`/`FNR`/`FILENAME`, numbers, strings, safe user
/// scalar vars and elements of safe user arrays, pure string/int functions
/// `length`/`substr`/`index`/`tolower`/`toupper`/`int`), update safe user state variables or
/// array elements (`{f=1}`, `{c++}`, `{c+=1}`, `{n[$1]++}`, and `!seen[$0]++` in a pattern),
/// `next`, or `if (expr)` guarding one such statement. Anything else (`system`, `getline`,
/// `ARGV`, `ENVIRON`, `PROCINFO`, `SYMTAB`, any element of a built-in array, `delete`, `in`,
/// pipes `|`/`|&`, output redirections `>`/`>>`, user functions, `#`/`@`, escapes in regexes) is
/// refused.
pub fn awk_program_is_safe(prog: &str) -> bool {
    // A `#` (a comment to one reader, text to another) or `@` (`@include`, `@load`) refuses
    // the program wherever it sits, strings included (#320, third review H2).
    if prog.contains(['#', '@']) {
        return false;
    }
    let Some(toks) = awk_tokens(prog) else {
        return false;
    };
    let mut p = AwkParser {
        toks,
        at: 0,
        depth: 0,
    };
    p.program() && p.at == p.toks.len()
}

/// The port of an `http://` URL on a canonical loopback host (`127.x.x.x` dotted-quad, `[::1]`,
/// `localhost`), or `None` for any other URL. A LAN, private, or obfuscated IP is never accepted.
/// URL globbing without `-g`/`--globoff` is rejected by `local_hosts::analyze_curl`.
pub(crate) fn loopback_http_port(value: &str) -> Option<u16> {
    let parsed = super::local_hosts::parse_url_target(value);
    if !parsed.non_http_scheme && parsed.canonical_loopback {
        parsed.port
    } else {
        None
    }
}

/// Whether `value` is an `http(s)://` URL on a public host name: a dotted DNS name that is not
/// `localhost`, `*.local`, `*.internal`, `*.lan`, `*.home.arpa`, metadata, rebinding, or an IP
/// literal; no user info and no curl globbing.
///
/// Security note: shell `curl.get.public` matches `web.fetch`, which `classify_bash` always
/// raises to `shell.run` (85, `NETWORK_REACH`) so unverified public DNS names never run at level
/// 30; decision-time DNS resolution (`MatchContext::with_resolved_host`) monotonically upgrades
/// any hostname resolving to metadata (101) or private/loopback (90).
pub(crate) fn public_http_url(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    if super::local_hosts::url_has_curl_glob(value) {
        return false;
    }
    let Some(authority) = rest.split(['/', '?', '#']).next() else {
        return false;
    };
    if authority.is_empty() || authority.contains('@') || authority.starts_with('[') {
        return false;
    }
    let parsed = super::local_hosts::parse_url_target(value);
    !parsed.non_http_scheme
        && parsed.host_class == super::local_hosts::UrlHostClass::Public
        && parsed.literal_ip.is_none()
        && parsed.port.is_some()
}

fn validate_and_compile_form(
    spec: CommandFormSpec,
    matrix: &ActionMatrix,
    seen_ids: &mut HashSet<String>,
) -> Result<CompiledForm, String> {
    if !is_valid_form_id(&spec.id) {
        return Err(format!("invalid form id `{}`", spec.id));
    }
    if seen_ids.contains(&spec.id) {
        return Err(format!("duplicate form id `{}`", spec.id));
    }
    if !is_valid_command_name(&spec.command) {
        return Err(format!("invalid command name `{}`", spec.command));
    }
    if spec.subcommand.len() > 2 {
        return Err("subcommand may have at most 2 tokens".to_owned());
    }
    for sub in &spec.subcommand {
        if !is_valid_subcommand_token(sub) {
            return Err(format!("invalid subcommand token `{sub}`"));
        }
    }
    let Some(action) = matrix.action_by_id(&spec.action_id) else {
        return Err(format!("unknown action_id `{}`", spec.action_id));
    };
    if action.locked {
        return Err(format!(
            "action_id `{}` is locked and cannot be lowered by command map",
            spec.action_id
        ));
    }
    if action.level >= 85 {
        return Err(format!(
            "action_id `{}` has level {} >= 85 and cannot be in command map",
            spec.action_id, action.level
        ));
    }
    if let Some(ml) = spec.min_level {
        if ml >= 85 {
            return Err(format!("min_level {ml} must be < 85"));
        }
        if ml < action.level {
            return Err(format!(
                "min_level {ml} cannot lower below matrix level {} for `{}`",
                action.level, spec.action_id
            ));
        }
    }

    if !spec.positionals.any.is_empty()
        && (!spec.positionals.pre_dd.is_empty() || !spec.positionals.post_dd.is_empty())
    {
        return Err("positionals cannot combine `any` with `pre_dd`/`post_dd`".to_owned());
    }
    for slot in spec
        .positionals
        .any
        .iter()
        .chain(spec.positionals.pre_dd.iter())
        .chain(spec.positionals.post_dd.iter())
    {
        validate_arg_kind(&slot.kind)?;
    }

    let mut long_options: HashMap<String, CompiledOption> = HashMap::new();
    let mut short_options: HashMap<char, CompiledOption> = HashMap::new();
    let mut all_declared_names: HashSet<String> = HashSet::new();

    for opt in &spec.options {
        if opt.names.is_empty() {
            return Err("option definition must list at least one name".to_owned());
        }
        match opt.arity {
            OptionArity::Flag => {
                if opt.value_kind.is_some() {
                    return Err("Flag option must not declare value_kind".to_owned());
                }
                if opt.cluster_tail {
                    return Err("Flag option must not set cluster_tail".to_owned());
                }
            }
            OptionArity::AttachedOnly
            | OptionArity::OptionalAttached
            | OptionArity::SeparateOrAttached
            | OptionArity::SeparateOnly => {
                let Some(ref vk) = opt.value_kind else {
                    return Err(format!(
                        "{:?} option `{}` must declare value_kind",
                        opt.arity, opt.names[0]
                    ));
                };
                validate_arg_kind(vk)?;
                if opt.cluster_tail && opt.arity != OptionArity::SeparateOrAttached {
                    return Err("cluster_tail is only valid on SeparateOrAttached".to_owned());
                }
            }
        }

        for name in &opt.names {
            if !is_valid_option_spec_name(name) {
                return Err(format!("invalid option name `{name}`"));
            }
            let compiled = CompiledOption {
                canonical_name: name.clone(),
                arity: opt.arity,
                value_kind: opt.value_kind.clone(),
                adds_guards: opt.adds_guards.clone(),
                cluster_tail: opt.cluster_tail,
            };
            if !name.starts_with("--") && name.len() == 2 {
                let ch = name.as_bytes()[1] as char;
                if short_options.contains_key(&ch) {
                    return Err(format!("duplicate short option `{name}` in form"));
                }
                short_options.insert(ch, compiled);
            } else {
                if opt.cluster_tail {
                    return Err(format!(
                        "cluster_tail is only valid on single-char short option, not `{name}`"
                    ));
                }
                if long_options.contains_key(name) {
                    return Err(format!("duplicate option `{name}` in form"));
                }
                long_options.insert(name.clone(), compiled);
            }
            all_declared_names.insert(name.clone());
        }
    }

    for req in &spec.required_any_option {
        if !all_declared_names.contains(req) {
            return Err(format!(
                "required_any_option `{req}` is not declared in options"
            ));
        }
    }
    for req in &spec.required_all_options {
        if !all_declared_names.contains(req) {
            return Err(format!(
                "required_all_options `{req}` is not declared in options"
            ));
        }
    }

    let spec_verb = spec.verb.clone();
    let spec_where = spec.where_.clone();
    let examples = spec.examples.clone();
    let read_only = !spec_verb.is_empty()
        && spec_verb.iter().all(|v| *v == ActionVerb::Read)
        && matches!(spec.action_id.as_str(), "fs.read" | "git.read");
    let compiled = CompiledForm {
        id: spec.id,
        command: spec.command,
        subcommand: spec.subcommand,
        action_id: spec.action_id,
        read_only,
        min_level: spec.min_level,
        allow_short_clusters: spec.allow_short_clusters,
        guards_step_aside: spec.guards_step_aside,
        short_numeric_flag: spec.short_numeric_flag,
        octal_zero_flag: spec.octal_zero_flag,
        options_after_positionals: spec.options_after_positionals,
        required_any_option: spec.required_any_option,
        required_all_options: spec.required_all_options,
        long_options,
        short_options,
        double_dash: spec.double_dash,
        positionals: spec.positionals,
        guards: spec.guards,
    };
    check_form_contract(&spec_verb, &spec_where, &examples, &compiled, action)?;
    seen_ids.insert(compiled.id.clone());
    Ok(compiled)
}

impl CommandMap {
    /// Returns an empty fail-closed map (every shell command scores `85`, while raise-only rules
    /// still escalate to `90`/`95`/`97`/`101`).
    pub fn empty() -> Self {
        Self {
            forms_by_command: HashMap::new(),
            form_count: 0,
            version: 0,
            schema_version: COMMAND_MAP_SCHEMA_VERSION,
            key_id: None,
            issued_at: None,
            allow_s1_git_commit_push_chain: false,
            exact_programs: HashSet::new(),
            output_flags: Vec::new(),
            launchers: Vec::new(),
            launcher_suffixes: Vec::new(),
            dependency_folders: Vec::new(),
            dependency_bins: Vec::new(),
            app_env: Vec::new(),
            project_wrappers: Vec::new(),
            dropped_forms: Vec::new(),
        }
    }

    /// Returns a shared static reference to an empty fail-closed map.
    pub fn empty_ref() -> &'static Self {
        static EMPTY: LazyLock<CommandMap> = LazyLock::new(CommandMap::empty);
        &EMPTY
    }

    /// Returns `true` when the map has zero active lowering forms.
    pub fn is_empty(&self) -> bool {
        self.form_count == 0
    }

    /// Number of active validated forms in this map.
    pub fn form_count(&self) -> usize {
        self.form_count
    }

    /// Signed artifact version (`0` for [`CommandMap::empty`]).
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Payload schema version.
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// Signing `key_id` when loaded from a signed envelope.
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    /// RFC 3339 UTC `issued_at` timestamp when loaded from a signed envelope.
    pub fn issued_at(&self) -> Option<&str> {
        self.issued_at.as_deref()
    }

    /// Whether the separable S1 `git add` / `git commit` / `git push` chain exception is enabled.
    pub fn allows_s1_git_commit_push_chain(&self) -> bool {
        self.allow_s1_git_commit_push_chain
    }

    /// Forms dropped individually during validation (for Settings diagnostics).
    pub fn dropped_forms(&self) -> &[DroppedForm] {
        &self.dropped_forms
    }

    /// Verifies a signed Ed25519 command-map envelope against [`PROD_COMMAND_MAP_KEYS`] and
    /// `min_accepted_version`, then parses and validates forms individually.
    pub fn from_signed_envelope(
        bytes: &[u8],
        matrix: &ActionMatrix,
        min_accepted_version: u64,
    ) -> Result<VerifiedCommandMap, CommandMapError> {
        Self::verify_with_keys(bytes, matrix, PROD_COMMAND_MAP_KEYS, min_accepted_version)
    }

    /// Like [`Self::from_signed_envelope`] with caller-supplied keys. Tests only: release code
    /// trusts only the pinned [`PROD_COMMAND_MAP_KEYS`].
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn from_signed_envelope_with_keys(
        bytes: &[u8],
        matrix: &ActionMatrix,
        trusted_keys: &[TrustedKey],
        min_accepted_version: u64,
    ) -> Result<VerifiedCommandMap, CommandMapError> {
        Self::verify_with_keys(bytes, matrix, trusted_keys, min_accepted_version)
    }

    fn verify_with_keys(
        bytes: &[u8],
        matrix: &ActionMatrix,
        trusted_keys: &[TrustedKey],
        min_accepted_version: u64,
    ) -> Result<VerifiedCommandMap, CommandMapError> {
        let policy = EnvelopePolicy {
            domain: COMMAND_MAP_DOMAIN,
            expected_kind: COMMAND_MAP_KIND,
            expected_schema_version: COMMAND_MAP_SCHEMA_VERSION,
            max_envelope_bytes: MAX_COMMAND_MAP_BYTES,
            max_payload_bytes: MAX_COMMAND_MAP_BYTES,
            trusted_keys,
            min_accepted_version,
        };
        let verified = verify_signed_envelope(bytes, &policy)?;
        let mut map = Self::from_canonical_json_bytes(&verified.payload_bytes, matrix)?;
        map.version = verified.version;
        map.schema_version = verified.schema_version;
        map.key_id = Some(verified.key_id.clone());
        map.issued_at = Some(verified.issued_at.clone());
        Ok(VerifiedCommandMap {
            map,
            envelope: verified,
        })
    }

    fn from_canonical_json_bytes(
        payload_bytes: &[u8],
        matrix: &ActionMatrix,
    ) -> Result<Self, CommandMapError> {
        let raw: RawCommandMapPayload = serde_json::from_slice(payload_bytes)
            .map_err(|e| CommandMapError::MalformedPayload(e.to_string()))?;
        if raw.schema_version != COMMAND_MAP_SCHEMA_VERSION {
            return Err(CommandMapError::UnsupportedPayloadSchema {
                got: raw.schema_version,
            });
        }
        if raw.forms.len() > MAX_COMMAND_MAP_FORMS {
            return Err(CommandMapError::TooManyForms {
                actual: raw.forms.len(),
            });
        }

        let mut forms_by_command: HashMap<String, Vec<CompiledForm>> = HashMap::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut dropped_forms = Vec::new();
        let mut form_count = 0usize;

        for (index, val) in raw.forms.into_iter().enumerate() {
            let raw_id = val
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let spec: CommandFormSpec = match serde_json::from_value(val) {
                Ok(s) => s,
                Err(e) => {
                    dropped_forms.push(DroppedForm {
                        index,
                        form_id: raw_id,
                        reason: format!("schema parse error: {e}"),
                    });
                    continue;
                }
            };
            match validate_and_compile_form(spec, matrix, &mut seen_ids) {
                Ok(compiled) => {
                    forms_by_command
                        .entry(compiled.command.clone())
                        .or_default()
                        .push(compiled);
                    form_count += 1;
                }
                Err(reason) => {
                    dropped_forms.push(DroppedForm {
                        index,
                        form_id: raw_id,
                        reason,
                    });
                }
            }
        }

        Ok(Self {
            forms_by_command,
            form_count,
            version: 0,
            schema_version: raw.schema_version,
            key_id: None,
            issued_at: None,
            allow_s1_git_commit_push_chain: raw.allow_s1_git_commit_push_chain,
            exact_programs: raw.exact_programs.into_iter().collect(),
            output_flags: raw.output_flags,
            launchers: raw.launchers,
            launcher_suffixes: raw
                .launcher_suffixes
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            dependency_folders: raw
                .dependency_folders
                .iter()
                .map(|f| {
                    f.split('/')
                        .filter(|seg| !seg.is_empty())
                        .map(str::to_ascii_lowercase)
                        .collect()
                })
                .collect(),
            dependency_bins: raw.dependency_bins,
            app_env: raw.app_env,
            project_wrappers: raw.project_wrappers,
            dropped_forms,
        })
    }

    /// The built-in map compiled into this binary from the reviewed `command-map-v1.toml`, with
    /// the same trust as the embedded action matrix (it ships inside the signed release). This is
    /// the live baseline. No other unsigned map is ever loaded: not from disk, the environment,
    /// the project, a worktree or Tamma's data folder. A future signed map goes through
    /// [`Self::from_signed_envelope`], which accepts nothing until [`PROD_COMMAND_MAP_KEYS`]
    /// holds a production key.
    pub fn builtin(matrix: &ActionMatrix) -> Result<Self, CommandMapError> {
        // The embedded file is a fixed TOML table (the build-time test
        // `the_builtin_command_map_loads_against_the_shipped_matrix` parses it), and a JSON
        // value serialized into memory cannot fail.
        let mut root: serde_json::Map<String, serde_json::Value> =
            toml::from_str(BUILTIN_COMMAND_MAP_TOML)
                .expect("the embedded command map is a valid TOML table");
        let forms = root
            .remove("form")
            .unwrap_or(serde_json::Value::Array(Vec::new()));
        root.insert("forms".into(), forms);
        let json = serde_json::to_vec(&root).expect("a JSON object serializes");
        Self::from_canonical_json_bytes(&json, matrix)
    }

    /// The built-in map for the shipped matrix, parsed once. Both inputs are fixed at build time
    /// and `the_builtin_command_map_loads_against_the_shipped_matrix` loads exactly this pair, so
    /// this cannot fail in a built binary.
    pub fn builtin_ref() -> &'static Self {
        static BUILTIN: LazyLock<CommandMap> = LazyLock::new(|| {
            CommandMap::builtin(crate::matrix::shipped_matrix())
                .expect("the built-in command map loads against the shipped matrix")
        });
        &BUILTIN
    }

    /// Test/fixture constructor bypassing Ed25519 envelope verification.
    /// Strictly gated to tests and the `test-fixtures` feature; never reachable in release builds.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn from_spec(spec: CommandMapSpec, matrix: &ActionMatrix) -> Result<Self, CommandMapError> {
        let json = serde_json::to_vec(&spec).expect("a command map spec serializes");
        Self::from_canonical_json_bytes(&json, matrix)
    }

    /// Test/fixture constructor from raw canonical JSON bytes (for testing per-form drop behavior
    /// with unknown future fields/kinds/guards).
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn from_json_for_tests(
        json: &[u8],
        matrix: &ActionMatrix,
    ) -> Result<Self, CommandMapError> {
        Self::from_canonical_json_bytes(json, matrix)
    }

    /// Looks up all compiled forms for an exact command basename.
    pub(crate) fn forms_for(&self, cmd0: &str) -> Option<&[CompiledForm]> {
        self.forms_by_command.get(cmd0).map(Vec::as_slice)
    }

    /// Distinct canonical matrix `action_id`s that have at least one valid shell form in this
    /// command map.
    pub fn action_ids(&self) -> BTreeSet<String> {
        self.forms_by_command
            .values()
            .flat_map(|forms| forms.iter().map(|f| f.action_id.clone()))
            .collect()
    }

    /// Matches a normalized segment `argv` against this map using `host` for typed arg & guard
    /// validation. Returns the first matching form (in declaration order) or the most specific
    /// rejection reason for [`CommandShape`].
    pub(crate) fn match_segment(
        &self,
        cmd0: &str,
        argv: &[String],
        host: &dyn FormValidationHost,
    ) -> SegmentMapOutcome {
        if self.is_empty() {
            return SegmentMapOutcome::Rejected(MapRejectionReason::MapEmpty);
        }
        let Some(forms) = self.forms_for(cmd0) else {
            return SegmentMapOutcome::Rejected(MapRejectionReason::UnmappedCommand);
        };

        let mut best_rejection = MapRejectionReason::UnmappedSubcommand;
        let mut subcommand_matched_any = false;

        for form in forms {
            match match_compiled_form(form, argv, host) {
                Ok(hit) => return SegmentMapOutcome::Matched(hit),
                Err(reason) => {
                    if reason != MapRejectionReason::UnmappedSubcommand {
                        subcommand_matched_any = true;
                        best_rejection = more_specific_rejection(best_rejection, reason);
                    } else if !subcommand_matched_any {
                        best_rejection = MapRejectionReason::UnmappedSubcommand;
                    }
                }
            }
        }
        // A use of an exact program no form names is not a rejected form of it.
        if self.exact_programs.contains(cmd0) {
            return SegmentMapOutcome::Rejected(MapRejectionReason::UnmappedSubcommand);
        }
        SegmentMapOutcome::Rejected(best_rejection)
    }

    /// The index after the [`OutputFlagsSpec`] flags of the program at `words[at]` (`at + 1`
    /// when it takes none there). Any word that is not one of them ends them.
    pub fn output_flags_end<S: AsRef<str>>(&self, words: &[S], at: usize) -> usize {
        let Some(word) = words.get(at).map(AsRef::as_ref) else {
            return at;
        };
        let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let mut end = at + 1;
        let Some(spec) = self.output_flags.iter().find(|o| o.program == base) else {
            return end;
        };
        let value_ok = |name: &str, value: &str| {
            spec.valued
                .iter()
                .any(|v| v.name == name && v.values.iter().any(|x| x == value))
        };
        while let Some(flag) = words.get(end).map(AsRef::as_ref) {
            if spec.plain.iter().any(|p| p == flag)
                || flag.split_once('=').is_some_and(|(n, v)| value_ok(n, v))
            {
                end += 1;
            } else if words
                .get(end + 1)
                .is_some_and(|v| !flag.contains('=') && value_ok(flag, v.as_ref()))
            {
                end += 2;
            } else {
                break;
            }
        }
        end
    }

    /// What the launcher at `words[at]` runs ([`LauncherSpec`]): its output flags, its
    /// subcommand and its own flags off, up to `--` or the first other word. A package
    /// spec with a version (`pkg@1.0`) is always fetched.
    pub fn launched<S: AsRef<str>>(&self, words: &[S], at: usize) -> Launched {
        let Some(word) = words.get(at).map(AsRef::as_ref) else {
            return Launched::NotLauncher;
        };
        // The program's name: its file name, out of any quotes a caller wrote it back in
        // (`'C:\nodejs\npx.cmd'`), in lower case and without a Windows ending the map lists.
        let file = word
            .trim_matches(['\'', '"'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(word)
            .trim_matches(['\'', '"'])
            .to_ascii_lowercase();
        let base = self
            .launcher_suffixes
            .iter()
            .find_map(|s| file.strip_suffix(s.as_str()))
            .unwrap_or(file.as_str());
        let mut j = self.output_flags_end(words, at);
        let next = words.get(j).map(AsRef::as_ref);
        let Some(spec) = self.launchers.iter().find(|l| {
            l.program == base && l.subcommand.as_deref().is_none_or(|sub| next == Some(sub))
        }) else {
            return Launched::NotLauncher;
        };
        if spec.subcommand.is_some() {
            j += 1;
        }
        let listed = |list: &[String], f: &str| list.iter().any(|x| x == f);
        let (mut offline, mut fetch_flag, mut double_dash) = (false, false, false);
        while let Some(flag) = words
            .get(j)
            .map(AsRef::as_ref)
            .filter(|f| f.starts_with('-'))
        {
            j += 1;
            if flag == "--" {
                double_dash = true;
                break;
            }
            if listed(&spec.offline_flags, flag) {
                offline = true;
            } else if listed(&spec.fetch_flags, flag) {
                fetch_flag = true;
            } else if !listed(&spec.flags, flag) {
                return Launched::Hidden;
            }
        }
        let offline = offline && !fetch_flag && (double_dash || !spec.offline_needs_double_dash);
        let fetches = match spec.fetch {
            LauncherFetch::Never => false,
            LauncherFetch::UnlessOffline => !offline,
            LauncherFetch::Always => true,
        } || words.get(j).is_some_and(|cmd| cmd.as_ref().contains('@'));
        Launched::Runs { at: j, fetches }
    }

    /// Whether `argv0`, a program run by a path, is one of the map's
    /// [`CommandMapSpec::project_wrappers`] (`./gradlew`).
    pub fn is_project_wrapper(&self, argv0: &str) -> bool {
        self.project_wrappers.iter().any(|w| w == argv0)
    }

    /// What the value of `name` must be, when it is one of the map's
    /// [`CommandMapSpec::app_env`] names.
    pub fn app_env(&self, name: &str) -> Option<AppEnvValue> {
        self.app_env
            .iter()
            .find(|e| e.names.iter().any(|n| n == name))
            .map(|e| e.value)
    }

    /// The map's [`CommandMapSpec::dependency_bins`].
    pub fn dependency_bins(&self) -> &[DependencyBinSpec] {
        &self.dependency_bins
    }

    /// `file`, a program's file name, without a Windows ending the map lists
    /// ([`CommandMapSpec::launcher_suffixes`]), in any case (`vitest.CMD` is `vitest`).
    pub fn without_launcher_suffix<'a>(&self, file: &'a str) -> &'a str {
        let lower = file.to_ascii_lowercase();
        self.launcher_suffixes
            .iter()
            .find(|s| lower.ends_with(s.as_str()) && lower.len() > s.len())
            .map_or(file, |s| &file[..file.len() - s.len()])
    }

    /// Whether `path` passes through one of the map's [`CommandMapSpec::dependency_folders`]
    /// (`node_modules/.bin/vitest`, `packages/a/node_modules/x/run.sh`,
    /// `vendor/bundle/ruby/bin/rake`), compared segment by segment in any case.
    pub fn in_dependency_folder(&self, path: &std::path::Path) -> bool {
        let segs: Vec<String> = path
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        self.dependency_folders
            .iter()
            .filter(|f| !f.is_empty())
            .any(|f| segs.windows(f.len()).any(|w| w == f.as_slice()))
    }
}

fn rejection_rank(r: MapRejectionReason) -> u8 {
    match r {
        MapRejectionReason::UnmappedSubcommand => 1,
        MapRejectionReason::DoubleDashDisallowed => 2,
        MapRejectionReason::UnlistedOption => 3,
        MapRejectionReason::ArityMismatch => 4,
        MapRejectionReason::MissingRequiredOption => 5,
        MapRejectionReason::PositionalCountMismatch => 6,
        MapRejectionReason::PositionalKindFailed => 7,
        MapRejectionReason::GuardFailed => 8,
        MapRejectionReason::WhenFactFailed => 9,
        _ => 0,
    }
}

fn more_specific_rejection(a: MapRejectionReason, b: MapRejectionReason) -> MapRejectionReason {
    if rejection_rank(b) >= rejection_rank(a) {
        b
    } else {
        a
    }
}

fn match_compiled_form(
    form: &CompiledForm,
    argv: &[String],
    host: &dyn FormValidationHost,
) -> Result<FormMatchSuccess, MapRejectionReason> {
    // 1. Check subcommand tokens (0..=2 literal tokens right after argv[0]).
    let rest_start = 1 + form.subcommand.len();
    if argv.len() < rest_start {
        return Err(MapRejectionReason::UnmappedSubcommand);
    }
    for (idx, expected) in form.subcommand.iter().enumerate() {
        if argv[1 + idx] != *expected {
            return Err(MapRejectionReason::UnmappedSubcommand);
        }
    }

    // 2. Scan options and split positionals across `--`.
    let mut seen_options: HashSet<&str> = HashSet::new();
    let mut dynamic_guards: Vec<FormGuard> = Vec::new();
    let mut pre_dd_pos: Vec<&str> = Vec::new();
    let mut post_dd_pos: Vec<&str> = Vec::new();
    let mut saw_double_dash = false;
    let mut saw_positional = false;

    let mut i = rest_start;
    while i < argv.len() {
        let tok = argv[i].as_str();
        if saw_double_dash {
            post_dd_pos.push(tok);
            i += 1;
            continue;
        }
        if tok == "--" {
            if form.double_dash == DoubleDashPolicy::Forbidden {
                return Err(MapRejectionReason::DoubleDashDisallowed);
            }
            saw_double_dash = true;
            i += 1;
            continue;
        }

        // `---` and longer runs of dashes (`echo ----`) name no option of any program: text.
        let treat_as_option = tok.starts_with('-')
            && tok != "-"
            && !tok.starts_with("---")
            && (!saw_positional || form.options_after_positionals);

        if !treat_as_option {
            saw_positional = true;
            pre_dd_pos.push(tok);
            i += 1;
            continue;
        }

        // Long option `--name` or `--name=val`, or single-dash multi-char option (`-name`, `-type`).
        if tok.starts_with("--") {
            if let Some((name, val)) = tok.split_once('=') {
                let Some(opt) = form.long_options.get(name) else {
                    return Err(MapRejectionReason::UnlistedOption);
                };
                match opt.arity {
                    OptionArity::Flag | OptionArity::SeparateOnly => {
                        return Err(MapRejectionReason::ArityMismatch)
                    }
                    OptionArity::AttachedOnly
                    | OptionArity::OptionalAttached
                    | OptionArity::SeparateOrAttached => {
                        let Some(ref vk) = opt.value_kind else {
                            return Err(MapRejectionReason::ArityMismatch);
                        };
                        if !host.validate_arg(vk, val, form.read_only) {
                            return Err(MapRejectionReason::PositionalKindFailed);
                        }
                        seen_options.insert(opt.canonical_name.as_str());
                        dynamic_guards.extend(opt.adds_guards.iter().copied());
                    }
                }
                i += 1;
                continue;
            }
            let Some(opt) = form.long_options.get(tok) else {
                return Err(MapRejectionReason::UnlistedOption);
            };
            match opt.arity {
                OptionArity::Flag | OptionArity::OptionalAttached => {
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    i += 1;
                }
                OptionArity::AttachedOnly => return Err(MapRejectionReason::ArityMismatch),
                OptionArity::SeparateOrAttached | OptionArity::SeparateOnly => {
                    let Some(val) = argv.get(i + 1).map(String::as_str) else {
                        return Err(MapRejectionReason::ArityMismatch);
                    };
                    let Some(ref vk) = opt.value_kind else {
                        return Err(MapRejectionReason::ArityMismatch);
                    };
                    if !host.validate_arg(vk, val, form.read_only) {
                        return Err(MapRejectionReason::PositionalKindFailed);
                    }
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    i += 2;
                }
            }
            continue;
        }

        // Exact single-dash multi-char option (e.g. `find`'s `-name`, `-maxdepth`, `-type`).
        if tok.len() > 2 {
            if let Some(opt) = form.long_options.get(tok) {
                match opt.arity {
                    OptionArity::Flag | OptionArity::OptionalAttached => {
                        seen_options.insert(opt.canonical_name.as_str());
                        dynamic_guards.extend(opt.adds_guards.iter().copied());
                        i += 1;
                    }
                    OptionArity::AttachedOnly => return Err(MapRejectionReason::ArityMismatch),
                    OptionArity::SeparateOrAttached | OptionArity::SeparateOnly => {
                        let Some(val) = argv.get(i + 1).map(String::as_str) else {
                            return Err(MapRejectionReason::ArityMismatch);
                        };
                        let Some(ref vk) = opt.value_kind else {
                            return Err(MapRejectionReason::ArityMismatch);
                        };
                        if !host.validate_arg(vk, val, form.read_only) {
                            return Err(MapRejectionReason::PositionalKindFailed);
                        }
                        seen_options.insert(opt.canonical_name.as_str());
                        dynamic_guards.extend(opt.adds_guards.iter().copied());
                        i += 2;
                    }
                }
                continue;
            }
        }

        // Short numeric flag (`-5`, `-20`).
        let body = &tok[1..];
        if form.short_numeric_flag && !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit()) {
            i += 1;
            continue;
        }

        // Single-char short option (`-x`) or short cluster (`-lahtr`, `-n5`, `-s5`, `-uno`).
        let mut chars = body.char_indices().peekable();
        let Some((_, first_ch)) = chars.next() else {
            return Err(MapRejectionReason::UnlistedOption);
        };

        if body.len() == first_ch.len_utf8() {
            // Exact single-char short option `-x`.
            let Some(opt) = form.short_options.get(&first_ch) else {
                return Err(MapRejectionReason::UnlistedOption);
            };
            match opt.arity {
                OptionArity::Flag | OptionArity::OptionalAttached => {
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    i += 1;
                }
                OptionArity::AttachedOnly => return Err(MapRejectionReason::ArityMismatch),
                OptionArity::SeparateOrAttached | OptionArity::SeparateOnly => {
                    let Some(val) = argv.get(i + 1).map(String::as_str) else {
                        return Err(MapRejectionReason::ArityMismatch);
                    };
                    let Some(ref vk) = opt.value_kind else {
                        return Err(MapRejectionReason::ArityMismatch);
                    };
                    if !host.validate_arg(vk, val, form.read_only) {
                        return Err(MapRejectionReason::PositionalKindFailed);
                    }
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    i += 2;
                }
            }
            continue;
        }

        // Multi-char single-dash token: either attached value on first short option (`-n5`, `-uno`)
        // or a short-flag cluster (`-lahtr`, `-s5`, `-rn`).
        if let Some(opt) = form.short_options.get(&first_ch) {
            if matches!(
                opt.arity,
                OptionArity::AttachedOnly
                    | OptionArity::OptionalAttached
                    | OptionArity::SeparateOrAttached
            ) {
                let attached = &body[first_ch.len_utf8()..];
                let Some(ref vk) = opt.value_kind else {
                    return Err(MapRejectionReason::ArityMismatch);
                };
                if !host.validate_arg(vk, attached, form.read_only) {
                    return Err(MapRejectionReason::PositionalKindFailed);
                }
                seen_options.insert(opt.canonical_name.as_str());
                dynamic_guards.extend(opt.adds_guards.iter().copied());
                i += 1;
                continue;
            }
        }

        if !form.allow_short_clusters {
            return Err(MapRejectionReason::UnlistedOption);
        }

        // Walk cluster characters: only `Flag` chars allowed, plus optional trailing numeric run
        // (when `short_numeric_flag` is true, e.g. `git reflog -s5`) or a single `cluster_tail`
        // `SeparateOrAttached` option at the end.
        let mut consumed_next = false;
        let mut cur_idx = 0usize;
        while cur_idx < body.len() {
            let rem = &body[cur_idx..];
            if cur_idx > 0 && form.short_numeric_flag && rem.bytes().all(|b| b.is_ascii_digit()) {
                break;
            }
            let ch = rem
                .chars()
                .next()
                .ok_or(MapRejectionReason::UnlistedOption)?;
            let mut next_idx = cur_idx + ch.len_utf8();
            if ch == '0' && form.octal_zero_flag {
                // `-0[0-7]*`: the record separator's octal value is part of the flag.
                next_idx += body[next_idx..]
                    .bytes()
                    .take_while(|b| (b'0'..=b'7').contains(b))
                    .count();
            }
            let Some(opt) = form.short_options.get(&ch) else {
                return Err(MapRejectionReason::UnlistedOption);
            };
            match opt.arity {
                OptionArity::Flag => {
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    cur_idx = next_idx;
                }
                OptionArity::SeparateOrAttached if opt.cluster_tail => {
                    let tail = &body[next_idx..];
                    let Some(ref vk) = opt.value_kind else {
                        return Err(MapRejectionReason::ArityMismatch);
                    };
                    if tail.is_empty() {
                        let Some(val) = argv.get(i + 1).map(String::as_str) else {
                            return Err(MapRejectionReason::ArityMismatch);
                        };
                        if !host.validate_arg(vk, val, form.read_only) {
                            return Err(MapRejectionReason::PositionalKindFailed);
                        }
                        consumed_next = true;
                    } else if !host.validate_arg(vk, tail, form.read_only) {
                        return Err(MapRejectionReason::PositionalKindFailed);
                    }
                    seen_options.insert(opt.canonical_name.as_str());
                    dynamic_guards.extend(opt.adds_guards.iter().copied());
                    break;
                }
                _ => return Err(MapRejectionReason::ArityMismatch),
            }
        }
        i += if consumed_next { 2 } else { 1 };
    }

    if form.double_dash == DoubleDashPolicy::Required && !saw_double_dash {
        return Err(MapRejectionReason::DoubleDashDisallowed);
    }

    // 3. Check `required_any_option` and `required_all_options`.
    if !form.required_any_option.is_empty()
        && !form
            .required_any_option
            .iter()
            .any(|req| seen_options.contains(req.as_str()))
    {
        return Err(MapRejectionReason::MissingRequiredOption);
    }
    if !form
        .required_all_options
        .iter()
        .all(|req| seen_options.contains(req.as_str()))
    {
        return Err(MapRejectionReason::MissingRequiredOption);
    }

    // 4. Validate positionals against declared `PositionalsSpec`.
    let all_pos: Vec<&str> = if !form.positionals.any.is_empty() {
        let mut combined = Vec::with_capacity(pre_dd_pos.len() + post_dd_pos.len());
        combined.extend_from_slice(&pre_dd_pos);
        combined.extend_from_slice(&post_dd_pos);
        match_positional_slots(&form.positionals.any, &combined, host, form.read_only)?;
        combined
    } else {
        match_positional_slots(&form.positionals.pre_dd, &pre_dd_pos, host, form.read_only)?;
        match_positional_slots(
            &form.positionals.post_dd,
            &post_dd_pos,
            host,
            form.read_only,
        )?;
        let mut combined = Vec::with_capacity(pre_dd_pos.len() + post_dd_pos.len());
        combined.extend_from_slice(&pre_dd_pos);
        combined.extend_from_slice(&post_dd_pos);
        combined
    };

    // 5. Evaluate form guards (static + option-added).
    for guard in form.guards.iter().chain(dynamic_guards.iter()) {
        if !host.check_guard(*guard, argv, &all_pos, form.read_only) {
            return Err(if form.guards_step_aside {
                MapRejectionReason::GuardSteppedAside
            } else {
                MapRejectionReason::GuardFailed
            });
        }
    }

    // 6. Evaluate matrix `when` facts on `form.action_id`.
    if !host.check_action_when(&form.action_id, form.read_only) {
        return Err(MapRejectionReason::WhenFactFailed);
    }

    Ok(FormMatchSuccess {
        form_id: form.id.clone(),
        action_id: form.action_id.clone(),
        min_level: form.min_level,
    })
}

/// Deterministic, bounded slot matching for positional arguments (`Exact`, `Optional`,
/// `ZeroOrMore`, `OneOrMore`).
fn match_positional_slots(
    slots: &[PositionalSlotSpec],
    args: &[&str],
    host: &dyn FormValidationHost,
    read_only: bool,
) -> Result<(), MapRejectionReason> {
    if slots.is_empty() {
        return if args.is_empty() {
            Ok(())
        } else {
            Err(MapRejectionReason::PositionalCountMismatch)
        };
    }

    // Fast path for the common single-slot case (O(n), zero backtracking).
    if slots.len() == 1 {
        let slot = &slots[0];
        let count_ok = match slot.repeat {
            PositionalRepeat::Exact { count } => args.len() == usize::from(count),
            PositionalRepeat::Optional => args.len() <= 1,
            PositionalRepeat::ZeroOrMore => true,
            PositionalRepeat::OneOrMore => !args.is_empty(),
        };
        if !count_ok {
            return Err(MapRejectionReason::PositionalCountMismatch);
        }
        for arg in args {
            if !host.validate_arg(&slot.kind, arg, read_only) {
                return Err(MapRejectionReason::PositionalKindFailed);
            }
        }
        return Ok(());
    }

    // Precompute minimum required arguments for slots[si + 1..].
    let mut min_after = vec![0usize; slots.len()];
    for i in (0..slots.len().saturating_sub(1)).rev() {
        let next_min = match slots[i + 1].repeat {
            PositionalRepeat::Exact { count } => usize::from(count),
            PositionalRepeat::OneOrMore => 1,
            PositionalRepeat::Optional | PositionalRepeat::ZeroOrMore => 0,
        };
        min_after[i] = min_after[i + 1] + next_min;
    }

    // Multi-slot bounded DP/recursion (forms have at most a handful of slots).
    #[allow(clippy::too_many_arguments)]
    fn rec(
        slots: &[PositionalSlotSpec],
        min_after: &[usize],
        args: &[&str],
        si: usize,
        ai: usize,
        host: &dyn FormValidationHost,
        read_only: bool,
        saw_kind_fail: &mut bool,
    ) -> bool {
        if si == slots.len() {
            return ai == args.len();
        }
        let slot = &slots[si];
        let remaining = args.len() - ai;
        let after_min = min_after[si];
        let (min_take, max_take) = match slot.repeat {
            PositionalRepeat::Exact { count } => {
                let c = usize::from(count);
                if remaining < c + after_min {
                    return false;
                }
                (c, c)
            }
            PositionalRepeat::Optional => {
                if remaining < after_min {
                    return false;
                }
                if remaining > after_min {
                    // Positional order: an optional slot must consume an available argument rather
                    // than skipping a failing token so a later optional/variadic slot accepts it.
                    (1, 1)
                } else {
                    (0, 0)
                }
            }
            PositionalRepeat::ZeroOrMore => {
                if remaining < after_min {
                    return false;
                }
                (0, remaining - after_min)
            }
            PositionalRepeat::OneOrMore => {
                if remaining < 1 + after_min {
                    return false;
                }
                (1, remaining - after_min)
            }
        };

        // Pre-validate prefix up to max_take (greedy/bounded: stop at first invalid arg for this slot).
        let mut valid_up_to = 0usize;
        while valid_up_to < max_take {
            if host.validate_arg(&slot.kind, args[ai + valid_up_to], read_only) {
                valid_up_to += 1;
            } else {
                *saw_kind_fail = true;
                break;
            }
        }
        if valid_up_to < min_take {
            return false;
        }
        for take in min_take..=valid_up_to {
            if rec(
                slots,
                min_after,
                args,
                si + 1,
                ai + take,
                host,
                read_only,
                saw_kind_fail,
            ) {
                return true;
            }
        }
        false
    }

    let mut saw_kind_fail = false;
    if rec(
        slots,
        &min_after,
        args,
        0,
        0,
        host,
        read_only,
        &mut saw_kind_fail,
    ) {
        Ok(())
    } else if saw_kind_fail {
        Err(MapRejectionReason::PositionalKindFailed)
    } else {
        Err(MapRejectionReason::PositionalCountMismatch)
    }
}

#[cfg(test)]
mod inert_env_tests {
    use super::{env_name_is_inert, inert_env_assignment};

    /// Only a name no runtime, loader, shell or tool reads is inert (`export` of it is a read).
    #[test]
    fn a_name_a_loader_runtime_or_tool_reads_is_never_inert() {
        for name in ["RUN_ID", "DEBUG_NODE_RETRIES", "GRIDCALC_MODE", "A1"] {
            assert!(env_name_is_inert(name), "{name}");
        }
        for name in [
            "GLIBC_TUNABLES",
            "MALLOC_CONF",
            "MALLOC_ARENA_MAX",
            "ELECTRON_RUN_AS_NODE",
            "BZIP2",
            "BZIP",
            "LOCALDOMAIN",
            "EXINIT",
            "VIMINIT",
            "GZIP",
            "NETRC",
            "R_ENVIRON",
            "XZ_OPT",
            "ZIPOPT",
            "UNZIPOPT",
            "_RLD_LIST",
            "_JAVA_OPTIONS",
            "_",
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "PATH",
            "HTTPS_PROXY",
            "lower",
            "1ABC",
        ] {
            assert!(!env_name_is_inert(name), "{name}");
            assert!(!inert_env_assignment(&format!("{name}=x")), "{name}");
        }
    }
}

#[cfg(test)]
mod example_env_tests {
    use super::CommandMap;

    /// The map's own examples are read for no shell: a name set in this process's environment
    /// does not make `read -r line` stop matching its form. Before, the `read.line` form's
    /// `match` example failed its check with `line` set, and the built-in map dropped the form.
    /// Runs in a child with the names set, so no other test sees them.
    #[test]
    #[allow(clippy::disallowed_types)]
    fn the_builtin_map_loads_with_its_example_names_set_in_the_environment() {
        const NAME: &str = "matrix::command_map::example_env_tests::the_builtin_map_loads_with_its_example_names_set_in_the_environment";
        const CHILD: &str = "TAMMA_TEST_MAP_EXAMPLE_ENV_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert!(std::env::var_os("line").is_some());
            let map = CommandMap::builtin(crate::matrix::shipped_matrix())
                .expect("the built-in map loads with `line` and `T` set");
            assert!(
                map.dropped_forms().is_empty(),
                "forms dropped with `line` and `T` set: {:?}",
                map.dropped_forms()
            );
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(CHILD, "1")
            .env("line", "/etc/passwd")
            .env("T", "/etc")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && log.contains("1 passed"), "{log}");
    }
}
