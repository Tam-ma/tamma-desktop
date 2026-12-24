//! Test-only fixture command map for everyday developer commands.
//!
//! Strictly gated behind `#[cfg(any(test, feature = "test-fixtures"))]`: production release builds
//! contain **zero** command-map lowering entries and **zero** test signing keys.
//!
//! Intentionally omits `git add`, `git commit`, and `git push` (deferred pending the git commit /
//! push hygiene workflow) and defaults `allow_s1_git_commit_push_chain` to `false`.

use crate::matrix::{
    ActionMatrix, ArgKind, CommandFormSpec, CommandMap, CommandMapSpec, DoubleDashPolicy,
    FormExamples, FormGuard, OptionArity, OptionDefSpec, PositionalRepeat, PositionalSlotSpec,
    PositionalsSpec, COMMAND_MAP_SCHEMA_VERSION,
};

fn s(vals: &[&str]) -> Vec<String> {
    vals.iter().map(|v| (*v).to_owned()).collect()
}

fn flag(names: &[&str]) -> OptionDefSpec {
    OptionDefSpec {
        names: s(names),
        arity: OptionArity::Flag,
        value_kind: None,
        adds_guards: Vec::new(),
        cluster_tail: false,
    }
}

fn flag_guard(names: &[&str], guards: &[FormGuard]) -> OptionDefSpec {
    OptionDefSpec {
        names: s(names),
        arity: OptionArity::Flag,
        value_kind: None,
        adds_guards: guards.to_vec(),
        cluster_tail: false,
    }
}

fn attached(names: &[&str], kind: ArgKind) -> OptionDefSpec {
    OptionDefSpec {
        names: s(names),
        arity: OptionArity::AttachedOnly,
        value_kind: Some(kind),
        adds_guards: Vec::new(),
        cluster_tail: false,
    }
}

fn opt_attached(names: &[&str], kind: ArgKind) -> OptionDefSpec {
    OptionDefSpec {
        names: s(names),
        arity: OptionArity::OptionalAttached,
        value_kind: Some(kind),
        adds_guards: Vec::new(),
        cluster_tail: false,
    }
}

fn sep_or_attached(names: &[&str], kind: ArgKind, cluster_tail: bool) -> OptionDefSpec {
    OptionDefSpec {
        names: s(names),
        arity: OptionArity::SeparateOrAttached,
        value_kind: Some(kind),
        adds_guards: Vec::new(),
        cluster_tail,
    }
}

fn slot(kind: ArgKind, repeat: PositionalRepeat) -> PositionalSlotSpec {
    PositionalSlotSpec { kind, repeat }
}

fn base_form(id: &str, command: &str, subcommand: &[&str], action_id: &str) -> CommandFormSpec {
    CommandFormSpec {
        id: id.to_owned(),
        command: command.to_owned(),
        subcommand: s(subcommand),
        action_id: action_id.to_owned(),
        min_level: None,
        allow_short_clusters: false,
        guards_step_aside: false,
        short_numeric_flag: false,
        octal_zero_flag: false,
        options_after_positionals: true,
        required_any_option: Vec::new(),
        required_all_options: Vec::new(),
        options: Vec::new(),
        double_dash: DoubleDashPolicy::Optional,
        positionals: PositionalsSpec::default(),
        guards: Vec::new(),
        verb: Vec::new(),
        where_: Vec::new(),
        examples: FormExamples::default(),
    }
}

fn git_log_common_options() -> Vec<OptionDefSpec> {
    vec![
        flag(&[
            "-s",
            "--no-patch",
            "-g",
            "--walk-reflogs",
            "--oneline",
            "--graph",
            "--no-decorate",
            "--all",
            "--name-only",
            "--name-status",
            "--shortstat",
            "--numstat",
            "--no-merges",
            "--merges",
            "--first-parent",
            "--reverse",
            "--follow",
            "--no-follow",
            "--no-color",
            "--abbrev-commit",
            "--no-abbrev-commit",
            "--tags",
            "--remotes",
            "--topo-order",
            "--date-order",
            "--help",
        ]),
        opt_attached(
            &["--pretty", "--decorate", "--stat", "--color", "--branches"],
            ArgKind::NonEmptyText,
        ),
        attached(&["--format"], ArgKind::NonEmptyText),
        sep_or_attached(&["-n"], ArgKind::PositiveInt, true),
        sep_or_attached(&["--max-count"], ArgKind::PositiveInt, false),
        sep_or_attached(
            &[
                "--author", "--since", "--until", "--after", "--before", "--date",
            ],
            ArgKind::NonEmptyText,
            false,
        ),
    ]
}

fn rg_common_options() -> Vec<OptionDefSpec> {
    vec![
        flag(&[
            "-n",
            "-N",
            "-i",
            "-S",
            "-s",
            "-w",
            "-F",
            "-v",
            "-c",
            "-l",
            "-H",
            "-I",
            "-q",
            "-o",
            "-p",
            "-a",
            "--line-number",
            "--no-line-number",
            "--ignore-case",
            "--smart-case",
            "--case-sensitive",
            "--word-regexp",
            "--fixed-strings",
            "--invert-match",
            "--count",
            "--files-with-matches",
            "--files-without-match",
            "--quiet",
            "--only-matching",
            "--no-heading",
            "--heading",
            "--json",
            "--vimgrep",
            "--stats",
            "--no-filename",
            "--with-filename",
        ]),
        opt_attached(&["--color"], ArgKind::NonEmptyText),
        sep_or_attached(&["-A", "-B", "-C", "-m"], ArgKind::Int, true),
        sep_or_attached(
            &[
                "--after-context",
                "--before-context",
                "--context",
                "--max-count",
                "--max-depth",
            ],
            ArgKind::Int,
            false,
        ),
        sep_or_attached(&["-t", "-T"], ArgKind::NonEmptyText, true),
        sep_or_attached(&["--type", "--type-not"], ArgKind::NonEmptyText, false),
    ]
}

fn grep_common_options() -> Vec<OptionDefSpec> {
    vec![
        flag(&[
            "-n",
            "-H",
            "-h",
            "-i",
            "-w",
            "-x",
            "-v",
            "-c",
            "-l",
            "-L",
            "-q",
            "-o",
            "-E",
            "-F",
            "-G",
            "-P",
            "-s",
            "-I",
            "-a",
            "-b",
            "--line-number",
            "--ignore-case",
            "--word-regexp",
            "--invert-match",
            "--count",
            "--files-with-matches",
            "--quiet",
            "--only-matching",
            "--extended-regexp",
            "--fixed-strings",
        ]),
        flag_guard(
            &["-r", "--recursive"],
            &[FormGuard::RejectRecursiveSecretWalk],
        ),
        flag_guard(
            &["-R", "--dereference-recursive"],
            &[
                FormGuard::RejectRecursiveSecretWalk,
                FormGuard::RejectRecursiveSymlinkEscape,
            ],
        ),
        opt_attached(&["--color"], ArgKind::NonEmptyText),
        sep_or_attached(&["-A", "-B", "-C", "-m"], ArgKind::Int, true),
        sep_or_attached(
            &[
                "--after-context",
                "--before-context",
                "--context",
                "--max-count",
            ],
            ArgKind::Int,
            false,
        ),
    ]
}

fn git_blame_common_options() -> Vec<OptionDefSpec> {
    vec![
        flag(&[
            "-s",
            "-l",
            "-t",
            "-e",
            "-f",
            "-n",
            "-w",
            "-p",
            "--porcelain",
            "--line-porcelain",
            "--incremental",
            "--show-email",
            "--show-name",
            "--show-number",
            "--show-stats",
            "--root",
            "--color-lines",
            "--color-by-age",
        ]),
        opt_attached(&["-C", "-M", "--abbrev"], ArgKind::PositiveInt),
        sep_or_attached(&["-L"], ArgKind::NonEmptyText, false),
        sep_or_attached(&["--date"], ArgKind::NonEmptyText, false),
    ]
}

/// Returns the canonical JSON spec for the initial everyday fixture map.
///
/// Includes everyday dev commands plus all round-15 over-raises (`git reflog -5`, `git reflog -s5`,
/// `git log -g --oneline`, `git config --local --no-includes -l`, default `rg foo` dotfile rule),
/// and intentionally excludes `git add` / `git commit` / `git push` (with the S1 exception off).
pub fn everyday_fixture_spec() -> CommandMapSpec {
    let mut forms = Vec::new();

    // --- FS reads (fs.read = 1) ---
    {
        let mut f = base_form("ls.read", "ls", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&[
                "-l",
                "-a",
                "-A",
                "-h",
                "-t",
                "-r",
                "-S",
                "-1",
                "-d",
                "-F",
                "-p",
                "-G",
                "-C",
                "-m",
                "-i",
                "-s",
                "-X",
                "-v",
                "-U",
                "-f",
                "-q",
                "--all",
                "--almost-all",
                "--human-readable",
                "--reverse",
                "--directory",
                "--classify",
                "--group-directories-first",
                "--no-group",
                "--full-time",
            ]),
            flag_guard(
                &["-R", "--recursive"],
                &[FormGuard::RejectRecursiveSecretWalk],
            ),
            opt_attached(&["--color"], ArgKind::NonEmptyText),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("cat.read", "cat", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![flag(&[
            "-n", "-b", "-s", "-E", "-T", "-A", "-v", "-e", "-t", "-u",
        ])];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("head.read", "head", &[], "fs.read");
        f.allow_short_clusters = true;
        f.short_numeric_flag = true;
        f.options = vec![
            flag(&["-q", "-v", "-z"]),
            sep_or_attached(&["-n", "-c"], ArgKind::PositiveInt, true),
            sep_or_attached(&["--lines", "--bytes"], ArgKind::PositiveInt, false),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("tail.read", "tail", &[], "fs.read");
        f.allow_short_clusters = true;
        f.short_numeric_flag = true;
        f.options = vec![
            flag(&["-q", "-v", "-z", "-r"]),
            sep_or_attached(&["-n", "-c"], ArgKind::NonEmptyText, true),
            sep_or_attached(&["--lines", "--bytes"], ArgKind::NonEmptyText, false),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("wc.read", "wc", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![flag(&[
            "-l",
            "-w",
            "-c",
            "-m",
            "-L",
            "--lines",
            "--words",
            "--bytes",
            "--chars",
            "--max-line-length",
        ])];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("pwd.read", "pwd", &[], "fs.read");
        f.options = vec![flag(&["-L", "-P"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        forms.push(f);
    }
    {
        let mut f = base_form("stat.read", "stat", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&["-s", "-x", "-t"]),
            sep_or_attached(&["-f", "-c"], ArgKind::NonEmptyText, false),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::OneOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("file.read", "file", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![flag(&[
            "-b",
            "-i",
            "-I",
            "-z",
            "-s",
            "--brief",
            "--mime",
            "--mime-type",
            "--mime-encoding",
        ])];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::OneOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("echo.read", "echo", &[], "fs.read");
        f.options_after_positionals = false;
        f.options = vec![flag(&["-n", "-e", "-E"])];
        f.positionals.any = vec![slot(ArgKind::NonEmptyText, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("printf.read", "printf", &[], "fs.read");
        f.options_after_positionals = false;
        f.double_dash = DoubleDashPolicy::Optional;
        f.positionals.any = vec![slot(ArgKind::NonEmptyText, PositionalRepeat::OneOrMore)];
        forms.push(f);
    }
    for (id, cmd) in [
        ("true.noop", "true"),
        ("false.noop", "false"),
        ("colon.noop", ":"),
    ] {
        let mut f = base_form(id, cmd, &[], "fs.read");
        f.double_dash = DoubleDashPolicy::Forbidden;
        forms.push(f);
    }
    {
        let mut f = base_form("sort.read", "sort", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&[
                "-r",
                "-n",
                "-u",
                "-f",
                "-b",
                "-d",
                "-g",
                "-h",
                "-M",
                "-R",
                "-V",
                "-c",
                "-C",
                "-s",
                "-z",
                "--reverse",
                "--numeric-sort",
                "--unique",
                "--ignore-case",
                "--human-numeric-sort",
                "--version-sort",
            ]),
            sep_or_attached(&["-k", "-t"], ArgKind::NonEmptyText, true),
            sep_or_attached(
                &["--key", "--field-separator"],
                ArgKind::NonEmptyText,
                false,
            ),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        // At most ONE file positional: `uniq IN OUT` writes to OUT and must NOT match.
        let mut f = base_form("uniq.read", "uniq", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&[
                "-c",
                "-d",
                "-D",
                "-u",
                "-i",
                "-z",
                "--count",
                "--repeated",
                "--unique",
                "--ignore-case",
            ]),
            sep_or_attached(&["-f", "-s", "-w"], ArgKind::Int, true),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::Optional)];
        forms.push(f);
    }
    {
        let mut f = base_form("cut.read", "cut", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&["-s", "-z", "--only-delimited"]),
            sep_or_attached(&["-f", "-b", "-c", "-d"], ArgKind::NonEmptyText, true),
            sep_or_attached(
                &[
                    "--fields",
                    "--bytes",
                    "--characters",
                    "--delimiter",
                    "--output-delimiter",
                ],
                ArgKind::NonEmptyText,
                false,
            ),
        ];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("tr.pipe", "tr", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = vec![flag(&["-c", "-C", "-d", "-s", "-t"])];
        f.positionals.any = vec![slot(ArgKind::NonEmptyText, PositionalRepeat::OneOrMore)];
        f.guards = vec![FormGuard::PipeRhsOnly];
        forms.push(f);
    }

    // --- Search (fs.read = 1) ---
    {
        let mut f = base_form("rg.pattern", "rg", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = rg_common_options();
        f.positionals.any = vec![
            slot(ArgKind::SafePattern, PositionalRepeat::Exact { count: 1 }),
            slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore),
        ];
        f.guards = vec![FormGuard::RejectRecursiveSecretWalkRgDotfiles];
        forms.push(f);
    }
    {
        let mut f = base_form("rg.expr", "rg", &[], "fs.read");
        f.allow_short_clusters = true;
        let mut opts = rg_common_options();
        opts.push(sep_or_attached(&["-e"], ArgKind::SafePattern, true));
        opts.push(sep_or_attached(&["--regexp"], ArgKind::SafePattern, false));
        f.options = opts;
        f.required_any_option = s(&["-e", "--regexp"]);
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RejectRecursiveSecretWalkRgDotfiles];
        forms.push(f);
    }
    {
        let mut f = base_form("rg.files", "rg", &[], "fs.read");
        f.allow_short_clusters = true;
        let mut opts = rg_common_options();
        opts.push(flag(&["--files"]));
        opts.push(flag(&[
            "-.",
            "-u",
            "--hidden",
            "--no-ignore",
            "--no-ignore-vcs",
            "--no-ignore-dot",
            "--no-ignore-global",
            "--no-ignore-parent",
            "--unrestricted",
        ]));
        f.options = opts;
        f.required_any_option = s(&["--files"]);
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RejectRecursiveSecretWalkRgDotfiles];
        forms.push(f);
    }
    {
        let mut f = base_form("grep.pattern", "grep", &[], "fs.read");
        f.allow_short_clusters = true;
        f.options = grep_common_options();
        f.positionals.any = vec![
            slot(ArgKind::SafePattern, PositionalRepeat::Exact { count: 1 }),
            slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore),
        ];
        forms.push(f);
    }
    {
        let mut f = base_form("grep.expr", "grep", &[], "fs.read");
        f.allow_short_clusters = true;
        let mut opts = grep_common_options();
        opts.push(sep_or_attached(&["-e"], ArgKind::SafePattern, true));
        opts.push(sep_or_attached(&["--regexp"], ArgKind::SafePattern, false));
        f.options = opts;
        f.required_any_option = s(&["-e", "--regexp"]);
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("find.read", "find", &[], "fs.read");
        f.options = vec![
            flag(&[
                "-not", "-and", "-or", "-a", "-o", "-print", "-print0", "-empty", "-prune",
                "-depth", "-xdev",
            ]),
            sep_or_attached(
                &["-name", "-iname", "-path", "-ipath", "-size", "-mtime"],
                ArgKind::SafePattern,
                false,
            ),
            sep_or_attached(
                &["-type"],
                ArgKind::LiteralOneOf {
                    values: s(&["f", "d", "l", "b", "c", "p", "s"]),
                },
                false,
            ),
            sep_or_attached(&["-maxdepth", "-mindepth"], ArgKind::Int, false),
            sep_or_attached(&["-newer"], ArgKind::PathInProject, false),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::PathInProject, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RejectRecursiveSecretWalk];
        forms.push(f);
    }

    // --- Git reads (git.read = 1) ---
    {
        let mut f = base_form("git.status", "git", &["status"], "git.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&[
                "-s",
                "--short",
                "-b",
                "--branch",
                "--long",
                "--show-stash",
                "--ignored",
                "-z",
                "--no-renames",
                "--renames",
            ]),
            flag_guard(&["-v", "--verbose"], &[FormGuard::RequiresCleanIndex]),
            opt_attached(
                &["-u", "--untracked-files", "--porcelain"],
                ArgKind::NonEmptyText,
            ),
        ];
        f.positionals.pre_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.diff.summary", "git", &["diff"], "git.read");
        f.required_any_option = s(&[
            "--stat",
            "--name-only",
            "--name-status",
            "--shortstat",
            "--numstat",
        ]);
        f.options = vec![
            flag(&[
                "--name-only",
                "--name-status",
                "--shortstat",
                "--numstat",
                "--cached",
                "--staged",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-w",
                "-b",
                "--ignore-space-change",
                "--ignore-all-space",
                "--ignore-blank-lines",
                "--merge-base",
                "-q",
                "--quiet",
                "--exit-code",
            ]),
            opt_attached(&["--stat", "--color"], ArgKind::NonEmptyText),
        ];
        f.positionals.pre_dd = vec![slot(ArgKind::RevNoColon, PositionalRepeat::ZeroOrMore)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.diff.worktree", "git", &["diff"], "git.read");
        f.options = vec![
            flag(&[
                "--cached",
                "--staged",
                "--no-color",
                "--check",
                "-w",
                "-b",
                "--ignore-space-change",
                "--ignore-all-space",
                "--ignore-blank-lines",
                "--minimal",
                "--patience",
                "--histogram",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-q",
                "--quiet",
                "--exit-code",
            ]),
            opt_attached(
                &["--stat", "--color", "--color-words", "--word-diff"],
                ArgKind::NonEmptyText,
            ),
        ];
        f.positionals.pre_dd = vec![slot(
            ArgKind::ExistingWorktreePath,
            PositionalRepeat::ZeroOrMore,
        )];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo, FormGuard::RequiresCleanIndex];
        forms.push(f);
    }
    {
        let mut f = base_form("git.log.metadata", "git", &["log"], "git.read");
        f.allow_short_clusters = true;
        f.short_numeric_flag = true;
        f.options = git_log_common_options();
        f.positionals.pre_dd = vec![slot(ArgKind::RevNoColon, PositionalRepeat::ZeroOrMore)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.reflog", "git", &["reflog"], "git.read");
        f.allow_short_clusters = true;
        f.short_numeric_flag = true;
        f.options = git_log_common_options();
        f.positionals.pre_dd = vec![slot(ArgKind::RevHeadRelative, PositionalRepeat::Optional)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.reflog.show", "git", &["reflog", "show"], "git.read");
        f.allow_short_clusters = true;
        f.short_numeric_flag = true;
        f.options = git_log_common_options();
        f.positionals.pre_dd = vec![slot(ArgKind::RevHeadRelative, PositionalRepeat::Optional)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.show.summary", "git", &["show"], "git.read");
        f.required_any_option = s(&[
            "--stat",
            "--name-only",
            "--name-status",
            "--shortstat",
            "--numstat",
            "-s",
            "--no-patch",
        ]);
        f.options = vec![
            flag(&[
                "--name-only",
                "--name-status",
                "--shortstat",
                "--numstat",
                "-s",
                "--no-patch",
                "--oneline",
                "--no-color",
                "--abbrev-commit",
                "--no-abbrev-commit",
                "--no-notes",
                "--help",
            ]),
            opt_attached(&["--stat", "--pretty", "--color"], ArgKind::NonEmptyText),
            attached(&["--format"], ArgKind::NonEmptyText),
        ];
        f.positionals.pre_dd = vec![slot(ArgKind::RevHeadRelative, PositionalRepeat::ZeroOrMore)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.blame.file", "git", &["blame"], "git.read");
        f.options = git_blame_common_options();
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::ExistingWorktreePath,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo, FormGuard::RequiresCleanIndex];
        forms.push(f);
    }
    {
        let mut f = base_form("git.blame.rev_dd", "git", &["blame"], "git.read");
        f.options = git_blame_common_options();
        f.double_dash = DoubleDashPolicy::Required;
        f.positionals.post_dd = vec![slot(
            ArgKind::GitPathInRepo,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo, FormGuard::RequiresCleanIndex];
        forms.push(f);
    }
    {
        let mut f = base_form("git.branch.list", "git", &["branch"], "git.read");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&[
                "-l",
                "--list",
                "-a",
                "--all",
                "-r",
                "--remotes",
                "-v",
                "--verbose",
                "--show-current",
                "--merged",
                "--no-merged",
                "--no-color",
            ]),
            attached(&["--color", "--sort", "--format"], ArgKind::NonEmptyText),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.rev_parse", "git", &["rev-parse"], "git.read");
        f.options = vec![
            flag(&[
                "--show-toplevel",
                "--git-dir",
                "--git-common-dir",
                "--is-inside-work-tree",
                "--verify",
                "--symbolic-full-name",
                "-q",
                "--quiet",
            ]),
            opt_attached(&["--short", "--abbrev-ref"], ArgKind::NonEmptyText),
        ];
        f.positionals.pre_dd = vec![slot(ArgKind::RevNoColon, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.ls_files", "git", &["ls-files"], "git.read");
        f.allow_short_clusters = true;
        f.options = vec![flag(&[
            "-c",
            "--cached",
            "-o",
            "--others",
            "-i",
            "--ignored",
            "-m",
            "--modified",
            "-d",
            "--deleted",
            "--exclude-standard",
            "-z",
            "-s",
            "--stage",
            "--error-unmatch",
        ])];
        f.positionals.pre_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.merge_base", "git", &["merge-base"], "git.read");
        f.options = vec![flag(&[
            "--is-ancestor",
            "--fork-point",
            "--octopus",
            "--all",
        ])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::RevNoColon,
            PositionalRepeat::Exact { count: 2 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.describe", "git", &["describe"], "git.read");
        f.options = vec![
            flag(&[
                "--tags",
                "--always",
                "--long",
                "--exact-match",
                "--all",
                "--first-parent",
            ]),
            opt_attached(&["--abbrev", "--dirty"], ArgKind::NonEmptyText),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::RevNoColon, PositionalRepeat::Optional)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- Git config reads (git.read = 1) ---
    for (scope_id, scope_flag) in [("local", "--local"), ("worktree", "--worktree")] {
        let mut fl = base_form(
            &format!("git.config.{scope_id}_list"),
            "git",
            &["config"],
            "git.read",
        );
        fl.required_all_options = s(&[scope_flag]);
        fl.required_any_option = s(&["-l", "--list"]);
        fl.options = vec![flag(&[
            scope_flag,
            "--no-includes",
            "-l",
            "--list",
            "--name-only",
            "-z",
            "--null",
        ])];
        fl.double_dash = DoubleDashPolicy::Forbidden;
        fl.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(fl);

        let mut fl_sub = base_form(
            &format!("git.config.{scope_id}_list_sub"),
            "git",
            &["config", "list"],
            "git.read",
        );
        fl_sub.required_all_options = s(&[scope_flag]);
        fl_sub.options = vec![flag(&[
            scope_flag,
            "--no-includes",
            "--name-only",
            "-z",
            "--null",
        ])];
        fl_sub.double_dash = DoubleDashPolicy::Forbidden;
        fl_sub.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(fl_sub);

        let mut fg = base_form(
            &format!("git.config.{scope_id}_get"),
            "git",
            &["config"],
            "git.read",
        );
        fg.required_all_options = s(&[scope_flag]);
        fg.options = vec![flag(&[
            scope_flag,
            "--no-includes",
            "--get",
            "--get-all",
            "--bool",
            "--int",
        ])];
        fg.double_dash = DoubleDashPolicy::Forbidden;
        fg.positionals.pre_dd = vec![slot(
            ArgKind::NonEmptyText,
            PositionalRepeat::Exact { count: 1 },
        )];
        fg.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(fg);
    }
    {
        let mut f = base_form("git.config.file_list", "git", &["config"], "git.read");
        f.required_any_option = s(&["-f", "--file"]);
        f.options = vec![
            sep_or_attached(&["-f", "--file"], ArgKind::GitConfigFileInProject, false),
            flag(&[
                "-l",
                "--list",
                "--no-includes",
                "--name-only",
                "-z",
                "--null",
            ]),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.config.file_get", "git", &["config"], "git.read");
        f.required_any_option = s(&["-f", "--file"]);
        f.options = vec![
            sep_or_attached(&["-f", "--file"], ArgKind::GitConfigFileInProject, false),
            flag(&["--get", "--get-all", "--no-includes"]),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::NonEmptyText,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.config.default_safe_key",
            "git",
            &["config"],
            "git.read",
        );
        f.options = vec![flag(&["--get", "--no-includes"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::SafeGitConfigKey,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.config.get_safe_key",
            "git",
            &["config", "get"],
            "git.read",
        );
        f.options = vec![flag(&["--no-includes"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::SafeGitConfigKey,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- Git fetch / remote (git.fetch = 3) ---
    {
        let mut f = base_form("git.fetch", "git", &["fetch"], "git.fetch");
        f.options = vec![
            flag(&[
                "--all",
                "--prune",
                "-p",
                "--tags",
                "--no-tags",
                "--quiet",
                "-q",
                "--verbose",
                "-v",
                "--dry-run",
                "--atomic",
                "--no-recurse-submodules",
            ]),
            sep_or_attached(&["--depth"], ArgKind::PositiveInt, false),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![
            slot(ArgKind::RemoteName, PositionalRepeat::Optional),
            slot(ArgKind::BranchName, PositionalRepeat::Optional),
        ];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.remote.list", "git", &["remote"], "git.fetch");
        f.options = vec![flag(&["-v", "--verbose"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.ls_remote", "git", &["ls-remote"], "git.fetch");
        f.options = vec![flag(&[
            "--heads",
            "--tags",
            "--refs",
            "-q",
            "--quiet",
            "--symref",
            "--exit-code",
        ])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![
            slot(ArgKind::RemoteName, PositionalRepeat::Optional),
            slot(ArgKind::BranchName, PositionalRepeat::ZeroOrMore),
        ];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- Git branches (git.branch.create = 20, git.branch.delete.local = 35) ---
    {
        let mut f = base_form("git.switch.create", "git", &["switch"], "git.branch.create");
        f.required_any_option = s(&["-c", "--create"]);
        f.options = vec![flag(&["-c", "--create", "-q", "--quiet"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::BranchName,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.checkout.create",
            "git",
            &["checkout"],
            "git.branch.create",
        );
        f.required_any_option = s(&["-b"]);
        f.options = vec![flag(&["-b", "-q", "--quiet"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(
            ArgKind::BranchName,
            PositionalRepeat::Exact { count: 1 },
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.branch.delete_local",
            "git",
            &["branch"],
            "git.branch.delete.local",
        );
        f.required_any_option = s(&["-d", "--delete"]);
        f.options = vec![flag(&["-d", "--delete", "-q", "--quiet"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::BranchName, PositionalRepeat::OneOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.branch.delete_local_unmerged",
            "git",
            &["branch"],
            "git.branch.delete.local.unmerged",
        );
        f.required_any_option = s(&["-D"]);
        f.options = vec![flag(&["-D", "-q", "--quiet"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::BranchName, PositionalRepeat::OneOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- Git init (git.init = 25) ---
    // Only a plain `git init` in the current folder: no directory operand, and no `--template`,
    // `--separate-git-dir`, `--bare`, `--shared` or `-c` (a template can install hooks), so any
    // of those stays >= 85. The matrix's `when` keeps it to the run's own folder.
    {
        let mut f = base_form("git.init", "git", &["init"], "git.init");
        f.options = vec![flag(&["-q", "--quiet"])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        forms.push(f);
    }

    // --- Git stash (git.stash = 25) ---
    // Note: `-u` / `--include-untracked` / `-a` / `--all` are intentionally omitted so
    // stashing untracked secret files stays >= 85 (round-9 H10).
    {
        let mut f = base_form("git.stash.push", "git", &["stash"], "git.stash");
        f.options = vec![
            flag(&["-k", "--keep-index", "-q", "--quiet", "-S", "--staged"]),
            sep_or_attached(&["-m", "--message"], ArgKind::NonEmptyText, false),
        ];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.stash.push_sub", "git", &["stash", "push"], "git.stash");
        f.options = vec![
            flag(&["-k", "--keep-index", "-q", "--quiet", "-S", "--staged"]),
            sep_or_attached(&["-m", "--message"], ArgKind::NonEmptyText, false),
        ];
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::ZeroOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.stash.list", "git", &["stash", "list"], "git.stash");
        f.short_numeric_flag = true;
        f.options = vec![
            flag(&[
                "--oneline",
                "--no-decorate",
                "--no-color",
                "--abbrev-commit",
                "--no-abbrev-commit",
                "-s",
                "--no-patch",
            ]),
            opt_attached(
                &["--pretty", "--decorate", "--color"],
                ArgKind::NonEmptyText,
            ),
            attached(&["--format"], ArgKind::NonEmptyText),
            sep_or_attached(&["-n", "--max-count"], ArgKind::PositiveInt, false),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.stash.show", "git", &["stash", "show"], "git.stash");
        f.required_any_option = s(&[
            "--stat",
            "--name-only",
            "--name-status",
            "--shortstat",
            "--numstat",
        ]);
        f.options = vec![
            flag(&[
                "--name-only",
                "--name-status",
                "--shortstat",
                "--numstat",
                "--no-color",
            ]),
            opt_attached(&["--stat", "--color"], ArgKind::NonEmptyText),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::StashRef, PositionalRepeat::Optional)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- FS writes in-run (fs.write = 25) ---
    {
        let mut f = base_form("mkdir.write", "mkdir", &[], "fs.write");
        f.allow_short_clusters = true;
        f.options = vec![flag(&["-p", "--parents", "-v", "--verbose"])];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::OneOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("touch.write", "touch", &[], "fs.write");
        f.options = vec![flag(&["-c", "--no-create"])];
        f.positionals.any = vec![slot(ArgKind::PathInProject, PositionalRepeat::OneOrMore)];
        forms.push(f);
    }
    {
        let mut f = base_form("cp.write", "cp", &[], "fs.write");
        f.allow_short_clusters = true;
        f.options = vec![
            flag(&["-p", "-P", "-f", "-n", "-v", "-i"]),
            flag_guard(
                &["-r", "-R", "--recursive", "-a", "--archive"],
                &[
                    FormGuard::RejectRecursiveSymlinkEscape,
                    FormGuard::RejectRecursiveSecretWalk,
                ],
            ),
        ];
        f.positionals.any = vec![
            slot(ArgKind::PathInProject, PositionalRepeat::Exact { count: 1 }),
            slot(ArgKind::PathInProject, PositionalRepeat::OneOrMore),
        ];
        forms.push(f);
    }
    {
        let mut f = base_form("mv.write", "mv", &[], "fs.write");
        f.allow_short_clusters = true;
        f.options = vec![flag(&["-f", "-n", "-v", "-i"])];
        f.positionals.any = vec![
            slot(
                ArgKind::PathInProjectNotRepoRoot,
                PositionalRepeat::Exact { count: 1 },
            ),
            slot(
                ArgKind::PathInProjectNotRepoRoot,
                PositionalRepeat::OneOrMore,
            ),
        ];
        forms.push(f);
    }

    // --- Git pull / merge / restore / rebase (40 / 45) ---
    {
        let mut f = base_form("git.pull", "git", &["pull"], "git.pull");
        f.options = vec![flag(&[
            "--ff-only",
            "--no-ff",
            "--rebase",
            "--no-rebase",
            "--stat",
            "--no-stat",
            "-q",
            "--quiet",
            "-v",
            "--verbose",
        ])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![
            slot(ArgKind::RemoteName, PositionalRepeat::Optional),
            slot(ArgKind::BranchName, PositionalRepeat::Optional),
        ];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.merge.local", "git", &["merge"], "git.merge.local");
        f.options = vec![
            flag(&[
                "--ff-only",
                "--no-ff",
                "--squash",
                "--no-commit",
                "--no-edit",
                "--abort",
                "--continue",
                "--stat",
                "-q",
                "--quiet",
            ]),
            sep_or_attached(&["-m"], ArgKind::NonEmptyText, false),
        ];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::BranchName, PositionalRepeat::Optional)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.restore.file", "git", &["restore"], "git.restore.file");
        f.options = vec![flag(&[
            "--staged",
            "-S",
            "--worktree",
            "-W",
            "-q",
            "--quiet",
        ])];
        f.positionals.any = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::OneOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form(
            "git.checkout.restore_file",
            "git",
            &["checkout"],
            "git.restore.file",
        );
        f.double_dash = DoubleDashPolicy::Required;
        f.positionals.post_dd = vec![slot(ArgKind::GitPathInRepo, PositionalRepeat::OneOrMore)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }
    {
        let mut f = base_form("git.rebase", "git", &["rebase"], "git.rebase");
        f.options = vec![flag(&[
            "--abort",
            "--continue",
            "--skip",
            "--no-stat",
            "-q",
            "--quiet",
        ])];
        f.double_dash = DoubleDashPolicy::Forbidden;
        f.positionals.pre_dd = vec![slot(ArgKind::BranchName, PositionalRepeat::Optional)];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    // --- FS delete in-run (fs.delete = 30 when tracked, fs.delete.untracked = 50) ---
    {
        let mut f = base_form("rm.tracked", "rm", &[], "fs.delete");
        f.allow_short_clusters = true;
        f.options = vec![flag(&["-f", "-r", "-R", "-i", "-v", "-d"])];
        f.positionals.any = vec![slot(
            ArgKind::PathInProjectNotRepoRoot,
            PositionalRepeat::OneOrMore,
        )];
        forms.push(f);
    }
    {
        let mut f = base_form("rm.untracked", "rm", &[], "fs.delete.untracked");
        f.allow_short_clusters = true;
        f.options = vec![flag(&["-f", "-r", "-R", "-i", "-v", "-d"])];
        f.positionals.any = vec![slot(
            ArgKind::PathInProjectNotRepoRoot,
            PositionalRepeat::OneOrMore,
        )];
        forms.push(f);
    }
    {
        let mut f = base_form("git.rm", "git", &["rm"], "fs.delete");
        f.allow_short_clusters = true;
        f.options = vec![flag(&[
            "-f",
            "-r",
            "-n",
            "--dry-run",
            "--cached",
            "-q",
            "--quiet",
        ])];
        f.positionals.any = vec![slot(
            ArgKind::PathInProjectNotRepoRoot,
            PositionalRepeat::OneOrMore,
        )];
        f.guards = vec![FormGuard::RequiresSameRepo];
        forms.push(f);
    }

    CommandMapSpec {
        schema_version: COMMAND_MAP_SCHEMA_VERSION,
        allow_s1_git_commit_push_chain: false,
        exact_programs: Vec::new(),
        output_flags: Vec::new(),
        launchers: Vec::new(),
        launcher_suffixes: Vec::new(),
        dependency_folders: Vec::new(),
        dependency_bins: Vec::new(),
        app_env: Vec::new(),
        project_wrappers: Vec::new(),
        forms,
    }
}

/// Builds the validated initial everyday fixture [`CommandMap`] for tests and benchmarks.
pub fn everyday_fixture_map(matrix: &ActionMatrix) -> CommandMap {
    let map = CommandMap::from_spec(everyday_fixture_spec(), matrix)
        .expect("everyday fixture command map must compile cleanly");
    assert!(
        map.dropped_forms().is_empty(),
        "everyday fixture map must have zero dropped forms, got: {:?}",
        map.dropped_forms()
    );
    map
}
