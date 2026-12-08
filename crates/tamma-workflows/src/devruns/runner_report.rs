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
//! | maven / gradle | nothing added | the JUnit XML files the run wrote (`surefire-reports`, `test-results`) |
//!
//! Stable `cargo test` has no JSON reporter (libtest's `--format json` needs nightly's
//! `-Z unstable-options`), so its report is libtest's own per-test result lines, accepted only
//! when their count matches libtest's `test result:` totals exactly.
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
    pub name: String,
    pub status: Status,
}

/// A runner's report of one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerReport {
    pub runner: Runner,
    pub tests: Vec<ReportedTest>,
    /// `false` when the report says a test file could not load or a package did not build:
    /// tests it never reached are missing from it, so its counts are not the run's.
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

    /// Whether the run's verdicts may be read from this report: it is complete, and it names
    /// a test unless the run passed with none.
    pub fn usable(&self, run_passed: bool) -> bool {
        self.complete && (!self.tests.is_empty() || run_passed)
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

    fn push(&mut self, name: impl Into<String>, status: Status) {
        let name = name.into();
        let name = name.trim();
        if !name.is_empty() {
            self.tests.push(ReportedTest {
                name: name.to_owned(),
                status,
            });
        }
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

/// The run's report, when its verdicts may be read from it ([`RunnerReport::usable`]).
pub fn usable_report(outcome: &CommandOutcome) -> Option<&RunnerReport> {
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
    /// The JUnit XML files the run wrote under these folders (maven, gradle).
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
    for ext in [".exe", ".cmd", ".bat", ".ps1", ".js", ".mjs", ".cjs"] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    lower
}

fn has_flag(tokens: &[String], names: &[&str]) -> bool {
    tokens.iter().any(|t| {
        names
            .iter()
            .any(|n| t == n || t.starts_with(&format!("{n}=")) || t.starts_with(&format!("{n}.")))
    })
}

/// The tokens a shell would treat as more than one command or a redirect: a package script
/// holding one is not a single runner's command line.
fn is_shell_operator(t: &str) -> bool {
    matches!(
        t,
        "&&" | "||" | ";" | "|" | "&" | ">" | ">>" | "<" | "2>" | "2>&1"
    ) || t.contains("&&")
        || t.contains("||")
        || t.ends_with(';')
        || t.contains('|')
        || t.contains('>')
        || t.contains('<')
        || t.contains('`')
        || t.contains("$(")
}

/// Where a runner's argv puts the runner itself, and which runner: the first token that names
/// one, so wrappers (`npx`, `pnpm exec`, `uv run`, `poetry run`, `python -m`) are looked through.
fn find_runner(argv: &[String]) -> Option<(usize, Runner)> {
    for (i, tok) in argv.iter().enumerate() {
        let p = program(tok);
        let next = argv.get(i + 1).map(|s| s.as_str());
        let found = match p.as_str() {
            "vitest" => Some(Runner::Vitest),
            "jest" => Some(Runner::Jest),
            "pytest" | "py.test" => Some(Runner::Pytest),
            "python" | "python3" | "py" if next == Some("-m") => {
                (argv.get(i + 2).map(|s| s.as_str()) == Some("pytest")).then_some(Runner::Pytest)
            }
            "node" if argv[i + 1..].iter().any(|t| t == "--test") => Some(Runner::Node),
            "go" if next == Some("test") => Some(Runner::Go),
            "dotnet" if next == Some("test") => Some(Runner::Dotnet),
            "cargo" => match next {
                Some("test") => Some(Runner::Cargo),
                Some("nextest") if argv.get(i + 2).map(|s| s.as_str()) == Some("run") => {
                    Some(Runner::Nextest)
                }
                _ => None,
            },
            "mvn" | "mvnw" | "gradle" | "gradlew" => Some(Runner::Junit),
            _ => None,
        };
        if let Some(r) = found {
            return Some((i, r));
        }
    }
    None
}

/// The package-manager script a command runs (`npm test`, `npm run test`, `pnpm test`,
/// `yarn test`, `bun run test`): the manager and the script's name.
fn package_script(argv: &[String]) -> Option<(String, String)> {
    let manager = program(argv.first()?);
    if !matches!(manager.as_str(), "npm" | "pnpm" | "yarn" | "bun") {
        return None;
    }
    let rest: Vec<&str> = argv[1..].iter().map(|s| s.as_str()).collect();
    let name = match rest.as_slice() {
        ["test" | "t" | "tst", ..] => "test",
        ["run" | "run-script", name, ..] => name,
        // `yarn <script>`.
        [name, ..] if manager == "yarn" && !name.starts_with('-') => name,
        _ => return None,
    };
    Some((manager, name.to_owned()))
}

/// The runner a package script runs, read from `package.json`: only a script that is one
/// command (no `&&`, pipe or redirect) whose first word is vitest or jest.
fn script_runner(root: &Path, script: &str) -> Option<(Runner, Vec<String>)> {
    let text = std::fs::read_to_string(root.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let line = json["scripts"][script].as_str()?;
    let tokens = shlex::split(line)?;
    if tokens.iter().any(|t| is_shell_operator(t)) {
        return None;
    }
    let first = program(tokens.first()?);
    let runner = match first.as_str() {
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
            if has_flag(tokens, &["--results-directory"])
                || tokens
                    .iter()
                    .any(|t| t.to_ascii_lowercase().starts_with("trx"))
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

/// How `argv` is run in `root` for its runner's report, with report files under `dir` (a
/// fresh folder outside the worktree). `None`: the runner has no reporter Tamma reads, or the
/// command already names its own; the command runs as given and is read by heuristics.
pub fn plan(root: &Path, argv: &[String], dir: &Path) -> Option<Plan> {
    if argv.is_empty() {
        return None;
    }
    // `npm test` and friends: the script's own runner, with the flags passed through.
    if let Some((manager, script)) = package_script(argv) {
        let (runner, tokens) = script_runner(root, &script)?;
        let mut all = tokens;
        all.extend(argv.iter().cloned());
        let (flags, source) = reporter_flags(runner, &all, dir)?;
        let mut out = argv.to_vec();
        // npm and bun need `--` before the script's own arguments; pnpm and yarn pass them on.
        if matches!(manager.as_str(), "npm" | "bun") && !argv.iter().any(|t| t == "--") {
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
    let (at, runner) = find_runner(argv)?;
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
        // nextest's go before `--` (the test binaries' own arguments).
        Runner::Nextest | Runner::Dotnet => {
            let pos = out[at..]
                .iter()
                .position(|t| t == "--")
                .map_or(out.len(), |p| at + p);
            out.splice(pos..pos, flags);
        }
        _ => out.extend(flags),
    }
    Some(Plan {
        argv: out,
        runner,
        injected,
        source,
    })
}

/// Words in a runner's output that say it rejected a flag it was given.
const REJECTED_FLAG: &[&str] = &[
    "unknown option",
    "unknown argument",
    "unrecognized option",
    "unrecognized argument",
    "unrecognized cli parameter",
    "unrecognised",
    "flag provided but not defined",
    "bad option",
    "invalid option",
    "unexpected argument",
    "unknown reporter",
    "unknown flag",
    "is not allowed in",
    "could not find a test logger",
];

fn rejected_a_flag(outcome: &CommandOutcome) -> bool {
    let text = outcome.full_text().to_ascii_lowercase();
    REJECTED_FLAG.iter().any(|w| text.contains(w))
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
    let Ok(dir) = tempfile::Builder::new().prefix("tamma-report-").tempdir() else {
        return runner.run(root, argv, timeout);
    };
    let Some(plan) = plan(root, argv, dir.path()) else {
        return runner.run(root, argv, timeout);
    };
    let started = SystemTime::now();
    let mut outcome = runner.run(root, &plan.argv, timeout);
    let report = read(&plan, &mut outcome, started);
    if report.is_none() && plan.injected && !outcome.timed_out && rejected_a_flag(&outcome) {
        tracing::info!(
            runner = plan.runner.as_str(),
            "the test runner rejected its reporter's flags; running the command as given"
        );
        return runner.run(root, argv, timeout);
    }
    outcome.report = report.map(Arc::new);
    outcome
}

/// Reads the plan's report after its run. For go's `-json` events, the run's output becomes
/// the text the events carry (what `go test -v` prints), so the output-based reports and
/// notes read as before.
fn read(plan: &Plan, outcome: &mut CommandOutcome, started: SystemTime) -> Option<RunnerReport> {
    match &plan.source {
        Source::File(p) => {
            let text = read_capped(p)?;
            match plan.runner {
                Runner::Vitest | Runner::Jest => parse_jest_json(plan.runner, &text),
                Runner::Pytest => parse_junit(Runner::Pytest, &[text]),
                Runner::Node => parse_junit(Runner::Node, &[text]),
                _ => None,
            }
        }
        Source::TrxDir(d) => {
            let files = files_with_ext(d, "trx", None, 2);
            let texts: Vec<String> = files.iter().filter_map(|f| read_capped(f)).collect();
            parse_trx(&texts)
        }
        Source::JunitDirs(dirs) => {
            let mut texts = Vec::new();
            for d in dirs {
                for f in files_with_ext(d, "xml", Some(started), 3) {
                    texts.extend(read_capped(&f));
                }
            }
            parse_junit(Runner::Junit, &texts)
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

/// The largest report file read (a report bigger than this is not read).
const MAX_REPORT_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn read_capped(p: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(p).ok()?;
    if !meta.is_file() || meta.len() > MAX_REPORT_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(p).ok()
}

/// The files with extension `ext` under `dir` (to `depth` levels, links not followed),
/// modified at or after `since` when given.
fn files_with_ext(dir: &Path, ext: &str, since: Option<SystemTime>, depth: u32) -> Vec<PathBuf> {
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
            out.extend(files_with_ext(&path, ext, since, depth - 1));
        } else if ft.is_file()
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case(ext))
        {
            let fresh = match since {
                None => true,
                Some(t) => e
                    .metadata()
                    .and_then(|m| m.modified())
                    // Coarse file-system clocks: a second's slack.
                    .is_ok_and(|m| m + Duration::from_secs(1) >= t),
            };
            if fresh {
                out.push(path);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Parsers.
// ---------------------------------------------------------------------------------------------

/// Jest's `--json` report, and vitest's `json` reporter (the same shape): each file's
/// `assertionResults`, named `ancestor › … › title`.
pub fn parse_jest_json(runner: Runner, text: &str) -> Option<RunnerReport> {
    let json: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let files = json.get("testResults")?.as_array()?;
    let mut report = RunnerReport::new(runner);
    for file in files {
        let assertions = file["assertionResults"].as_array();
        let failed_to_load =
            file["status"].as_str() == Some("failed") && assertions.is_none_or(|a| a.is_empty());
        if failed_to_load || file["testExecError"].is_object() {
            report.complete = false;
        }
        for a in assertions.into_iter().flatten() {
            let mut parts: Vec<String> = a["ancestorTitles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str())
                .map(str::to_owned)
                .collect();
            let title = a["title"].as_str().unwrap_or_default();
            parts.push(title.to_owned());
            let name = parts.join(" › ");
            let status = match a["status"].as_str().unwrap_or_default() {
                "passed" => Status::Passed,
                "failed" => Status::Failed,
                // pending, skipped, todo, disabled.
                _ => Status::Skipped,
            };
            report.push(name, status);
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
            let rest = classname
                .strip_prefix(&module)
                .map(|r| r.trim_start_matches('.'))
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

/// JUnit XML (pytest, `node --test`, maven, gradle, nextest and other runners): each
/// `<testcase>`, failed with a `<failure>` or `<error>`, skipped with `<skipped>`.
pub fn parse_junit(runner: Runner, texts: &[String]) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(runner);
    let mut any = false;
    for text in texts {
        let mut reader = Reader::from_str(text);
        // (name, status) of the open `<testcase>`.
        let mut open: Option<(String, Status, bool)> = None;
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e))
                    if e.local_name().as_ref() == "testsuites"
                        || e.local_name().as_ref() == "testsuite" =>
                {
                    any = true;
                }
                Ok(Event::Start(e)) if e.local_name().as_ref() == "testcase" => {
                    any = true;
                    let classname = attr(&e, "classname").unwrap_or_default();
                    let name = attr(&e, "name").unwrap_or_default();
                    let file = attr(&e, "file");
                    // pytest: a file that failed to collect is a testcase with no class.
                    let collect = runner == Runner::Pytest && classname.is_empty();
                    open = Some((
                        junit_name(runner, &classname, &name, file.as_deref()),
                        Status::Passed,
                        collect,
                    ));
                }
                Ok(Event::Empty(e)) if e.local_name().as_ref() == "testcase" => {
                    any = true;
                    let classname = attr(&e, "classname").unwrap_or_default();
                    let name = attr(&e, "name").unwrap_or_default();
                    let file = attr(&e, "file");
                    report.push(
                        junit_name(runner, &classname, &name, file.as_deref()),
                        Status::Passed,
                    );
                }
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    if let Some((_, status, _)) = open.as_mut() {
                        match e.local_name().as_ref() {
                            "failure" | "error" => *status = Status::Failed,
                            "skipped" if *status != Status::Failed => *status = Status::Skipped,
                            _ => {}
                        }
                    }
                }
                Ok(Event::End(e)) if e.local_name().as_ref() == "testcase" => {
                    if let Some((name, status, collect)) = open.take() {
                        if collect && status == Status::Failed {
                            report.complete = false;
                        }
                        report.push(name, status);
                    }
                }
                Ok(Event::Eof) => break,
                Err(_) => return None,
                Ok(_) => {}
            }
        }
    }
    any.then_some(report)
}

/// Visual Studio's TRX (`dotnet test --logger trx`): each `<UnitTestResult>` by its
/// `testName` and `outcome`.
pub fn parse_trx(texts: &[String]) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Dotnet);
    let mut any = false;
    for text in texts {
        let mut reader = Reader::from_str(text);
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                    "TestRun" => any = true,
                    "UnitTestResult" => {
                        any = true;
                        let name = attr(&e, "testName").unwrap_or_default();
                        let status = match attr(&e, "outcome").unwrap_or_default().as_str() {
                            "Passed" | "PassedButRunAborted" | "Warning" => Status::Passed,
                            "NotExecuted" | "Inconclusive" | "Pending" | "NotRunnable"
                            | "Disconnected" => Status::Skipped,
                            _ => Status::Failed,
                        };
                        report.push(name, status);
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

/// `go test -json` (`test2json` events): each test's last `pass`, `fail` or `skip`, and the
/// text the events carry, as `go test -v` prints it (lines that are not events kept as they
/// are). A package that fails with no test of its own (it did not build) makes the report
/// incomplete.
pub fn parse_go_json(text: &str) -> Option<(RunnerReport, String)> {
    let mut report = RunnerReport::new(Runner::Go);
    let mut plain = String::new();
    let mut events = 0usize;
    // Test name → index in `report.tests`.
    let mut seen: std::collections::HashMap<(String, String), usize> = Default::default();
    let mut packages_with_tests: std::collections::HashSet<String> = Default::default();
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
        match ev["Test"].as_str() {
            Some(test) => {
                packages_with_tests.insert(package.clone());
                let status = match action {
                    "pass" => Status::Passed,
                    "fail" => Status::Failed,
                    "skip" => Status::Skipped,
                    _ => continue,
                };
                let key = (package, test.to_owned());
                match seen.get(&key) {
                    Some(&i) => report.tests[i].status = status,
                    None => {
                        seen.insert(key, report.tests.len());
                        report.push(test, status);
                    }
                }
            }
            None if action == "fail" || action == "build-fail" => failed_packages.push(package),
            None => {}
        }
    }
    if events == 0 {
        return None;
    }
    if failed_packages
        .iter()
        .any(|p| !packages_with_tests.contains(p))
    {
        report.complete = false;
    }
    Some((report, plain))
}

/// libtest's per-test result lines (`test tests::a ... ok`, `... FAILED`, `... ignored`), or
/// its JSON events when the command asked for `--format json`. Accepted only when the lines'
/// count matches the `test result:` totals libtest prints (passed + failed + ignored), so a
/// quiet (`-q`) or interleaved run is never half read.
pub fn parse_libtest(text: &str) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Cargo);
    let mut json_events = 0usize;
    let mut json_total: Option<u64> = None;
    let mut summed: u64 = 0;
    let mut summaries = 0usize;
    for line in text.lines() {
        let t = line.trim();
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
                        report.push(ev["name"].as_str().unwrap_or_default(), status);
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
        if let Some(rest) = t.strip_prefix("test result:") {
            summaries += 1;
            for word in ["passed", "failed", "ignored"] {
                summed += count_before(rest, word);
            }
            continue;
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
        report.push(name, status);
    }
    let expected = if json_events > 0 {
        json_total?
    } else {
        if summaries == 0 {
            return None;
        }
        summed
    };
    (report.tests.len() as u64 == expected && !report.tests.is_empty()).then_some(report)
}

/// The number right before `word` in a libtest summary (`3 passed; 1 failed`).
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
/// a timeout, a signal), the last line of each test winning (a retry), checked against its
/// `Summary` line.
pub fn parse_nextest(text: &str) -> Option<RunnerReport> {
    let mut report = RunnerReport::new(Runner::Nextest);
    let mut index: std::collections::HashMap<String, usize> = Default::default();
    let mut summary_run: Option<u64> = None;
    let mut summary_skipped: u64 = 0;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Summary [") {
            let after = rest.split_once(']').map_or("", |(_, a)| a);
            // "3 tests run: 1 passed, 1 failed, 1 skipped"
            let mut words = after.split_whitespace();
            summary_run = words.next().and_then(|n| n.parse().ok());
            summary_skipped = count_before(after, "skipped");
            continue;
        }
        let Some((word, rest)) = t.split_once(' ') else {
            continue;
        };
        let status = match word {
            "PASS" | "LEAK" => Status::Passed,
            "FAIL" | "TIMEOUT" | "ABORT" | "LEAK-FAIL" | "SIGSEGV" | "SIGABRT" | "SIGKILL"
            | "SIGBUS" | "SIGILL" | "SIGTERM" => Status::Failed,
            "SKIP" => Status::Skipped,
            _ => continue,
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) else {
            continue;
        };
        let mut words = rest.1.split_whitespace().peekable();
        // An optional `(1/3)` counter.
        if words
            .peek()
            .is_some_and(|w| w.starts_with('(') && w.ends_with(')') && w.contains('/'))
        {
            words.next();
        }
        let (Some(_binary), Some(name)) = (words.next(), words.next()) else {
            continue;
        };
        match index.get(name) {
            Some(&i) => report.tests[i].status = status,
            None => {
                index.insert(name.to_owned(), report.tests.len());
                report.push(name, status);
            }
        }
    }
    let run = summary_run?;
    let ran = report.tests.len() as u64 - u64::from(report.count(Status::Skipped));
    let skipped_listed = u64::from(report.count(Status::Skipped));
    (ran == run && (summary_skipped == 0 || skipped_listed == summary_skipped)).then_some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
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
        // A command that names its own reporter keeps it, and is read by heuristics.
        assert!(plan(root.path(), &argv(&["npx", "jest", "--json"]), d).is_none());
        assert!(plan(root.path(), &argv(&["pytest", "--junitxml=out.xml"]), d).is_none());
        assert!(plan(root.path(), &argv(&["vitest", "--reporter=dot"]), d).is_none());
        // No runner Tamma reads.
        assert!(plan(root.path(), &argv(&["make", "test"]), d).is_none());
        assert!(plan(root.path(), &argv(&["./run-tests.sh"]), d).is_none());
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
        let p = plan(root.path(), &argv(&["pnpm", "test"]), dir.path()).unwrap();
        assert_eq!(p.argv[2], "--reporter=default");
        write("jest --ci");
        let p = plan(root.path(), &argv(&["npm", "run", "test"]), dir.path()).unwrap();
        assert_eq!(p.runner, Runner::Jest);
        assert!(p.argv.contains(&"--json".to_owned()));
        write("tsc && vitest run");
        assert!(plan(root.path(), &argv(&["npm", "test"]), dir.path()).is_none());
        write("node --test");
        assert!(plan(root.path(), &argv(&["npm", "test"]), dir.path()).is_none());
        write("vitest run --reporter=verbose");
        assert!(plan(root.path(), &argv(&["npm", "test"]), dir.path()).is_none());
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
        assert_eq!(r.names(Some(Status::Failed)), ["b".to_owned()].into());
    }

    #[test]
    fn nextest_status_lines_are_read_against_its_summary() {
        let out = "    Starting 3 tests across 1 binary (1 test skipped)\n        PASS [   0.004s] demo tests::passes\n        FAIL [   0.005s] demo tests::fails\n        SKIP [         ] demo tests::skipped\n     Summary [   0.010s] 2 tests run: 1 passed, 1 failed, 1 skipped\n";
        let r = parse_nextest(out).unwrap();
        assert_eq!(
            r.names(Some(Status::Passed)),
            ["tests::passes".to_owned()].into()
        );
        assert_eq!(
            r.names(Some(Status::Skipped)),
            ["tests::skipped".to_owned()].into()
        );
        assert!(parse_nextest("        PASS [   0.004s] demo tests::passes\n").is_none());
    }

    #[test]
    fn a_report_that_says_a_file_did_not_load_is_not_used() {
        let json = r#"{"testResults":[{"name":"a.test.ts","status":"failed","message":"Cannot find module","assertionResults":[]}]}"#;
        let r = parse_jest_json(Runner::Vitest, json).unwrap();
        assert!(!r.usable(false));
        let go = "{\"Action\":\"output\",\"Package\":\"x\",\"Output\":\"# x\\n\"}\n{\"Action\":\"fail\",\"Package\":\"x\"}\n";
        let (r, text) = parse_go_json(go).unwrap();
        assert!(!r.complete);
        assert_eq!(text, "# x\n");
    }
}
