//! The test runner's own machine-readable report of a test run: which tests ran, and which of
//! them passed, failed or were skipped.
//!
//! Red, green and verify run the confirmed test command with the runner's reporter added
//! wherever the runner has one ([`plan`]), then read that report ([`run_with_report`]):
//!
//! | runner | how | report |
//! |---|---|---|
//! | vitest | `--reporter=default --reporter=json --outputFile.json=<tmp>` | Jest-style JSON |
//! | jest | `--json --outputFile=<tmp>` | Jest JSON |
//! | pytest | `--junitxml=<tmp> -o junit_family=xunit1` | JUnit XML |
//! | `node --test` | `--test-reporter=spec` to stdout and `--test-reporter=junit` to `<tmp>` | JUnit XML |
//! | go | `go test -json` | `test2json` events on stdout |
//! | dotnet | `--logger trx --results-directory <tmp>` | TRX |
//! | cargo test | nothing added | libtest's per-test result lines (`test <name> ... ok`), or its JSON when the command asks for `--format json` |
//! | cargo nextest | `--status-level=all` | nextest's per-test status lines |
//! | maven / gradle | nothing added | the JUnit XML files the run wrote or changed (`surefire-reports`, `test-results`) |
//!
//! Stable `cargo test` has no JSON reporter (libtest's `--format json` needs nightly's
//! `-Z unstable-options`), so its report is libtest's own per-test result lines, accepted only
//! when their count matches libtest's `test result:` totals exactly.
//!
//! The runner is the program the command runs, through a few known wrappers (`npx`, `pnpm
//! exec`, `uv run`, `env`, …), or the vitest or jest that a one-line `package.json` script
//! runs (`npm test`, `pnpm test`, `yarn test`, `bun run test`; never `bun test`, Bun's own
//! runner). Names two tests share are qualified with their file, suites, package or binary,
//! so a run's name set always has as many names as its report has tests.
//!
//! Report files go to a fresh temporary folder outside the worktree, removed after the run:
//! the worktree and `git status` never change. Flags are added to the command's argv (never a
//! shell string), and only when the command names no reporter or report file of its own. When
//! the runner rejects an added flag (an older version), the command runs again as it was given,
//! and its verdicts are read from its output ([`super::trusted`]'s heuristics). Every record
//! says which one it used ([`source_of`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::{Deserialize, Serialize};

use crate::ports::{CommandOutcome, CommandRunner};

/// The runner whose report a run carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Vitest,
    Jest,
    Pytest,
    Node,
    Go,
    Dotnet,
    Cargo,
    Nextest,
    Junit,
}

impl Runner {
    pub fn as_str(self) -> &'static str {
        match self {
            Runner::Vitest => "vitest",
            Runner::Jest => "jest",
            Runner::Pytest => "pytest",
            Runner::Node => "node",
            Runner::Go => "go",
            Runner::Dotnet => "dotnet",
            Runner::Cargo => "cargo",
            Runner::Nextest => "nextest",
            Runner::Junit => "junit",
        }
    }
}

/// What the runner says of one test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Failed,
    /// Skipped, ignored, pending, to do or not executed: it ran nothing.
    Skipped,
}

/// One test the report names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedTest {
    /// The test's name as its runner names it; qualified with [`ReportedTest::scope`]
    /// (`<scope> > <name>`) only when another test in the run has the same name.
    pub name: String,
    pub status: Status,
    /// Where the test lives: its file and suites, its package or its test binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// A runner's report of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerReport {
    pub runner: Runner,
    pub tests: Vec<ReportedTest>,
    /// `false` when the report says a test file could not load, a package did not build, the
    /// run was interrupted or a test never finished: tests it never reached are missing from
    /// it, so its counts are not the run's.
    pub complete: bool,
}

impl RunnerReport {
    fn new(runner: Runner) -> Self {
        RunnerReport {
            runner,
            tests: Vec::new(),
            complete: true,
        }
    }

    /// Whether the run's verdicts may be read from this report: it is complete, a failed run
    /// shows a failing test in it (a run that failed with every reported test passing failed
    /// somewhere the report does not cover, such as a build), and it names a test unless the
    /// run passed with none.
    pub fn usable(&self, run_passed: bool) -> bool {
        self.complete
            && (run_passed || self.count(Status::Failed) > 0)
            && (!self.tests.is_empty() || run_passed)
    }

    pub fn total(&self) -> u32 {
        wide(self.tests.len())
    }

    pub fn count(&self, status: Status) -> u32 {
        wide(self.tests.iter().filter(|t| t.status == status).count())
    }

    pub fn names(&self, status: Option<Status>) -> std::collections::BTreeSet<String> {
        self.tests
            .iter()
            .filter(|t| status.is_none_or(|s| t.status == s))
            .map(|t| t.name.clone())
            .collect()
    }

    /// Adds a test; its index, or `None` for a test with no name (never kept).
    fn push(&mut self, scope: Option<&str>, name: &str, status: Status) -> Option<usize> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        self.tests.push(ReportedTest {
            name: name.to_owned(),
            status,
            scope: scope
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        });
        Some(self.tests.len() - 1)
    }

    /// Makes every name unique, so a name set's size is the report's count: a name two tests
    /// share is qualified with each one's scope (`<scope> > <name>`), and any still shared
    /// after that is numbered (`<name> #2`).
    fn finish(mut self) -> Self {
        use std::collections::HashMap;
        let mut seen: HashMap<String, usize> = HashMap::new();
        for t in &self.tests {
            *seen.entry(t.name.clone()).or_default() += 1;
        }
        for t in &mut self.tests {
            if seen.get(&t.name).copied().unwrap_or(0) > 1 {
                if let Some(scope) = &t.scope {
                    t.name = format!("{scope} > {}", t.name);
                }
            }
        }
        let mut taken: HashMap<String, usize> = HashMap::new();
        for t in &mut self.tests {
            let n = taken.entry(t.name.clone()).or_default();
            *n += 1;
            if *n > 1 {
                t.name = format!("{} #{n}", t.name);
            }
        }
        self
    }
}

fn wide(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Where a run's verdicts came from: `("report", Some(runner))` when the runner's report was
/// read, `("heuristic", None)` when the output (and, for red's count of a build that failed,
/// the test files) was read instead.
pub fn source_of(outcome: &CommandOutcome) -> (&'static str, Option<&'static str>) {
    match usable_report(outcome) {
        Some(r) => (REPORT, Some(r.runner.as_str())),
        None => (HEURISTIC, None),
    }
}

/// The value records carry when a run's verdicts came from the runner's report.
pub const REPORT: &str = "report";
/// The value records carry when a run's verdicts came from reading its output.
pub const HEURISTIC: &str = "heuristic";

/// The run's report, when its verdicts may be read from it: the run finished (a run stopped
/// at its time limit never reached some tests) and the report is [`RunnerReport::usable`].
pub fn usable_report(outcome: &CommandOutcome) -> Option<&RunnerReport> {
    if outcome.timed_out {
        return None;
    }
    outcome
        .report
        .as_deref()
        .filter(|r| r.usable(outcome.passed()))
}

// ---------------------------------------------------------------------------------------------
// Planning: which reporter a command gets.
// ---------------------------------------------------------------------------------------------

/// Where a run's report is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// A file the added flags name.
    File(PathBuf),
    /// Every `.trx` file in a folder the added flags name.
    TrxDir(PathBuf),
    /// The command's own output (go's `-json` events, libtest's or nextest's result lines).
    Output,
    /// The JUnit XML files the run writes under these folders (maven, gradle).
    JunitDirs(Vec<PathBuf>),
}

/// How one command is run for its report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The argv to run (the command's own, with the reporter's flags when any were added).
    pub argv: Vec<String>,
    pub runner: Runner,
    /// Whether flags were added (a rejected flag sends the command back as given).
    pub injected: bool,
    source: Source,
}

/// The program a token names: its file name without a Windows extension, lower-cased.
fn program(token: &str) -> String {
    let base = Path::new(token)
        .file_name()
        .map_or_else(|| token.to_owned(), |f| f.to_string_lossy().into_owned());
    let lower = base.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    lower
}

fn has_flag(tokens: &[String], names: &[&str]) -> bool {
    tokens.iter().any(|t| {
        names.iter().any(|n| {
            t == n
                || t.starts_with(&format!("{n}="))
                || t.starts_with(&format!("{n}."))
                || t.starts_with(&format!("{n}:"))
        })
    })
}

/// The tokens a shell would treat as more than one command or a redirect: a package script
/// holding one is not a single runner's command line.
fn is_shell_operator(t: &str) -> bool {
    t == "&"
        || t.contains("&&")
        || t.contains("||")
        || t.contains(';')
        || t.contains('|')
        || t.contains('>')
        || t.contains('<')
        || t.contains('`')
        || t.contains("$(")
}

/// Skips the options a wrapper takes before the program it runs (`npx -y vitest`).
fn skip_options(argv: &[String], mut i: usize) -> usize {
    while argv.get(i).is_some_and(|t| t.starts_with('-')) {
        if argv[i] == "--" {
            return i + 1;
        }
        i += 1;
    }
    i
}

/// Where the program a command runs starts: `argv[0]`, or the program after a known wrapper
/// (`npx`, `bunx`, `pnpm exec`/`dlx`, `yarn exec`/`dlx`, `npm exec`, `uv run`, `poetry run`,
/// `pipenv run`, `pdm run`, `env VAR=…`). Nothing else is looked through: `sh -c pytest`,
/// `make pytest` or `./run-tests.sh vitest` run something Tamma cannot see into.
fn program_start(argv: &[String]) -> usize {
    let mut i = 0;
    // A wrapper may wrap another (`env CI=1 npx vitest`); a few levels at most.
    for _ in 0..4 {
        let Some(tok) = argv.get(i) else { return i };
        let next = argv.get(i + 1).map(String::as_str);
        i = match (program(tok).as_str(), next) {
            ("npx" | "bunx", _) => skip_options(argv, i + 1),
            ("pnpm" | "yarn" | "npm", Some("exec" | "dlx"))
            | ("uv" | "poetry" | "pipenv" | "pdm" | "hatch", Some("run")) => {
                skip_options(argv, i + 2)
            }
            ("env", _) => {
                let mut j = i + 1;
                while argv
                    .get(j)
                    .is_some_and(|t| t.starts_with('-') || t.contains('='))
                {
                    j += 1;
                }
                j
            }
            _ => return i,
        };
    }
    i
}

/// Where a command's runner is, and which runner: the program it runs (through the wrappers
/// [`program_start`] knows), never a word further along.
fn find_runner(argv: &[String]) -> Option<(usize, Runner)> {
    let i = program_start(argv);
    let tok = argv.get(i)?;
    let next = argv.get(i + 1).map(String::as_str);
    let runner = match program(tok).as_str() {
        "vitest" => Runner::Vitest,
        "jest" => Runner::Jest,
        "pytest" | "py.test" => Runner::Pytest,
        "python" | "python3" | "py"
            if next == Some("-m") && argv.get(i + 2).map(String::as_str) == Some("pytest") =>
        {
            Runner::Pytest
        }
        // `node --test`: `--test` among node's own options, before any script or `--`.
        "node" => {
            let opts = argv[i + 1..]
                .iter()
                .take_while(|t| t.starts_with('-') && *t != "--");
            let mut opts = opts;
            if !opts.any(|t| t == "--test") {
                return None;
            }
            Runner::Node
        }
        "go" if next == Some("test") => Runner::Go,
        "dotnet" if next == Some("test") => Runner::Dotnet,
        "cargo" => match next {
            Some("test") => Runner::Cargo,
            Some("nextest") if argv.get(i + 2).map(String::as_str) == Some("run") => {
                Runner::Nextest
            }
            _ => return None,
        },
        "mvn" | "mvnw" | "gradle" | "gradlew" => Runner::Junit,
        _ => return None,
    };
    Some((i, runner))
}

/// The package-manager script a command runs (`npm test`, `npm run test`, `pnpm test`,
/// `yarn test`, `yarn <script>`, `bun run test`): the manager and the script's name. `bun
/// test` is Bun's own test runner, not the `test` script.
fn package_script(argv: &[String]) -> Option<(String, String)> {
    let manager = program(argv.first()?);
    let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    let name = match (manager.as_str(), rest.as_slice()) {
        ("npm" | "pnpm" | "yarn", ["test" | "t" | "tst", ..]) => "test",
        ("npm" | "pnpm" | "yarn" | "bun", ["run" | "run-script", name, ..]) => name,
        ("yarn", [name, ..]) if !name.starts_with('-') && *name != "exec" && *name != "dlx" => name,
        _ => return None,
    };
    Some((manager, name.to_owned()))
}

/// A `package.json` script's words: only a script that is one command on one line (no `&&`,
/// pipe or redirect).
fn script_tokens(root: &Path, script: &str) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(root.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let line = json["scripts"][script].as_str()?;
    if line.contains(['\n', '\r']) {
        return None;
    }
    let tokens = shlex::split(line)?;
    (!tokens.iter().any(|t| is_shell_operator(t))).then_some(tokens)
}

/// The runner a package script runs, read from `package.json`: only one [`script_tokens`] reads
/// whose first word is vitest or jest.
fn script_runner(root: &Path, script: &str) -> Option<(Runner, Vec<String>)> {
    let tokens = script_tokens(root, script)?;
    let runner = match program(tokens.first()?).as_str() {
        "vitest" => Runner::Vitest,
        "jest" => Runner::Jest,
        _ => return None,
    };
    Some((runner, tokens))
}

/// The flags a runner's reporter needs, for a report written under `dir`; `None` when the
/// command (`tokens`, the runner's own words) already names a reporter or report file.
fn reporter_flags(runner: Runner, tokens: &[String], dir: &Path) -> Option<(Vec<String>, Source)> {
    let path = |name: &str| dir.join(name);
    let s = |p: &Path| p.to_string_lossy().into_owned();
    match runner {
        Runner::Vitest => {
            if has_flag(tokens, &["--reporter", "--outputFile"]) {
                return None;
            }
            let file = path("vitest-report.json");
            Some((
                vec![
                    "--reporter=default".into(),
                    "--reporter=json".into(),
                    format!("--outputFile.json={}", s(&file)),
                ],
                Source::File(file),
            ))
        }
        Runner::Jest => {
            if has_flag(tokens, &["--json", "--outputFile"]) {
                return None;
            }
            let file = path("jest-report.json");
            Some((
                vec!["--json".into(), format!("--outputFile={}", s(&file))],
                Source::File(file),
            ))
        }
        Runner::Pytest => {
            if has_flag(tokens, &["--junitxml", "--junit-xml"]) || tokens.iter().any(|t| t == "--")
            {
                return None;
            }
            let file = path("pytest-junit.xml");
            Some((
                vec![
                    format!("--junitxml={}", s(&file)),
                    "-o".into(),
                    "junit_family=xunit1".into(),
                ],
                Source::File(file),
            ))
        }
        Runner::Node => {
            if has_flag(tokens, &["--test-reporter", "--test-reporter-destination"]) {
                return None;
            }
            let file = path("node-junit.xml");
            Some((
                vec![
                    "--test-reporter=spec".into(),
                    "--test-reporter-destination=stdout".into(),
                    "--test-reporter=junit".into(),
                    format!("--test-reporter-destination={}", s(&file)),
                ],
                Source::File(file),
            ))
        }
        Runner::Go => {
            if has_flag(tokens, &["-json", "--json"]) {
                return Some((Vec::new(), Source::Output));
            }
            Some((vec!["-json".into()], Source::Output))
        }
        Runner::Dotnet => {
            if has_flag(tokens, &["--results-directory", "-r"])
                || tokens
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains("trx"))
            {
                return None;
            }
            let folder = path("trx");
            Some((
                vec![
                    "--logger".into(),
                    "trx".into(),
                    "--results-directory".into(),
                    s(&folder),
                ],
                Source::TrxDir(folder),
            ))
        }
        Runner::Nextest => {
            if has_flag(tokens, &["--status-level", "--message-format"]) {
                return Some((Vec::new(), Source::Output));
            }
            Some((vec!["--status-level=all".into()], Source::Output))
        }
        Runner::Cargo => Some((Vec::new(), Source::Output)),
        Runner::Junit => None,
    }
}

/// `flags` put into `argv` before its first `--` at or after `from` (the runner's own
/// arguments end there), or at its end.
fn insert_before_separator(argv: &mut Vec<String>, from: usize, flags: Vec<String>) {
    let pos = argv
        .iter()
        .skip(from)
        .position(|t| t == "--")
        .map_or(argv.len(), |p| from + p);
    argv.splice(pos..pos, flags);
}

/// How `argv` is run in `root` for its runner's report, with report files under `dir` (a
/// fresh folder outside the worktree). `None`: the runner has no reporter Tamma reads, or the
/// command already names its own; the command runs as given and is read by heuristics.
pub fn plan(root: &Path, argv: &[String], dir: &Path) -> Option<Plan> {
    if argv.is_empty() {
        return None;
    }
    // `npm test` and friends: the script's own runner, with the flags after `--` so the
    // package manager passes them on instead of reading them itself.
    if let Some((_, script)) = package_script(argv) {
        if let Some((runner, tokens)) = script_runner(root, &script) {
            let mut all = tokens;
            all.extend(argv.iter().cloned());
            let (flags, source) = reporter_flags(runner, &all, dir)?;
            let mut out = argv.to_vec();
            if !argv.iter().any(|t| t == "--") {
                out.push("--".into());
            }
            out.extend(flags);
            return Some(Plan {
                argv: out,
                runner,
                injected: true,
                source,
            });
        }
        // `yarn vitest run`: no script by that name may still run the runner's own binary.
        if program(&argv[0]) != "yarn" {
            return None;
        }
        let rest = &argv[1..];
        let (at, runner) = find_runner(rest)?;
        let mut p = plan_direct(root, rest, at, runner, dir)?;
        p.argv.insert(0, argv[0].clone());
        return Some(p);
    }
    let (at, runner) = find_runner(argv)?;
    plan_direct(root, argv, at, runner, dir)
}

fn plan_direct(
    root: &Path,
    argv: &[String],
    at: usize,
    runner: Runner,
    dir: &Path,
) -> Option<Plan> {
    if runner == Runner::Junit {
        let dirs = [
            "target/surefire-reports",
            "target/failsafe-reports",
            "build/test-results",
        ]
        .iter()
        .map(|d| root.join(d))
        .collect();
        return Some(Plan {
            argv: argv.to_vec(),
            runner,
            injected: false,
            source: Source::JunitDirs(dirs),
        });
    }
    let tokens = &argv[at..];
    let (flags, source) = reporter_flags(runner, tokens, dir)?;
    let mut out = argv.to_vec();
    let injected = !flags.is_empty();
    match runner {
        // Node's options go before its test files: right after `--test`.
        Runner::Node => {
            let pos = out[at..]
                .iter()
                .position(|t| t == "--test")
                .map_or(out.len(), |p| at + p + 1);
            out.splice(pos..pos, flags);
        }
        // go's flags go before its packages: right after `test`.
        Runner::Go => {
            out.splice(at + 2..at + 2, flags);
        }
        // The rest go before `--` (what follows it is the tests' own arguments).
        _ => insert_before_separator(&mut out, at, flags),
    }
    Some(Plan {
        argv: out,
        runner,
        injected,
        source,
    })
}

/// `argv` made to run only the test files `files` (relative to `root`), for a runner that takes
/// files as arguments: `node --test`, vitest, jest and pytest, alone or as a one-command
/// `package.json` script. `None` when the command already names anything that is not a flag (a
/// file, a folder, or a flag's value: files are never added to a list Tamma cannot tell), or
/// the runner takes no files; the command then runs whole.
pub fn only_files(root: &Path, argv: &[String], files: &[String]) -> Option<Vec<String>> {
    narrowed(root, argv, files, None)
}

/// [`only_files`] for `file`, and in it only the test a run named `name`, declared as `title`.
/// The runners take a pattern: every character that is not plain stands for any one, so nothing
/// of the title is read as a pattern or by a shell. It may then fit more than that test: the
/// caller checks what ran. `None` for a title whose text is only known at run time.
pub fn only_test(
    root: &Path,
    argv: &[String],
    file: &str,
    name: &str,
    title: &str,
) -> Option<Vec<String>> {
    if title.contains("${") || !title.chars().any(char::is_alphanumeric) {
        return None;
    }
    narrowed(root, argv, &[file.to_owned()], Some((name, title)))
}

fn narrowed(
    root: &Path,
    argv: &[String],
    files: &[String],
    one: Option<(&str, &str)>,
) -> Option<Vec<String>> {
    // A name that reads as a flag is never passed on.
    if files.is_empty() || files.iter().any(|f| f.starts_with('-')) {
        return None;
    }
    let (runner, tokens, script) = match package_script(argv) {
        Some((_, script)) => {
            // `npm test`, `npm run test`: nothing of its own after the script's name.
            let named = argv
                .iter()
                .position(|t| *t == script || t == "t" || t == "tst")?;
            if named + 1 != argv.len() {
                return None;
            }
            let tokens = script_tokens(root, &script)?;
            let (at, runner) = find_runner(&tokens)?;
            (runner, tokens[at..].to_vec(), true)
        }
        None => {
            let (at, runner) = find_runner(argv)?;
            (runner, argv[at..].to_vec(), false)
        }
    };
    let own = match runner {
        Runner::Node | Runner::Jest => 1,
        Runner::Vitest => 1 + usize::from(tokens.get(1).is_some_and(|t| t == "run")),
        Runner::Pytest if tokens.get(1).is_some_and(|t| t == "-m") => 3,
        Runner::Pytest => 1,
        _ => return None,
    };
    if tokens[own..]
        .iter()
        .any(|t| !t.starts_with('-') || t == "--")
    {
        return None;
    }
    let mut out = argv.to_vec();
    if script {
        out.push("--".into());
    }
    if let Some((name, title)) = one {
        if runner == Runner::Pytest {
            // Its node id, without the parameters.
            let id = name.split('[').next().unwrap_or(name);
            if !files.iter().any(|f| id.starts_with(&format!("{f}::"))) {
                return None;
            }
            out.push(id.to_owned());
            return Some(out);
        }
        let mut pattern = String::new();
        for c in title.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '_') {
                pattern.push(c);
            } else {
                // One for each UTF-16 unit, as JavaScript counts them.
                pattern.push_str(&".".repeat(c.len_utf16()));
            }
        }
        let flag = if runner == Runner::Node {
            "--test-name-pattern"
        } else {
            "--testNamePattern"
        };
        out.push(format!("{flag}={pattern}"));
    }
    if runner == Runner::Jest {
        out.push("--runTestsByPath".into());
    }
    out.extend(files.iter().cloned());
    Some(out)
}

/// Words in a runner's output that say it rejected a flag it was given.
const REJECTED_FLAG: &[&str] = &[
    "unknown option",
    "unknown argument",
    "unrecognized option",
    "unrecognized argument",
    "unrecognized cli parameter",
    "unrecognised option",
    "unrecognised argument",
    "flag provided but not defined",
    "bad option",
    "invalid option",
    "unexpected argument",
    "unknown reporter",
    "unknown flag",
    "could not find a test logger",
];

/// Whether a failed run says its runner rejected the reporter's flags: an older runner that
/// does not know them. Node before 20.13 has no `junit` reporter and tries to load it as a
/// package.
fn rejected_a_flag(plan: &Plan, outcome: &CommandOutcome) -> bool {
    if outcome.passed() || outcome.timed_out {
        return false;
    }
    let text = outcome.full_text().to_ascii_lowercase();
    REJECTED_FLAG.iter().any(|w| text.contains(w))
        || (plan.runner == Runner::Node
            && (text.contains("cannot find package 'junit'")
                || (text.contains("err_module_not_found") && text.contains("junit"))))
}

/// Runs the test command `argv` in `root` with its runner's reporter, and attaches what the
/// report says ([`CommandOutcome::report`]). The report is written to a temporary folder
/// outside the worktree, removed before this returns. A command whose runner rejects the
/// added flags runs again as given, with no report.
pub fn run_with_report(
    runner: &dyn CommandRunner,
    root: &Path,
    argv: &[String],
    timeout: Duration,
) -> CommandOutcome {
    run_with_report_cancellable(runner, root, argv, timeout, &|| false)
}

/// Like [`run_with_report`], propagating `cancelled` to the underlying [`CommandRunner`] so a
/// cancelled run stops the test process promptly instead of waiting for `timeout`.
pub fn run_with_report_cancellable(
    runner: &dyn CommandRunner,
    root: &Path,
    argv: &[String],
    timeout: Duration,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> CommandOutcome {
    run_planned(runner, root, argv, timeout, cancelled, false)
}

/// Like [`run_with_report_cancellable`], with one `limit` for all of it: a second run without the
/// reporter gets only what the first left.
pub fn run_with_report_within(
    runner: &dyn CommandRunner,
    root: &Path,
    argv: &[String],
    limit: Duration,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> CommandOutcome {
    run_planned(runner, root, argv, limit, cancelled, true)
}

fn run_planned(
    runner: &dyn CommandRunner,
    root: &Path,
    argv: &[String],
    timeout: Duration,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    one_limit: bool,
) -> CommandOutcome {
    // Check whether this command even uses a temp report folder before touching `TMPDIR`.
    // Commands that fall back to heuristics (e.g. `npm run test` wrapping `node --test`) or read
    // stdout/existing report directories (`cargo test`, `go test`, `mvn`, `gradle`) need no temp
    // directory at all.
    let Some(probe) = plan(root, argv, Path::new("")) else {
        return runner.run_cancellable_with(root, argv, timeout, cancelled);
    };
    let (_dir, plan) = match probe.source {
        Source::File(_) | Source::TrxDir(_) => {
            let Ok(dir) = tempfile::Builder::new().prefix("tamma-report-").tempdir() else {
                return runner.run_cancellable_with(root, argv, timeout, cancelled);
            };
            let Some(plan) = plan(root, argv, dir.path()) else {
                return runner.run_cancellable_with(root, argv, timeout, cancelled);
            };
            (Some(dir), plan)
        }
        Source::Output | Source::JunitDirs(_) => (None, probe),
    };
    // The report files a maven or gradle run finds already there are an earlier run's.
    let before = match &plan.source {
        Source::JunitDirs(dirs) => snapshot(dirs),
        _ => Default::default(),
    };
    let started = std::time::Instant::now();
    let mut outcome = runner.run_cancellable_with(root, &plan.argv, timeout, cancelled);
    if cancelled() {
        return outcome;
    }
    let report = read(&plan, &mut outcome, root, &before);
    if report.is_none() && plan.injected && rejected_a_flag(&plan, &outcome) {
        tracing::info!(
            runner = plan.runner.as_str(),
            "the test runner rejected its reporter's flags; running the command as given"
        );
        let left = if one_limit {
            timeout.saturating_sub(started.elapsed())
        } else {
            timeout
        };
        return runner.run_cancellable_with(root, argv, left, cancelled);
    }
    outcome.report = report.map(|r| Arc::new(r.finish()));
    outcome
}

/// A file's identity for telling a fresh report from an earlier run's: its modification time
/// and length.
type Stamp = (Option<SystemTime>, u64);

fn snapshot(dirs: &[PathBuf]) -> std::collections::HashMap<PathBuf, Stamp> {
    dirs.iter()
        .flat_map(|d| files_with_ext(d, "xml", 3))
        .collect()
}

/// Reads the plan's report after its run. For go's `-json` events, the run's output becomes
/// the text the events carry (what `go test -v` prints), so the output-based reports and
/// notes read as before.
fn read(
    plan: &Plan,
    outcome: &mut CommandOutcome,
    root: &Path,
    before: &std::collections::HashMap<PathBuf, Stamp>,
) -> Option<RunnerReport> {
    let mut budget = MAX_REPORT_BYTES;
    match &plan.source {
        Source::File(p) => {
            let text = read_capped(p, &mut budget)?;
            match plan.runner {
                Runner::Vitest | Runner::Jest => parse_jest_json(plan.runner, &text, Some(root)),
                Runner::Pytest => parse_junit(Runner::Pytest, &[text], Some(root)),
                Runner::Node => parse_junit(Runner::Node, &[text], Some(root)),
                _ => None,
            }
        }
        Source::TrxDir(d) => {
            let mut texts = Vec::new();
            for (f, _) in files_with_ext(d, "trx", 2) {
                texts.push(read_capped(&f, &mut budget)?);
            }
            parse_trx(&texts)
        }
        Source::JunitDirs(dirs) => {
            let mut texts = Vec::new();
            for d in dirs {
                for (f, stamp) in files_with_ext(d, "xml", 3) {
                    if before.get(&f) == Some(&stamp) {
                        continue;
                    }
                    texts.push(read_capped(&f, &mut budget)?);
                }
            }
            parse_junit(Runner::Junit, &texts, Some(root))
        }
        Source::Output => match plan.runner {
            Runner::Go => {
                let (report, text) = parse_go_json(outcome.full_text())?;
                if outcome.full_output.is_some() {
                    outcome.full_output = Some(text.clone());
                }
                outcome.output_tail = tail(&text, outcome.output_tail.len().max(64 * 1024));
                Some(report)
            }
            Runner::Cargo => parse_libtest(outcome.full_text()),
            Runner::Nextest => parse_nextest(outcome.full_text()),
            _ => None,
        },
    }
}

fn tail(text: &str, max: usize) -> String {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

/// The most bytes of report files one run's report is read from (one file or many together).
const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;

/// Reads a report file: a regular file opened without following a link, no more than what is
/// left of `budget` (a bigger one is not read, and neither is the report).
fn read_capped(p: &Path, budget: &mut u64) -> Option<String> {
    use std::io::Read as _;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits());
    }
    let file = options.open(p).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(budget.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    let len = bytes.len() as u64;
    if len > *budget {
        return None;
    }
    *budget -= len;
    String::from_utf8(bytes).ok()
}

/// The regular files with extension `ext` under `dir` (to `depth` levels, links not
/// followed), each with its [`Stamp`].
fn files_with_ext(dir: &Path, ext: &str, depth: u32) -> Vec<(PathBuf, Stamp)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::path);
    for e in entries {
        let Ok(ft) = e.file_type() else { continue };
        let path = e.path();
        if ft.is_dir() && depth > 0 {
            out.extend(files_with_ext(&path, ext, depth - 1));
        } else if ft.is_file()
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case(ext))
        {
            let stamp = e
                .metadata()
                .map(|m| (m.modified().ok(), m.len()))
                .unwrap_or_default();
            out.push((path, stamp));
        }
    }
    out
}

/// A report's file path as a scope: relative to `root` when under it, `/`-separated.
fn relative(file: &str, root: Option<&Path>) -> String {
    let p = Path::new(file);
    let rel = root
        .into_iter()
        .flat_map(|r| {
            [
                Some(r.to_path_buf()),
                tamma_core::paths::canonicalize(r).ok(),
            ]
        })
        .flatten()
        .find_map(|r| p.strip_prefix(&r).ok().map(Path::to_path_buf))
        .unwrap_or_else(|| p.to_path_buf());
    rel.to_string_lossy().replace('\\', "/")
}

// ---------------------------------------------------------------------------------------------
// Parsers.
// ---------------------------------------------------------------------------------------------

/// Jest's `--json` report, and vitest's `json` reporter (the same shape): each file's
/// `assertionResults`, named `ancestor › … › title`, with the file as its scope. A file that
/// failed with no failing test in it (it did not load) or an interrupted run makes the report
/// incomplete.
pub fn parse_jest_json(runner: Runner, text: &str, root: Option<&Path>) -> Option<RunnerReport> {
    let json: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let files = json.get("testResults")?.as_array()?;
    let mut report = RunnerReport::new(runner);
    if json["wasInterrupted"].as_bool() == Some(true) {
        report.complete = false;
    }
    for file in files {
        let assertions = file["assertionResults"].as_array();
        let failed_here = assertions
            .into_iter()
            .flatten()
            .any(|a| a["status"].as_str() == Some("failed"));
        if (file["status"].as_str() == Some("failed") && !failed_here)
            || file["testExecError"].is_object()
        {
            report.complete = false;
        }
        let scope = file["name"].as_str().map(|f| relative(f, root));
        for a in assertions.into_iter().flatten() {
            let mut parts: Vec<&str> = a["ancestorTitles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str())
                .filter(|t| !t.trim().is_empty())
                .collect();
            parts.push(a["title"].as_str().unwrap_or_default());
            let status = match a["status"].as_str().unwrap_or_default() {
                "passed" => Status::Passed,
                "failed" => Status::Failed,
                // pending, skipped, todo, disabled.
                _ => Status::Skipped,
            };
            report.push(scope.as_deref(), &parts.join(" › "), status);
        }
    }
    Some(report)
}

fn attr(e: &BytesStart, key: &str) -> Option<String> {
    let a = e.try_get_attribute(key).ok()??;
    a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .ok()
        .map(|v| v.into_owned())
}

/// A JUnit `<testcase>` name as the runner names the test: pytest's node id
/// (`tests/test_a.py::TestX::test_add`), node's test name, and `class.name` for others.
fn junit_name(runner: Runner, classname: &str, name: &str, file: Option<&str>) -> String {
    match runner {
        Runner::Node => name.to_owned(),
        Runner::Pytest => {
            let Some(file) = file.filter(|f| !f.is_empty()) else {
                return if classname.is_empty() {
                    name.to_owned()
                } else {
                    format!("{}::{name}", classname.replace('.', "::"))
                };
            };
            let file = file.replace('\\', "/");
            let module = file.trim_end_matches(".py").replace('/', ".");
            // Without an `__init__.py` up the tree, pytest names the module by its file's
            // stem alone.
            let stem = module.rsplit('.').next().unwrap_or(&module);
            let rest = [module.as_str(), stem]
                .iter()
                .find_map(|m| {
                    if classname == *m {
                        Some("")
                    } else {
                        classname.strip_prefix(&format!("{m}."))
                    }
                })
                .unwrap_or_default();
            if rest.is_empty() {
                format!("{file}::{name}")
            } else {
                format!("{file}::{}::{name}", rest.replace('.', "::"))
            }
        }
        _ => {
            if classname.is_empty() {
                name.to_owned()
            } else {
                format!("{classname}.{name}")
            }
        }
    }
}

/// The `<testcase>` being read.
struct OpenCase {
    name: String,
    scope: Option<String>,
    status: Status,
    /// pytest: the case stands for a file that failed to collect.
    collect: bool,
}

/// JUnit XML (pytest, `node --test`, maven, gradle and other runners): each `<testcase>`,
/// failed with a `<failure>` or `<error>`, skipped with `<skipped>`; its scope is its file and
/// the suites around it. A pytest collection error makes the report incomplete.
pub fn parse_junit(runner: Runner, texts: &[String], root: Option<&Path>) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(runner);
    let mut any = false;
    for text in texts {
        let mut reader = Reader::from_str(text);
        let mut open: Option<OpenCase> = None;
        let mut suites: Vec<String> = Vec::new();
        loop {
            let event = match reader.read_event() {
                Ok(Event::Eof) => break,
                Err(_) => return None,
                Ok(e) => e,
            };
            let (start, empty) = match &event {
                Event::Start(e) => (Some(e), false),
                Event::Empty(e) => (Some(e), true),
                _ => (None, false),
            };
            if let Some(e) = start {
                let tag = e.local_name();
                match tag.as_ref() {
                    "testsuites" => any = true,
                    "testsuite" => {
                        any = true;
                        if !empty {
                            suites.push(attr(e, "name").unwrap_or_default());
                        }
                    }
                    "testcase" => {
                        any = true;
                        let classname = attr(e, "classname").unwrap_or_default();
                        let name = attr(e, "name").unwrap_or_default();
                        let file = attr(e, "file");
                        let mut scope: Vec<String> = file
                            .as_deref()
                            .map(|f| relative(f, root))
                            .into_iter()
                            .collect();
                        scope.extend(suites.iter().filter(|s| !s.is_empty()).cloned());
                        let case = OpenCase {
                            name: junit_name(runner, &classname, &name, file.as_deref()),
                            scope: (!scope.is_empty()).then(|| scope.join(" > ")),
                            status: Status::Passed,
                            collect: runner == Runner::Pytest && classname.is_empty(),
                        };
                        if empty {
                            report.push(case.scope.as_deref(), &case.name, case.status);
                        } else {
                            open = Some(case);
                        }
                    }
                    other => {
                        if let Some(case) = open.as_mut() {
                            match other {
                                "failure" | "error" => {
                                    case.status = Status::Failed;
                                    let message = attr(e, "message").unwrap_or_default();
                                    if other == "error"
                                        && message
                                            .to_ascii_lowercase()
                                            .contains("collection failure")
                                    {
                                        case.collect = true;
                                    }
                                }
                                "skipped" if case.status != Status::Failed => {
                                    case.status = Status::Skipped;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                continue;
            }
            if let Event::End(e) = &event {
                match e.local_name().as_ref() {
                    "testsuite" => {
                        suites.pop();
                    }
                    "testcase" => {
                        if let Some(case) = open.take() {
                            if runner == Runner::Pytest
                                && case.collect
                                && case.status == Status::Failed
                            {
                                report.complete = false;
                            }
                            report.push(case.scope.as_deref(), &case.name, case.status);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    any.then_some(report)
}

/// Visual Studio's TRX (`dotnet test --logger trx`): each top-level `<UnitTestResult>` by its
/// `testName` and `outcome` (a data-driven test's `<InnerResults>` are its own rows, not more
/// tests). A run the TRX says was aborted is incomplete.
pub fn parse_trx(texts: &[String]) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Dotnet);
    let mut any = false;
    for text in texts {
        let mut reader = Reader::from_str(text);
        let mut inner = 0usize;
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) if e.local_name().as_ref() == "InnerResults" => inner += 1,
                Ok(Event::End(e)) if e.local_name().as_ref() == "InnerResults" => {
                    inner = inner.saturating_sub(1);
                }
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                    "TestRun" => any = true,
                    "UnitTestResult" if inner == 0 => {
                        any = true;
                        let name = attr(&e, "testName").unwrap_or_default();
                        let outcome = attr(&e, "outcome").unwrap_or_default();
                        let status = match outcome.as_str() {
                            "Passed" | "Warning" => Status::Passed,
                            "PassedButRunAborted" => {
                                report.complete = false;
                                Status::Passed
                            }
                            "NotExecuted" | "Inconclusive" | "Pending" | "NotRunnable"
                            | "Disconnected" => Status::Skipped,
                            _ => Status::Failed,
                        };
                        report.push(None, &name, status);
                    }
                    _ => {}
                },
                Ok(Event::Eof) => break,
                Err(_) => return None,
                Ok(_) => {}
            }
        }
    }
    any.then_some(report)
}

/// `go test -json` (`test2json` events): each test's last `pass`, `fail` or `skip`, scoped by
/// its package, and the text the events carry, as `go test -v` prints it (lines that are not
/// events kept as they are). The report is incomplete when a package did not build, a package
/// failed with no failing test of its own, or a test started and never finished (a crash).
pub fn parse_go_json(text: &str) -> Option<(RunnerReport, String)> {
    use std::collections::{HashMap, HashSet};
    let mut report = RunnerReport::new(Runner::Go);
    let mut plain = String::new();
    let mut events = 0usize;
    let mut seen: HashMap<(String, String), usize> = HashMap::new();
    let mut started: HashSet<(String, String)> = HashSet::new();
    let mut failing_in: HashMap<String, usize> = HashMap::new();
    let mut failed_packages: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        let ev: Option<serde_json::Value> = t
            .starts_with('{')
            .then(|| serde_json::from_str(t).ok())
            .flatten();
        let Some(ev) = ev.filter(|e| e.get("Action").is_some()) else {
            plain.push_str(line);
            plain.push('\n');
            continue;
        };
        events += 1;
        if let Some(out) = ev["Output"].as_str() {
            plain.push_str(out);
        }
        let action = ev["Action"].as_str().unwrap_or_default();
        let package = ev["Package"]
            .as_str()
            .or_else(|| ev["ImportPath"].as_str())
            .unwrap_or_default()
            .to_owned();
        if action == "build-fail" {
            report.complete = false;
            continue;
        }
        match ev["Test"].as_str().map(str::trim).filter(|t| !t.is_empty()) {
            Some(test) => {
                let key = (package.clone(), test.to_owned());
                let status = match action {
                    "run" => {
                        started.insert(key);
                        continue;
                    }
                    "pass" => Status::Passed,
                    "fail" => Status::Failed,
                    "skip" => Status::Skipped,
                    _ => continue,
                };
                started.remove(&key);
                if status == Status::Failed {
                    *failing_in.entry(package.clone()).or_default() += 1;
                }
                match seen.get(&key) {
                    Some(&i) => report.tests[i].status = status,
                    None => {
                        if let Some(i) = report.push(Some(&package), test, status) {
                            seen.insert(key, i);
                        }
                    }
                }
            }
            None if action == "fail" => failed_packages.push(package),
            None => {}
        }
    }
    if events == 0 {
        return None;
    }
    if !started.is_empty()
        || failed_packages
            .iter()
            .any(|p| failing_in.get(p).copied().unwrap_or(0) == 0)
    {
        report.complete = false;
    }
    Some((report, plain))
}

/// libtest's per-test result lines (`test tests::a ... ok`, `... FAILED`, `... ignored`),
/// scoped by the test binary cargo says it is running, or its JSON events when the command
/// asked for `--format json`. Accepted only when the lines' count matches the `test result:`
/// totals libtest prints (passed + failed + ignored), so a quiet (`-q`) or interleaved run is
/// never half read; a run of no tests is one with no lines. A test's captured output (printed
/// under `failures:`) is never read as results.
pub fn parse_libtest(text: &str) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Cargo);
    let mut json_events = 0usize;
    let mut json_total: Option<u64> = None;
    let mut summed: u64 = 0;
    let mut summaries = 0usize;
    let mut binary: Option<String> = None;
    let mut in_failures = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test result:") {
            summaries += 1;
            in_failures = false;
            for word in ["passed", "failed", "ignored"] {
                summed += count_before(rest, word);
            }
            continue;
        }
        if in_failures {
            continue;
        }
        if t == "failures:" {
            in_failures = true;
            continue;
        }
        if let Some(rest) = t.strip_prefix("Running ") {
            binary = Some(rest.split(" (").next().unwrap_or(rest).trim().to_owned());
            continue;
        }
        if t.starts_with("Doc-tests ") {
            binary = Some(t.to_owned());
            continue;
        }
        if t.starts_with('{') {
            if let Ok(ev) = serde_json::from_str::<serde_json::Value>(t) {
                match (ev["type"].as_str(), ev["event"].as_str()) {
                    (Some("test"), Some(event)) => {
                        let status = match event {
                            "ok" => Status::Passed,
                            "failed" | "timeout" => Status::Failed,
                            "ignored" => Status::Skipped,
                            _ => continue,
                        };
                        json_events += 1;
                        report.push(
                            binary.as_deref(),
                            ev["name"].as_str().unwrap_or_default(),
                            status,
                        );
                    }
                    (Some("suite"), Some("ok" | "failed")) => {
                        let n = ["passed", "failed", "ignored"]
                            .iter()
                            .map(|k| ev[k].as_u64().unwrap_or(0))
                            .sum::<u64>();
                        *json_total.get_or_insert(0) += n;
                    }
                    _ => {}
                }
                continue;
            }
        }
        if json_events > 0 {
            continue;
        }
        let Some((name, verdict)) = t.strip_prefix("test ").and_then(|r| r.rsplit_once(" ... "))
        else {
            continue;
        };
        let verdict = verdict.trim();
        let status = if verdict == "ok" {
            Status::Passed
        } else if verdict == "FAILED" {
            Status::Failed
        } else if verdict.starts_with("ignored") {
            Status::Skipped
        } else {
            continue;
        };
        report.push(binary.as_deref(), name, status);
    }
    let expected = if json_events > 0 {
        json_total?
    } else {
        if summaries == 0 {
            return None;
        }
        summed
    };
    (report.tests.len() as u64 == expected).then_some(report)
}

/// The number right before `word` in a summary (`3 passed; 1 failed`).
fn count_before(text: &str, word: &str) -> u64 {
    text.split([';', '.', ','])
        .filter_map(|part| {
            let mut it = part.split_whitespace();
            let n = it.next()?.parse::<u64>().ok()?;
            (it.next()? == word).then_some(n)
        })
        .sum()
}

/// cargo nextest's per-test status lines (`PASS [   0.004s] crate tests::a`, `FAIL`, `SKIP`,
/// a timeout, a signal, a retry's `TRY 2 PASS`), keyed by binary and test so two binaries'
/// same-named tests stay two, the last line of each test winning, checked against its
/// `Summary` line.
pub fn parse_nextest(text: &str) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Nextest);
    let mut index: std::collections::HashMap<(String, String), usize> = Default::default();
    let mut summary_run: Option<u64> = None;
    let mut summary_skipped: u64 = 0;
    for line in text.lines() {
        let mut t = line.trim();
        if let Some(rest) = t.strip_prefix("Summary [") {
            let after = rest.split_once(']').map_or("", |(_, a)| a);
            // "3 tests run: 1 passed, 1 failed, 1 skipped"
            summary_run = after.split_whitespace().next().and_then(|n| n.parse().ok());
            summary_skipped = count_before(after, "skipped");
            continue;
        }
        // A retry's line: `TRY 2 PASS [...]`.
        if let Some(rest) = t.strip_prefix("TRY ") {
            let Some((n, rest)) = rest.split_once(' ') else {
                continue;
            };
            if n.parse::<u32>().is_err() {
                continue;
            }
            t = rest.trim_start();
        }
        let Some((word, rest)) = t.split_once(' ') else {
            continue;
        };
        let status = match word {
            "PASS" | "LEAK" | "FLAKY" => Status::Passed,
            "FAIL" | "TIMEOUT" | "ABORT" | "LEAK-FAIL" | "SIGSEGV" | "SIGABRT" | "SIGKILL"
            | "SIGBUS" | "SIGILL" | "SIGTERM" => Status::Failed,
            "SKIP" => Status::Skipped,
            _ => continue,
        };
        let rest = rest.trim_start();
        // `FLAKY 2/3 [ 0.1s] …`: the attempt count before the time.
        let rest = if word == "FLAKY" {
            rest.split_once(' ').map_or(rest, |(_, r)| r).trim_start()
        } else {
            rest
        };
        let Some((_, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) else {
            continue;
        };
        let mut words = after.split_whitespace().peekable();
        // An optional `(1/3)` counter.
        if words
            .peek()
            .is_some_and(|w| w.starts_with('(') && w.ends_with(')') && w.contains('/'))
        {
            words.next();
        }
        let (Some(binary), Some(name)) = (words.next(), words.next()) else {
            continue;
        };
        let key = (binary.to_owned(), name.to_owned());
        match index.get(&key) {
            Some(&i) => report.tests[i].status = status,
            None => {
                if let Some(i) = report.push(Some(binary), name, status) {
                    index.insert(key, i);
                }
            }
        }
    }
    let run = summary_run?;
    let skipped = u64::from(report.count(Status::Skipped));
    let ran = report.tests.len() as u64 - skipped;
    (ran == run && (summary_skipped == 0 || skipped == summary_skipped)).then_some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    fn set(a: &[&str]) -> std::collections::BTreeSet<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    fn outcome(code: i32, text: &str, report: Option<RunnerReport>) -> CommandOutcome {
        CommandOutcome {
            exit_code: Some(code),
            timed_out: false,
            output_tail: text.into(),
            full_output: None,
            report: report.map(Arc::new),
        }
    }

    #[test]
    fn reporter_flags_go_where_each_runner_reads_them() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let p = plan(root.path(), &argv(&["npx", "vitest", "run"]), d).unwrap();
        assert_eq!(p.runner, Runner::Vitest);
        assert!(p.argv.contains(&"--reporter=json".to_owned()));
        assert!(p.argv.iter().any(|a| a.starts_with("--outputFile.json=")));
        let p = plan(root.path(), &argv(&["go", "test", "./..."]), d).unwrap();
        assert_eq!(p.argv, argv(&["go", "test", "-json", "./..."]));
        let p = plan(root.path(), &argv(&["node", "--test", "a.test.js"]), d).unwrap();
        assert_eq!(p.argv[1], "--test");
        assert_eq!(p.argv[2], "--test-reporter=spec");
        assert_eq!(p.argv.last().unwrap(), "a.test.js");
        let p = plan(root.path(), &argv(&["python", "-m", "pytest", "-q"]), d).unwrap();
        assert_eq!(p.runner, Runner::Pytest);
        let p = plan(
            root.path(),
            &argv(&["dotnet", "test", "--", "RunConfiguration.X=1"]),
            d,
        )
        .unwrap();
        assert_eq!(p.argv.last().unwrap(), "RunConfiguration.X=1");
        assert!(p.argv.contains(&"trx".to_owned()));
        let p = plan(root.path(), &argv(&["cargo", "test"]), d).unwrap();
        assert!(!p.injected);
        assert_eq!(p.argv, argv(&["cargo", "test"]));
        let p = plan(
            root.path(),
            &argv(&["cargo", "nextest", "run", "--", "x"]),
            d,
        )
        .unwrap();
        assert_eq!(
            p.argv,
            argv(&["cargo", "nextest", "run", "--status-level=all", "--", "x"])
        );
        // Wrappers Tamma knows are looked through.
        for cmd in [
            &["uv", "run", "pytest"][..],
            &["poetry", "run", "pytest"],
            &["env", "CI=1", "npx", "-y", "jest"],
            &["pnpm", "exec", "vitest", "run"],
            &["yarn", "exec", "vitest", "run"],
            &["bunx", "vitest", "run"],
        ] {
            assert!(plan(root.path(), &argv(cmd), d).is_some(), "{cmd:?}");
        }
        // A command that names its own reporter keeps it, and is read by heuristics.
        assert!(plan(root.path(), &argv(&["npx", "jest", "--json"]), d).is_none());
        assert!(plan(root.path(), &argv(&["pytest", "--junitxml=out.xml"]), d).is_none());
        assert!(plan(root.path(), &argv(&["vitest", "--reporter=dot"]), d).is_none());
        for own in [
            &["dotnet", "test", "-r", "out"][..],
            &["dotnet", "test", "--logger:trx"],
            &["dotnet", "test", "-l:trx;LogFileName=x.trx"],
            &["dotnet", "test", "--logger=trx"],
        ] {
            assert!(plan(root.path(), &argv(own), d).is_none(), "{own:?}");
        }
        // No runner Tamma reads, or one it cannot see into.
        for none in [
            &["make", "test"][..],
            &["./run-tests.sh"],
            &["sh", "-c", "pytest"],
            &["make", "pytest"],
            &["./run-tests.sh", "vitest"],
            &["node", "scripts/vitest.js"],
            &["node", "script.js", "--test"],
            &["node", "--", "--test"],
            &["bun", "test"],
        ] {
            assert!(plan(root.path(), &argv(none), d).is_none(), "{none:?}");
        }
    }

    #[test]
    fn reporter_flags_go_before_an_existing_separator() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let p = plan(
            root.path(),
            &argv(&["npx", "vitest", "run", "--", "extra"]),
            dir.path(),
        )
        .unwrap();
        let sep = p.argv.iter().position(|t| t == "--").unwrap();
        assert!(p.argv[..sep].contains(&"--reporter=json".to_owned()));
        assert_eq!(&p.argv[sep..], &argv(&["--", "extra"])[..]);
        let p = plan(root.path(), &argv(&["jest", "--", "x"]), dir.path()).unwrap();
        assert_eq!(p.argv.last().unwrap(), "x");
        assert_eq!(p.argv[p.argv.len() - 2], "--");
    }

    #[test]
    fn package_scripts_get_flags_only_for_a_single_vitest_or_jest_command() {
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let write = |script: &str| {
            std::fs::write(
                root.path().join("package.json"),
                serde_json::json!({"scripts": {"test": script}}).to_string(),
            )
            .unwrap();
        };
        write("vitest run");
        let p = plan(root.path(), &argv(&["npm", "test"]), dir.path()).unwrap();
        assert_eq!(&p.argv[..3], &argv(&["npm", "test", "--"])[..]);
        // pnpm and yarn get `--` too, so they never read the flags as their own.
        for manager in ["pnpm", "yarn"] {
            let p = plan(root.path(), &argv(&[manager, "test"]), dir.path()).unwrap();
            assert_eq!(p.argv[2], "--", "{manager}");
            assert_eq!(p.argv[3], "--reporter=default", "{manager}");
        }
        let p = plan(root.path(), &argv(&["bun", "run", "test"]), dir.path()).unwrap();
        assert_eq!(p.argv[3], "--");
        // `bun test` is Bun's own runner, not the script.
        assert!(plan(root.path(), &argv(&["bun", "test"]), dir.path()).is_none());
        // `yarn vitest run` runs the binary when no script has that name.
        let p = plan(root.path(), &argv(&["yarn", "vitest", "run"]), dir.path()).unwrap();
        assert_eq!(p.runner, Runner::Vitest);
        assert_eq!(&p.argv[..3], &argv(&["yarn", "vitest", "run"])[..]);
        write("jest --ci");
        let p = plan(root.path(), &argv(&["npm", "run", "test"]), dir.path()).unwrap();
        assert_eq!(p.runner, Runner::Jest);
        assert!(p.argv.contains(&"--json".to_owned()));
        for script in [
            "tsc && vitest run",
            "node --test",
            "vitest run --reporter=verbose",
            "vitest run\njest",
            "vitest run;echo",
        ] {
            write(script);
            assert!(
                plan(root.path(), &argv(&["npm", "test"]), dir.path()).is_none(),
                "{script:?}"
            );
        }
    }

    #[test]
    fn a_rejected_flag_is_told_from_a_broken_build() {
        let node = Plan {
            argv: Vec::new(),
            runner: Runner::Node,
            injected: true,
            source: Source::Output,
        };
        // Node 20.0-20.12 has no junit reporter and tries to load it as a package.
        let old = outcome(
            1,
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find package 'junit' imported from /x",
            None,
        );
        assert!(rejected_a_flag(&node, &old));
        let pytest = Plan {
            runner: Runner::Pytest,
            ..node.clone()
        };
        assert!(rejected_a_flag(
            &pytest,
            &outcome(4, "pytest: error: unrecognized arguments: --junitxml", None)
        ));
        // A run that passed, or broke for its own reasons, is not run twice.
        assert!(!rejected_a_flag(
            &pytest,
            &outcome(0, "unknown option ignored", None)
        ));
        assert!(!rejected_a_flag(
            &pytest,
            &outcome(
                1,
                "SyntaxError: 'await' is not allowed in a sync function",
                None
            )
        ));
        assert!(!rejected_a_flag(
            &pytest,
            &outcome(1, "Cannot find package 'junit'", None)
        ));
    }

    #[test]
    fn a_timed_out_run_or_a_failed_run_with_no_failing_test_is_read_by_heuristics() {
        let mut r = RunnerReport::new(Runner::Cargo);
        r.push(None, "a", Status::Passed);
        let mut timed_out = outcome(1, "", Some(r.clone()));
        timed_out.timed_out = true;
        assert!(usable_report(&timed_out).is_none());
        // `cargo test`: the lib's tests passed, an integration test did not build.
        assert!(usable_report(&outcome(101, "", Some(r.clone()))).is_none());
        assert!(usable_report(&outcome(0, "", Some(r.clone()))).is_some());
        r.push(None, "b", Status::Failed);
        assert!(usable_report(&outcome(101, "", Some(r))).is_some());
    }

    #[test]
    fn libtest_lines_count_only_when_they_match_the_totals() {
        let full = "running 3 tests\ntest a ... ok\ntest b ... FAILED\ntest c ... ignored, slow\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out\n";
        let r = parse_libtest(full).unwrap();
        assert_eq!(
            (r.total(), r.count(Status::Failed), r.count(Status::Skipped)),
            (3, 1, 1)
        );
        // `-q` prints dots: nothing to read.
        assert!(
            parse_libtest("running 3 tests\n.F.\ntest result: FAILED. 2 passed; 1 failed")
                .is_none()
        );
        let json = r#"{ "type": "suite", "event": "started", "test_count": 2 }
{ "type": "test", "event": "ok", "name": "a" }
{ "type": "test", "event": "failed", "name": "b" }
{ "type": "suite", "event": "failed", "passed": 1, "failed": 1, "ignored": 0 }"#;
        let r = parse_libtest(json).unwrap();
        assert_eq!(r.names(Some(Status::Failed)), set(&["b"]));
    }

    #[test]
    fn libtest_reads_a_run_of_no_tests_and_never_a_tests_captured_output() {
        let none = parse_libtest("running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n").unwrap();
        assert_eq!(none.total(), 0);
        assert!(usable_report(&outcome(0, "", Some(none))).is_some());
        let printed = "running 2 tests\ntest a ... ok\ntest b ... FAILED\n\nfailures:\n\n---- b stdout ----\ntest fake ... ok\ntest other ... FAILED\n\nfailures:\n    b\n\ntest result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out\n";
        let r = parse_libtest(printed).unwrap();
        assert_eq!(r.names(None), set(&["a", "b"]));
    }

    #[test]
    fn libtest_names_two_binaries_same_named_tests_apart() {
        let out = "     Running unittests src/lib.rs (target/debug/deps/x-1)\nrunning 1 test\ntest tests::a ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored\n\n     Running tests/it.rs (target/debug/deps/it-2)\nrunning 1 test\ntest tests::a ... FAILED\n\nfailures:\n    tests::a\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
        let r = parse_libtest(out).unwrap().finish();
        assert_eq!(
            r.names(Some(Status::Failed)),
            set(&["tests/it.rs > tests::a"])
        );
        assert_eq!(r.names(None).len(), 2);
    }

    #[test]
    fn nextest_status_lines_are_read_against_its_summary() {
        let out = "    Starting 3 tests across 1 binary (1 test skipped)\n        PASS [   0.004s] demo tests::passes\n        FAIL [   0.005s] demo tests::fails\n        SKIP [         ] demo tests::skipped\n     Summary [   0.010s] 2 tests run: 1 passed, 1 failed, 1 skipped\n";
        let r = parse_nextest(out).unwrap();
        assert_eq!(r.names(Some(Status::Passed)), set(&["tests::passes"]));
        assert_eq!(r.names(Some(Status::Skipped)), set(&["tests::skipped"]));
        assert!(parse_nextest("        PASS [   0.004s] demo tests::passes\n").is_none());
    }

    #[test]
    fn nextest_keeps_two_binaries_tests_apart_and_reads_retries() {
        let out = "    TRY 1 FAIL [   0.004s] demo tests::flaky\n    TRY 2 PASS [   0.004s] demo tests::flaky\n        PASS [   0.004s] demo tests::a\n        FAIL [   0.004s] demo-it tests::a\n     Summary [   0.010s] 3 tests run: 2 passed, 1 failed, 0 skipped\n";
        let r = parse_nextest(out).unwrap().finish();
        assert_eq!(r.total(), 3);
        assert_eq!(r.names(Some(Status::Failed)), set(&["demo-it > tests::a"]));
        assert!(r.names(Some(Status::Passed)).contains("tests::flaky"));
    }

    #[test]
    fn a_report_that_says_a_file_did_not_load_is_not_used() {
        let json = r#"{"testResults":[{"name":"a.test.ts","status":"failed","message":"Cannot find module","assertionResults":[]}]}"#;
        let r = parse_jest_json(Runner::Vitest, json, None).unwrap();
        assert!(!r.usable(false));
        // A file that failed with only passing tests in it failed outside them.
        let json = r#"{"testResults":[{"name":"a.test.ts","status":"failed","assertionResults":[{"title":"x","ancestorTitles":[""],"status":"passed"}]}]}"#;
        let r = parse_jest_json(Runner::Vitest, json, None).unwrap();
        assert!(!r.complete);
        assert_eq!(
            r.names(None),
            set(&["x"]),
            "an empty suite title is dropped"
        );
        let json = r#"{"wasInterrupted":true,"testResults":[]}"#;
        assert!(!parse_jest_json(Runner::Jest, json, None).unwrap().complete);
    }

    #[test]
    fn jest_names_the_same_test_in_two_files_apart() {
        let root = Path::new("/repo");
        let json = r#"{"testResults":[
            {"name":"/repo/a.test.ts","status":"failed","assertionResults":[{"title":"adds","ancestorTitles":["totals"],"status":"failed"}]},
            {"name":"/repo/b.test.ts","status":"passed","assertionResults":[{"title":"adds","ancestorTitles":["totals"],"status":"passed"},{"title":"once","ancestorTitles":[],"status":"passed"}]}]}"#;
        let r = parse_jest_json(Runner::Jest, json, Some(root))
            .unwrap()
            .finish();
        assert_eq!(
            r.names(Some(Status::Failed)),
            set(&["a.test.ts > totals › adds"])
        );
        assert_eq!(r.names(None).len(), 3);
        assert!(
            r.names(None).contains("once"),
            "a unique name stays as it is"
        );
    }

    #[test]
    fn go_events_with_no_test_name_never_panic() {
        let go = "{\"Action\":\"run\",\"Package\":\"x\",\"Test\":\"\"}\n{\"Action\":\"pass\",\"Package\":\"x\",\"Test\":\" \"}\n{\"Action\":\"pass\",\"Package\":\"x\",\"Test\":\"\"}\n{\"Action\":\"pass\",\"Package\":\"x\",\"Test\":\"TestA\"}\n{\"Action\":\"pass\",\"Package\":\"x\"}\n";
        let (r, _) = parse_go_json(go).unwrap();
        assert_eq!(r.names(None), set(&["TestA"]));
    }

    #[test]
    fn go_reports_that_miss_tests_are_incomplete() {
        // A package that did not build.
        let go = "{\"Action\":\"output\",\"Package\":\"x\",\"Output\":\"# x\\n\"}\n{\"Action\":\"fail\",\"Package\":\"x\"}\n";
        let (r, text) = parse_go_json(go).unwrap();
        assert!(!r.complete);
        assert_eq!(text, "# x\n");
        let go = "{\"ImportPath\":\"x\",\"Action\":\"build-fail\"}\n{\"Action\":\"pass\",\"Package\":\"y\",\"Test\":\"TestA\"}\n";
        assert!(!parse_go_json(go).unwrap().0.complete);
        // A test that started and never finished (the binary crashed).
        let go = "{\"Action\":\"run\",\"Package\":\"x\",\"Test\":\"TestA\"}\n{\"Action\":\"pass\",\"Package\":\"x\",\"Test\":\"TestB\"}\n{\"Action\":\"fail\",\"Package\":\"x\"}\n";
        assert!(!parse_go_json(go).unwrap().0.complete);
        // A package that failed through a failing test is complete.
        let go = "{\"Action\":\"run\",\"Package\":\"x\",\"Test\":\"TestA\"}\n{\"Action\":\"fail\",\"Package\":\"x\",\"Test\":\"TestA\"}\n{\"Action\":\"fail\",\"Package\":\"x\"}\n";
        assert!(parse_go_json(go).unwrap().0.complete);
    }

    #[test]
    fn go_names_the_same_test_in_two_packages_apart() {
        let go = "{\"Action\":\"pass\",\"Package\":\"a\",\"Test\":\"TestX\"}\n{\"Action\":\"fail\",\"Package\":\"b\",\"Test\":\"TestX\"}\n{\"Action\":\"fail\",\"Package\":\"b\"}\n";
        let r = parse_go_json(go).unwrap().0.finish();
        assert_eq!(r.names(Some(Status::Failed)), set(&["b > TestX"]));
    }

    #[test]
    fn pytest_collection_errors_make_the_report_incomplete() {
        let xml = r#"<testsuites><testsuite name="pytest"><testcase classname="tests.test_a" name="test_ok" file="tests/test_a.py"/><testcase classname="tests.test_b" name="tests/test_b.py" file="tests/test_b.py"><error message="collection failure">ImportError</error></testcase></testsuite></testsuites>"#;
        let r = parse_junit(Runner::Pytest, &[xml.into()], None).unwrap();
        assert!(!r.complete);
        // No `__init__.py`: the class name starts with the file's stem alone.
        let xml = r#"<testsuite><testcase classname="test_a.TestX" name="test_add" file="tests/test_a.py"/></testsuite>"#;
        let r = parse_junit(Runner::Pytest, &[xml.into()], None).unwrap();
        assert_eq!(r.names(None), set(&["tests/test_a.py::TestX::test_add"]));
    }

    #[test]
    fn node_names_the_same_test_in_two_suites_apart() {
        let xml = r#"<testsuites><testsuite name="adds"><testcase name="works" classname="test" file="/repo/a.test.js"><failure message="x"/></testcase></testsuite><testsuite name="subtracts"><testcase name="works" classname="test" file="/repo/a.test.js"/></testsuite></testsuites>"#;
        let r = parse_junit(Runner::Node, &[xml.into()], Some(Path::new("/repo")))
            .unwrap()
            .finish();
        assert_eq!(
            r.names(Some(Status::Failed)),
            set(&["a.test.js > adds > works"])
        );
        assert_eq!(r.names(None).len(), 2);
    }

    #[test]
    fn trx_inner_results_are_not_more_tests() {
        let trx = r#"<TestRun><Results><UnitTestResult testName="T.Theory" outcome="Failed"><InnerResults><UnitTestResult testName="T.Theory(1)" outcome="Passed"/><UnitTestResult testName="T.Theory(2)" outcome="Failed"/></InnerResults></UnitTestResult><UnitTestResult testName="T.Fact" outcome="Passed"/></Results></TestRun>"#;
        let r = parse_trx(&[trx.into()]).unwrap();
        assert_eq!(r.names(None), set(&["T.Theory", "T.Fact"]));
        assert_eq!(r.count(Status::Failed), 1);
        let aborted = r#"<TestRun><Results><UnitTestResult testName="T.A" outcome="PassedButRunAborted"/></Results></TestRun>"#;
        assert!(!parse_trx(&[aborted.into()]).unwrap().complete);
    }

    #[test]
    fn names_shared_within_one_scope_are_numbered() {
        let mut r = RunnerReport::new(Runner::Jest);
        r.push(Some("a.test.ts"), "same", Status::Passed);
        r.push(Some("a.test.ts"), "same", Status::Failed);
        let r = r.finish();
        assert_eq!(r.names(None).len(), 2);
        assert_eq!(r.names(Some(Status::Failed)).len(), 1);
    }

    #[test]
    fn a_report_file_is_read_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("r.xml");
        std::fs::write(&p, "0123456789").unwrap();
        let mut budget = 5;
        assert!(read_capped(&p, &mut budget).is_none());
        let mut budget = 25;
        assert_eq!(read_capped(&p, &mut budget).as_deref(), Some("0123456789"));
        assert_eq!(budget, 15);
        assert!(read_capped(dir.path(), &mut budget).is_none(), "a folder");
        #[cfg(unix)]
        {
            let link = dir.path().join("link.xml");
            std::os::unix::fs::symlink(&p, &link).unwrap();
            assert!(read_capped(&link, &mut budget).is_none(), "a link");
        }
    }
}
